//! The Verifier (I7, I12): re-measures affected metrics itself in a fresh git
//! worktree at the workspace's HEAD (an agent's self-report is never
//! evidence), computes prediction error, writes `evidence.jsonl`, and can
//! reproduce every headline number from a clean clone.

use super::executor::ActionResult;
use super::model::VictoryModel;
use super::planner::Action;
use super::scoreboard::{git_head, Entry, Scoreboard};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Evidence {
    pub claim: String,
    pub metric: String,
    pub value: Option<f64>,
    pub file: String,
    pub commit: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PredictionError {
    pub action: String,
    pub metric: String,
    pub before: Option<f64>,
    pub after: Option<f64>,
    pub predicted_delta: f64,
    pub actual_delta: Option<f64>,
    /// actual - predicted (None when a value is missing).
    pub error: Option<f64>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Verification {
    pub action: String,
    pub commit: Option<String>,
    pub measured: Vec<Entry>,
    pub errors: Vec<PredictionError>,
    pub evidence: Vec<Evidence>,
}

fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let o = Command::new("git").args(args).current_dir(dir).stdin(Stdio::null()).output().context("run git")?;
    if !o.status.success() {
        bail!("git {}: {}", args.join(" "), String::from_utf8_lossy(&o.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&o.stdout).trim().to_string())
}

pub struct Verifier {
    pub dir: PathBuf,
    pub workspace: PathBuf,
}

impl Verifier {
    pub fn new(dir: &Path, workspace: &Path) -> Verifier {
        Verifier { dir: dir.to_path_buf(), workspace: workspace.to_path_buf() }
    }

    fn scoreboard(&self) -> Scoreboard {
        Scoreboard::new(&self.dir, &self.workspace)
    }

    pub fn evidence(&self) -> Vec<Evidence> {
        std::fs::read_to_string(self.dir.join("evidence.jsonl")).map(|s| s.lines().filter_map(|l| serde_json::from_str(l).ok()).collect()).unwrap_or_default()
    }

    fn write_evidence(&self, rows: &[Evidence]) -> Result<()> {
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(self.dir.join("evidence.jsonl"))?;
        for r in rows {
            writeln!(f, "{}", serde_json::to_string(r)?)?;
        }
        Ok(())
    }

    /// Latest ok value per metric on the scoreboard.
    fn latest(&self) -> BTreeMap<String, f64> {
        let mut m = BTreeMap::new();
        for e in self.scoreboard().entries().unwrap_or_default() {
            if let (true, Some(v)) = (e.ok, e.value) {
                m.insert(e.metric, v);
            }
        }
        m
    }

    /// Verify `action` after it ran. `before` = metric values before it.
    /// Measures the action's metrics at the workspace's new HEAD in a fresh
    /// worktree, records scoreboard entries, evidence and prediction errors.
    pub fn verify(&self, model: &VictoryModel, action: &Action, result: &ActionResult, before: &BTreeMap<String, f64>) -> Result<Verification> {
        let sb = self.scoreboard();
        let commit = git_head(&self.workspace);
        let mut ids: Vec<String> = action.predicted_deltas.keys().cloned().collect();
        if !ids.contains(&action.metric) {
            ids.push(action.metric.clone());
        }
        let wt = tempfile::tempdir().context("temp dir")?;
        let wtp = wt.path().join("wt");
        git(&self.workspace, &["worktree", "add", "--detach", "--force", &wtp.display().to_string(), "HEAD"]).context("fresh worktree at HEAD")?;
        let mut measured = Vec::new();
        let mut evidence = Vec::new();
        let mut errors = Vec::new();
        for id in &ids {
            let Some(m) = model.metric(id) else { continue };
            let e = sb.measure_at(m, &wtp, commit.clone());
            sb.append(&e)?;
            let file = m.measure.split_whitespace().map(|t| t.trim_matches(|c| c == '"' || c == '\'')).find(|t| !t.is_empty() && wtp.join(t).is_file()).unwrap_or("scoreboard.jsonl").to_string();
            let b = before.get(id).copied();
            let claim = match (b, e.value) {
                (Some(b), Some(a)) => format!("after action '{}' metric {id} moved {b} -> {a}", action.id),
                (_, Some(a)) => format!("after action '{}' metric {id} = {a}", action.id),
                _ => format!("after action '{}' metric {id} could not be measured: {}", action.id, e.error.clone().unwrap_or_default()),
            };
            evidence.push(Evidence { claim, metric: id.clone(), value: e.value, file, commit: commit.clone() });
            if let Some(&pd) = action.predicted_deltas.get(id) {
                let actual = match (b, e.value) {
                    (Some(b), Some(a)) => Some(a - b),
                    _ => None,
                };
                errors.push(PredictionError { action: action.id.clone(), metric: id.clone(), before: b, after: e.value, predicted_delta: pd, actual_delta: actual, error: actual.map(|a| a - pd) });
            }
            measured.push(e);
        }
        let _ = git(&self.workspace, &["worktree", "remove", "--force", &wtp.display().to_string()]);
        let _ = git(&self.workspace, &["worktree", "prune"]);
        if !result.ok {
            evidence.push(Evidence {
                claim: format!("action '{}' failed: {}", action.id, result.error.clone().unwrap_or_default()),
                metric: action.metric.clone(),
                value: None,
                file: "journal.md".into(),
                commit: commit.clone(),
            });
        }
        self.write_evidence(&evidence)?;
        let mut pe = std::fs::OpenOptions::new().create(true).append(true).open(self.dir.join("predictions.jsonl"))?;
        for e in &errors {
            writeln!(pe, "{}", serde_json::to_string(e)?)?;
        }
        Ok(Verification { action: action.id.clone(), commit, measured, errors, evidence })
    }

    pub fn prediction_errors(&self) -> Vec<PredictionError> {
        std::fs::read_to_string(self.dir.join("predictions.jsonl")).map(|s| s.lines().filter_map(|l| serde_json::from_str(l).ok()).collect()).unwrap_or_default()
    }

    /// Clone the workspace to a temp dir, run every measure command and diff
    /// against the latest scoreboard values. Writes `reproduce.json`.
    pub fn reproduce(&self, model: &VictoryModel) -> Result<Reproduction> {
        let tmp = tempfile::tempdir()?;
        let clone = tmp.path().join("clone");
        let cloned = git(tmp.path(), &["clone", "--quiet", "--no-hardlinks", &self.workspace.display().to_string(), &clone.display().to_string()]);
        // Where clone is unavailable (a sandbox that cannot spawn upload-pack),
        // fall back to a fresh detached checkout of HEAD, still apart from the working tree.
        let used_worktree = cloned.is_err();
        if used_worktree {
            git(&self.workspace, &["worktree", "add", "--detach", "--force", &clone.display().to_string(), "HEAD"]).context("clone and worktree fallback both failed")?;
        }
        let commit = git_head(&clone);
        let latest = self.latest();
        let sb = self.scoreboard();
        let mut rows = Vec::new();
        for m in &model.metrics {
            let e = sb.measure_at(m, &clone, commit.clone());
            let board = latest.get(&m.id).copied();
            let matches = match (board, e.value) {
                (Some(a), Some(b)) => (a - b).abs() <= 1e-6 * a.abs().max(1.0),
                _ => false,
            };
            rows.push(ReproRow { metric: m.id.clone(), scoreboard: board, reproduced: e.value, matches, error: e.error });
        }
        if used_worktree {
            let _ = git(&self.workspace, &["worktree", "remove", "--force", &clone.display().to_string()]);
            let _ = git(&self.workspace, &["worktree", "prune"]);
        }
        let all_match = rows.iter().all(|r| r.matches);
        let r = Reproduction { ts: super::now_rfc3339(), commit, all_match, rows };
        std::fs::write(self.dir.join("reproduce.json"), serde_json::to_string_pretty(&r)?)?;
        Ok(r)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReproRow {
    pub metric: String,
    pub scoreboard: Option<f64>,
    pub reproduced: Option<f64>,
    pub matches: bool,
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Reproduction {
    pub ts: String,
    pub commit: Option<String>,
    pub all_match: bool,
    pub rows: Vec<ReproRow>,
}
