//! Replay a record from its inputs, and gate actions on it.

use super::evidence::{self, Kind, Row};
use super::{engine, load_record, records, round_params, round_value, Record, Spec, ENGINE_VERSION};
use anyhow::{anyhow, bail, Context, Result};
use serde::Serialize;
use std::fmt;
use std::path::Path;

#[derive(Debug, Serialize)]
pub struct GateOk {
    pub id: String,
    pub tag: String,
    pub action: String,
    pub arm: String,
    /// Rows re-scored and matching.
    pub rescored: usize,
    /// Measurement rows without a rescore command (only counted with rescoring).
    pub rescore_skipped: usize,
}

/// The check that failed, and why.
#[derive(Debug, Serialize)]
pub struct GateError {
    pub check: &'static str,
    pub detail: String,
}

impl fmt::Display for GateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "gate failed [{}]: {}", self.check, self.detail.replace(['\r', '\n'], " "))
    }
}

impl std::error::Error for GateError {}

fn fail(check: &'static str) -> impl Fn(anyhow::Error) -> GateError {
    move |e| GateError { check, detail: format!("{e:#}") }
}

/// The record's evidence prefix, chain verified and ending at the recorded head.
fn prefix(root: &Path, slug: &str, r: &Record) -> Result<Vec<Row>> {
    let chain = evidence::read_prefix(root, slug, r.inputs.evidence_count)?;
    if chain.head != r.inputs.evidence_head {
        bail!("line {} does not hash to the recorded evidence head", r.inputs.evidence_count);
    }
    Ok(chain.rows)
}

fn recompute(r: &Record, rows: &[Row]) -> Result<()> {
    if r.engine_version != ENGINE_VERSION {
        bail!("record was made by engine {}, this is {ENGINE_VERSION}", r.engine_version);
    }
    if blake3::hash(r.inputs.spec.as_bytes()).to_hex().as_str() != r.inputs.spec_blake3 {
        bail!("stored spec does not match spec_blake3");
    }
    let mut spec = Spec::parse(&r.inputs.spec)?;
    round_params(&mut spec.params);
    if spec.params != r.params {
        bail!("recorded params differ from the recorded spec");
    }
    let mut now = serde_json::to_value(engine::decide(&spec, &r.inputs.candidates, rows)?)?;
    let mut then = serde_json::to_value(&r.result)?;
    round_value(&mut now);
    round_value(&mut then);
    if now != then {
        bail!("recomputing the decision gives a different result");
    }
    Ok(())
}

/// Recompute a record from its evidence prefix and stored inputs and compare.
pub fn replay(root: &Path, slug: &str, id: &str) -> Result<Record> {
    let r = load_record(root, slug, id)?;
    let rows = prefix(root, slug, &r).context("evidence")?;
    recompute(&r, &rows)?;
    Ok(r)
}

/// Is `tag` authorized by record `id`, today?
pub fn check(root: &Path, slug: &str, id: &str, tag: &str) -> Result<GateOk, GateError> {
    check_with(root, slug, id, tag, 0)
}

/// [`check`], also re-running the rescore command of `rescore` sampled rows.
pub fn check_with(root: &Path, slug: &str, id: &str, tag: &str, rescore: usize) -> Result<GateOk, GateError> {
    if slug == crate::discover::GATE_SLUG {
        return crate::discover::check(root, id, tag);
    }
    let r = load_record(root, slug, id).map_err(fail("record"))?;
    if r.slug != slug {
        return Err(fail("record")(anyhow!("record {id} belongs to '{}'", r.slug)));
    }
    let rows = prefix(root, slug, &r).map_err(fail("evidence"))?;
    recompute(&r, &rows).map_err(fail("replay"))?;
    if !r.result.authorized_tags.iter().any(|t| t == tag) {
        return Err(fail("tag")(anyhow!("'{tag}' is not authorized by {id} (action {})", r.result.action)));
    }
    let all = records(root, slug).map_err(fail("revocation"))?;
    let at = (r.inputs.evidence_count, r.created_at);
    if let Some(later) = all.iter().find(|x| x.id != r.id && (x.inputs.evidence_count, x.created_at) >= at && x.result.revokes.iter().any(|t| t == tag)) {
        return Err(fail("revoked")(anyhow!("'{tag}' was revoked by the later record {}", later.id)));
    }
    let (mut rescored, mut rescore_skipped) = (0, 0);
    if rescore > 0 {
        let mut with: Vec<&Row> = Vec::new();
        for row in rows.iter().filter(|x| x.kind == Kind::Measurement) {
            if row.source.rescore_command.is_some() {
                with.push(row);
            } else {
                rescore_skipped += 1;
            }
        }
        // Deterministic sample: ordered by a hash of (evidence head, seq).
        with.sort_by_cached_key(|x| *blake3::hash(format!("{}:{}", r.inputs.evidence_head, x.seq).as_bytes()).as_bytes());
        for row in with.into_iter().take(rescore) {
            rerun(root, row).with_context(|| format!("evidence seq {}", row.seq)).map_err(fail("rescore"))?;
            rescored += 1;
        }
    }
    Ok(GateOk { id: r.id, tag: tag.into(), action: r.result.action, arm: r.result.arm, rescored, rescore_skipped })
}

fn rerun(root: &Path, row: &Row) -> Result<()> {
    let command = row.source.rescore_command.as_deref().unwrap_or_default();
    #[cfg(windows)]
    let mut c = {
        use std::os::windows::process::CommandExt;
        let mut c = std::process::Command::new("cmd");
        c.raw_arg(format!("/S /C \"{command}\""));
        c
    };
    #[cfg(not(windows))]
    let mut c = {
        let mut c = std::process::Command::new("sh");
        c.arg("-c").arg(command);
        c
    };
    let out = c.current_dir(root).stdin(std::process::Stdio::null()).output()?;
    if !out.status.success() {
        bail!("rescore command failed ({})", out.status);
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let last = text.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or_default();
    let got: std::collections::BTreeMap<String, f64> = serde_json::from_str(last.trim()).context("rescore command must print a JSON object of metrics on its last line")?;
    if got.is_empty() {
        bail!("rescore command printed no metrics");
    }
    for (name, v) in got {
        match row.metrics.get(&name) {
            Some(was) if (was - v).abs() <= 1e-6 => {}
            Some(was) => bail!("metric {name} re-scored as {v}, recorded {was}"),
            None => bail!("rescore command printed metric {name}, which the row does not have"),
        }
    }
    Ok(())
}
