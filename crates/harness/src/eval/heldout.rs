//! The lock on held-out suites (`split = "test"`): a run starts only when a
//! `throng decide` record authorizes `heldout:<suite>:<arm>` for every arm,
//! and it covers the whole suite. See docs/eval.md.

use super::runner::{RunConfig, RunInfo};
use super::suite::{Split, Suite};
use crate::decide::gate;
use anyhow::{bail, Context, Result};
use std::path::Path;

pub fn tag(suite: &str, arm: &str) -> String {
    format!("heldout:{suite}:{arm}")
}

/// Pass the gate for every arm, or say which check failed. Suites of other
/// splits need nothing.
pub fn authorize(suite: &Suite, root: &Path, decision: Option<&str>, slug: Option<&str>, arms: &[String]) -> Result<()> {
    if suite.meta.split != Split::Test {
        return Ok(());
    }
    let name = &suite.meta.name;
    let (Some(id), Some(slug)) = (decision, slug) else {
        bail!("suite {name} is held out (split = \"test\"): gate failed [decision]: pass --decision <id> --decide-slug <slug>");
    };
    for arm in arms {
        gate::check(root, slug, id, &tag(name, arm)).with_context(|| format!("suite {name} is held out (split = \"test\"), arm {arm} is not authorized"))?;
    }
    Ok(())
}

/// Refuse `tasks` and `limit` on a test suite, unless they resume a run of it.
pub fn whole_suite(suite: &Suite, cfg: &RunConfig) -> Result<()> {
    if suite.meta.split != Split::Test || (cfg.tasks.is_empty() && cfg.limit.is_none()) {
        return Ok(());
    }
    let started = || std::fs::read_to_string(cfg.out.join("run.json")).ok().and_then(|s| serde_json::from_str::<RunInfo>(&s).ok());
    if cfg.resume && started().is_some_and(|i| i.suite_hash == suite.hash) {
        return Ok(());
    }
    bail!("suite {} is held out (split = \"test\"): a held-out evaluation runs the whole suite; --tasks and --limit are only accepted with --resume of a run already in --out", suite.meta.name)
}
