//! `throng objective`: general objective optimisation. This module holds the
//! data model, storage, measurement and status (no LLM yet). See
//! docs/objective.md.

pub mod model;
pub mod scoreboard;
pub mod spec;

pub use model::{Direction, Metric, MetricKind, VictoryModel};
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
        .map(|rd| {
            rd.flatten()
                .filter(|e| e.path().join("objective.toml").is_file())
                .filter_map(|e| e.file_name().into_string().ok())
                .collect()
        })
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
