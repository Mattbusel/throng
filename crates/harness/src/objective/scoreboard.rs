//! The scoreboard: runs measure commands, appends to `scoreboard.jsonl`
//! (append-only, I9) and computes the status table.

use super::model::{Direction, Metric, VictoryModel};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub ts: String,
    pub metric: String,
    pub value: Option<f64>,
    pub commit: Option<String>,
    pub ok: bool,
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StatusRow {
    pub metric: String,
    pub direction: Direction,
    pub target: Option<f64>,
    pub current: Option<f64>,
    pub ceiling: Option<f64>,
    pub met: bool,
    pub near_ceiling: bool,
    /// The latest measurement failed (stays visible, I9).
    pub failed: bool,
    pub error: Option<String>,
}

pub struct Scoreboard {
    pub path: PathBuf,
    pub workspace: PathBuf,
}

const DEFAULT_TIMEOUT: u64 = 120;

impl Scoreboard {
    pub fn new(dir: &Path, workspace: &Path) -> Scoreboard {
        Scoreboard { path: dir.join("scoreboard.jsonl"), workspace: workspace.to_path_buf() }
    }

    pub fn entries(&self) -> Result<Vec<Entry>> {
        if !self.path.exists() {
            return Ok(vec![]);
        }
        let s = std::fs::read_to_string(&self.path)?;
        Ok(s.lines().filter(|l| !l.trim().is_empty()).filter_map(|l| serde_json::from_str(l).ok()).collect())
    }

    pub fn append(&self, e: &Entry) -> Result<()> {
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(&self.path).with_context(|| format!("open {}", self.path.display()))?;
        writeln!(f, "{}", serde_json::to_string(e)?)?;
        Ok(())
    }

    /// Measure every metric, appending one entry each (failures included).
    pub fn measure(&self, model: &VictoryModel) -> Result<Vec<Entry>> {
        let commit = git_head(&self.workspace);
        let mut out = Vec::new();
        for m in &model.metrics {
            let e = self.measure_one(m, commit.clone());
            self.append(&e)?;
            out.push(e);
        }
        Ok(out)
    }

    fn measure_one(&self, m: &Metric, commit: Option<String>) -> Entry {
        self.measure_at(m, &self.workspace, commit)
    }

    /// Measure one metric in `cwd` (not recorded; call `append` to record).
    pub fn measure_at(&self, m: &Metric, cwd: &Path, commit: Option<String>) -> Entry {
        let timeout = Duration::from_secs(m.timeout_secs.unwrap_or(DEFAULT_TIMEOUT));
        let r = run_shell(&m.measure, cwd, timeout).and_then(|o| parse_value(&o));
        let (value, ok, error) = match r {
            Ok(v) => (Some(v), true, None),
            Err(e) => (None, false, Some(format!("{e:#}"))),
        };
        Entry { ts: super::now_rfc3339(), metric: m.id.clone(), value, commit, ok, error }
    }

    /// Status rows from the model and the latest entries.
    pub fn status(&self, model: &VictoryModel) -> Result<Vec<StatusRow>> {
        let entries = self.entries()?;
        Ok(model
            .metrics
            .iter()
            .map(|m| {
                let mine: Vec<&Entry> = entries.iter().filter(|e| e.metric == m.id).collect();
                let current = mine.iter().rev().find(|e| e.ok).and_then(|e| e.value);
                let last = mine.last();
                let failed = last.map(|e| !e.ok).unwrap_or(false);
                let ceiling = m.ceiling.as_ref().map(|c| c.value);
                let met = match (current, m.target) {
                    (Some(c), Some(t)) => match m.direction {
                        Direction::Maximize => c >= t,
                        Direction::Minimize => c <= t,
                    },
                    _ => false,
                };
                let near_ceiling = match (current, ceiling) {
                    (Some(c), Some(k)) => match m.direction {
                        Direction::Maximize => c >= 0.9 * k,
                        Direction::Minimize => c <= k + 0.1 * k.abs(),
                    },
                    _ => false,
                };
                StatusRow {
                    metric: m.id.clone(),
                    direction: m.direction,
                    target: m.target,
                    current,
                    ceiling,
                    met,
                    near_ceiling,
                    failed,
                    error: if failed { last.and_then(|e| e.error.clone()) } else { None },
                }
            })
            .collect())
    }
}

pub fn git_head(dir: &Path) -> Option<String> {
    let o = Command::new("git").args(["rev-parse", "HEAD"]).current_dir(dir).stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
    if !o.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&o.stdout).trim().to_string()).filter(|s| !s.is_empty())
}

/// Parse the last non-empty line as JSON {"value": number}.
pub fn parse_value(stdout: &str) -> Result<f64> {
    let line = stdout.lines().rev().find(|l| !l.trim().is_empty()).context("measure printed nothing")?;
    let v: serde_json::Value = serde_json::from_str(line.trim()).with_context(|| format!("last line is not JSON: {line}"))?;
    v.get("value").and_then(|x| x.as_f64()).with_context(|| format!("last line has no numeric \"value\": {line}"))
}

/// Run a shell command in `cwd` with a timeout; Ok(stdout) on exit 0.
pub fn run_shell(cmd: &str, cwd: &Path, timeout: Duration) -> Result<String> {
    let mut c;
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c = Command::new("cmd");
        c.arg("/C").raw_arg(cmd);
    }
    #[cfg(not(windows))]
    {
        c = Command::new("sh");
        c.arg("-c").arg(cmd);
    }
    c.current_dir(cwd).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = c.spawn().with_context(|| format!("spawn `{cmd}`"))?;
    let mut so = child.stdout.take().unwrap();
    let mut se = child.stderr.take().unwrap();
    let ho = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = so.read_to_string(&mut s);
        s
    });
    let he = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = se.read_to_string(&mut s);
        s
    });
    let start = Instant::now();
    let status = loop {
        if let Some(s) = child.try_wait()? {
            break s;
        }
        if start.elapsed() > timeout {
            let _ = child.kill();
            let _ = child.wait();
            anyhow::bail!("timed out after {}s", timeout.as_secs());
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let out = ho.join().unwrap_or_default();
    let err = he.join().unwrap_or_default();
    if !status.success() {
        let tail: String = err.trim().chars().rev().take(300).collect::<Vec<_>>().into_iter().rev().collect();
        anyhow::bail!("exit {}: {tail}", status.code().map(|c| c.to_string()).unwrap_or_else(|| "signal".into()));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::super::model::*;
    use super::super::spec::*;
    use super::*;

    fn echo_json(v: &str) -> String {
        if cfg!(windows) {
            format!("echo {{\"value\": {v}}}")
        } else {
            format!("echo '{{\"value\": {v}}}'")
        }
    }

    fn metric(id: &str, measure: &str) -> Metric {
        Metric {
            id: id.into(),
            definition: String::new(),
            kind: MetricKind::Other,
            direction: Direction::Maximize,
            unit: String::new(),
            target: Some(3.0),
            ceiling: Some(Ceiling { value: 3.2, method: "x".into() }),
            measure: measure.into(),
            timeout_secs: Some(10),
            pair: None,
            weight: 1.0,
        }
    }

    #[test]
    fn spec_round_trip() {
        let mut s = Spec::new("Win the thing by shipping");
        s.deadline = Some("2026-12-31T23:59:00Z".into());
        s.sources = vec!["rules.md".into(), "https://x.test/r".into()];
        s.constraints = vec![Constraint::Forbid("network".into()), Constraint::BudgetUsd(5.0), Constraint::MaxParallel(2), Constraint::MaxHours(3.5), Constraint::Custom("c".into())];
        let t = s.to_toml().unwrap();
        assert_eq!(Spec::from_toml(&t).unwrap(), s);
        let d = tempfile::tempdir().unwrap();
        let slug = s.init(d.path()).unwrap();
        assert_eq!(slug, "win-the-thing-by-shipping");
        assert_eq!(super::super::resolve_slug(d.path(), None).unwrap(), slug);
        assert_eq!(Spec::load(&super::super::objectives_dir(d.path()).join(&slug)).unwrap(), s);
    }

    #[test]
    fn validate_rejects_missing_measure_and_unpaired_risk() {
        let mut m = VictoryModel::default();
        m.metrics.push(metric("a", ""));
        assert!(m.validate().is_err());
        let mut m = VictoryModel::default();
        let mut r = metric("err", "true");
        r.kind = MetricKind::Risk;
        m.metrics.push(r.clone());
        assert!(m.validate().unwrap_err().to_string().contains("coverage"));
        let mut cov = metric("cov", "true");
        cov.kind = MetricKind::Coverage;
        r.pair = Some("cov".into());
        m.metrics = vec![r.clone(), cov.clone()];
        m.validate().unwrap();
        r.pair = Some("nope".into());
        m.metrics = vec![r, cov];
        assert!(m.validate().is_err());
        let json = serde_json::to_string(&m).unwrap();
        assert_eq!(serde_json::from_str::<VictoryModel>(&json).unwrap(), m);
    }

    #[test]
    fn scoreboard_records_success_and_failure_and_status() {
        let d = tempfile::tempdir().unwrap();
        let mut model = VictoryModel::default();
        model.metrics.push(metric("good", &echo_json("3")));
        model.metrics.push(metric("bad", "exit 1"));
        let sb = Scoreboard::new(d.path(), d.path());
        let e = sb.measure(&model).unwrap();
        assert_eq!(e.len(), 2);
        assert!(e[0].ok && e[0].value == Some(3.0));
        assert!(!e[1].ok && e[1].error.is_some());
        sb.measure(&model).unwrap();
        assert_eq!(sb.entries().unwrap().len(), 4);
        let rows = sb.status(&model).unwrap();
        assert!(rows[0].met && rows[0].near_ceiling && !rows[0].failed);
        assert!(!rows[1].met && rows[1].failed);
    }

    #[test]
    fn status_direction_logic() {
        let d = tempfile::tempdir().unwrap();
        let mut lo = metric("lo", &echo_json("0.5"));
        lo.direction = Direction::Minimize;
        lo.target = Some(1.0);
        lo.ceiling = Some(Ceiling { value: 0.0, method: "x".into() });
        let mut hi = metric("hi", &echo_json("2"));
        hi.target = Some(3.0);
        hi.ceiling = Some(Ceiling { value: 10.0, method: "x".into() });
        let mut model = VictoryModel::default();
        model.metrics = vec![lo, hi];
        let sb = Scoreboard::new(d.path(), d.path());
        sb.measure(&model).unwrap();
        let r = sb.status(&model).unwrap();
        assert!(r[0].met && !r[0].near_ceiling);
        assert!(!r[1].met && !r[1].near_ceiling);
    }
}
