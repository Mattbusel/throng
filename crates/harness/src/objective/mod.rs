//! `throng objective`: general objective optimisation. This module holds the
//! data model, storage, measurement, status, and the planner / executor /
//! verifier / run loop, and the Strategist and LLM Critic. See
//! docs/objective.md.

pub mod critic;
pub mod executor;
pub mod model;
pub mod planner;
pub mod run;
pub mod scoreboard;
pub mod spec;
pub mod strategist;
pub mod verifier;

pub use model::{Change, Direction, Metric, MetricKind, VictoryModel};
pub use scoreboard::{Entry, Scoreboard, StatusRow};
pub use spec::{Constraint, Spec};

use std::path::{Path, PathBuf};

/// `<root>/.throng/objectives`.
pub fn objectives_dir(root: &Path) -> PathBuf {
    root.join(".throng").join("objectives")
}

/// Slugs of the objectives under `root`, sorted.
pub fn list(root: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(objectives_dir(root))
        .map(|rd| rd.flatten().filter(|e| e.path().join("objective.toml").is_file()).filter_map(|e| e.file_name().into_string().ok()).collect())
        .unwrap_or_default();
    v.sort();
    v
}

/// Resolve an optional slug: with exactly one objective it may be omitted.
pub fn resolve_slug(root: &Path, slug: Option<&str>) -> anyhow::Result<String> {
    if let Some(s) = slug {
        if !objectives_dir(root).join(s).join("objective.toml").is_file() {
            anyhow::bail!("no objective '{s}' under {}", objectives_dir(root).display());
        }
        return Ok(s.to_string());
    }
    let all = list(root);
    match all.len() {
        0 => anyhow::bail!("no objectives found; run `throng objective init` first"),
        1 => Ok(all.into_iter().next().unwrap()),
        _ => anyhow::bail!("several objectives ({}); pass --slug", all.join(", ")),
    }
}

/// Current UTC time as RFC3339 (seconds).
pub fn now_rfc3339() -> String {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0) as i64;
    let days = secs.div_euclid(86400);
    let rem = secs.rem_euclid(86400);
    // civil from days (Howard Hinnant)
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", rem / 3600, rem % 3600 / 60, rem % 60)
}

/// A text-completion lane for the Strategist and the Critic.
#[async_trait::async_trait]
pub trait ModelLane: Send + Sync {
    async fn complete(&self, system: &str, user: &str) -> anyhow::Result<String>;
}

/// A [`ModelLane`] over a configured provider and model.
pub struct ProviderLane {
    pub provider: std::sync::Arc<dyn crate::llm::Provider>,
    pub model: String,
}

#[async_trait::async_trait]
impl ModelLane for ProviderLane {
    async fn complete(&self, system: &str, user: &str) -> anyhow::Result<String> {
        let req = crate::llm::ChatRequest {
            model: self.model.clone(),
            messages: vec![crate::llm::Message::system(system), crate::llm::Message::user(user)],
            tools: vec![],
            native_tools: false,
            temperature: Some(0.2),
            seed: None,
            max_tokens: 16000,
            num_ctx: None,
        };
        let r = self.provider.chat(&req, &|_| {}).await.map_err(|e| anyhow::anyhow!("{e}"))?;
        Ok(r.text)
    }
}

/// Extract the outermost JSON object from model output (fences tolerated).
pub fn extract_json(text: &str) -> Option<&str> {
    let a = text.find('{')?;
    let b = text.rfind('}')?;
    (b > a).then(|| &text[a..=b])
}

/// Highest N among `model.v<N>.json` files in `dir` (0 if none).
pub fn latest_version(dir: &Path) -> u32 {
    std::fs::read_dir(dir)
        .map(|rd| rd.flatten().filter_map(|e| e.file_name().into_string().ok()).filter_map(|n| n.strip_prefix("model.v")?.strip_suffix(".json")?.parse::<u32>().ok()).max().unwrap_or(0))
        .unwrap_or(0)
}

/// The current model of an objective directory: model.json, else victory.json.
pub fn load_model(dir: &Path) -> anyhow::Result<Option<VictoryModel>> {
    for f in ["model.json", "victory.json"] {
        if dir.join(f).exists() {
            return Ok(Some(VictoryModel::load(&dir.join(f))?));
        }
    }
    Ok(None)
}

/// Save `m` as model.v<m.version>.json, model.json and victory.json.
pub fn save_versioned(dir: &Path, m: &VictoryModel) -> anyhow::Result<()> {
    m.save(&dir.join(format!("model.v{}.json", m.version)))?;
    m.save(&dir.join("model.json"))?;
    m.save(&dir.join("victory.json"))?;
    Ok(())
}

#[cfg(test)]
pub(crate) mod fake {
    use super::*;
    use std::collections::VecDeque;
    pub struct FakeLane {
        pub replies: parking_lot::Mutex<VecDeque<String>>,
        pub prompts: parking_lot::Mutex<Vec<String>>,
    }
    impl FakeLane {
        pub fn new(r: &[&str]) -> FakeLane {
            FakeLane { replies: parking_lot::Mutex::new(r.iter().map(|s| s.to_string()).collect()), prompts: Default::default() }
        }
    }
    #[async_trait::async_trait]
    impl ModelLane for FakeLane {
        async fn complete(&self, _s: &str, u: &str) -> anyhow::Result<String> {
            self.prompts.lock().push(u.to_string());
            self.replies.lock().pop_front().ok_or_else(|| anyhow::anyhow!("fake lane exhausted"))
        }
    }
}

/// Parse RFC3339 (`YYYY-MM-DDTHH:MM:SS[.f](Z|+hh:mm)`) to Unix seconds.
pub fn parse_rfc3339(s: &str) -> Option<i64> {
    if !spec::valid_rfc3339(s) {
        return None;
    }
    let n = |a: usize, b: usize| s.get(a..b)?.parse::<i64>().ok();
    let (y, mo, d, h, mi, se) = (n(0, 4)?, n(5, 7)?, n(8, 10)?, n(11, 13)?, n(14, 16)?, n(17, 19)?);
    let y2 = if mo <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2.rem_euclid(400);
    let mp = if mo > 2 { mo - 3 } else { mo + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    let mut t = days * 86400 + h * 3600 + mi * 60 + se;
    let tail = &s[19..];
    let tail = tail.trim_start_matches(|c: char| c == '.' || c.is_ascii_digit());
    if let Some(sign) = tail.chars().next().filter(|c| *c == '+' || *c == '-') {
        let oh: i64 = tail.get(1..3)?.parse().ok()?;
        let om: i64 = tail.get(4..6)?.parse().ok()?;
        let off = oh * 3600 + om * 60;
        t -= if sign == '+' { off } else { -off };
    }
    Some(t)
}

/// Current Unix time in seconds.
pub fn now_secs() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

#[cfg(test)]
mod example_tests {
    use super::*;

    fn example_dir() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/objective")
    }

    #[test]
    fn example_objective_loads_and_its_measure_commands_print_a_value() {
        let dir = example_dir();
        let spec = Spec::load(&dir).expect("objective.toml");
        assert!(spec.objective.contains("2x faster"));
        let model = VictoryModel::load(&dir.join("victory.json")).expect("victory.json");
        model.validate().expect("valid");
        if std::process::Command::new("python").arg("--version").output().is_err() {
            eprintln!("python not available; skipping measure run");
            return;
        }
        for m in &model.metrics {
            let out = scoreboard::run_shell(&m.measure, &dir, std::time::Duration::from_secs(60)).expect("measure runs");
            let v = scoreboard::parse_value(&out).expect("prints {\"value\": ...}");
            assert!(v.is_finite() && v > 0.0, "{}: {v}", m.id);
        }
    }
}
