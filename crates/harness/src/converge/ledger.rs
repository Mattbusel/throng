//! The persistent execution and evidence ledger. Append-only JSONL events
//! plus a state snapshot after every iteration, so a run (and what it
//! discovered) survives crashes and context resets and can be resumed.

use super::reality::*;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

/// Everything the Converger knows, serializable as one snapshot.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct State {
    pub run_id: String,
    pub terminal: Option<TerminalReality>,
    pub iteration: u32,
    pub observed: ObservedReality,
    pub counterfactuals: BTreeMap<String, Counterfactual>,
    pub variables: BTreeMap<String, CausalVariable>,
    pub dependencies: Vec<Dependency>,
    pub evidence: Vec<Evidence>,
    /// Normalized statements of refuted variables (never re-proposed).
    pub refuted: Vec<String>,
    /// Distance after each iteration.
    pub trajectory: Vec<f64>,
    pub usage: Spend,
    /// Unexplained changes in the world between iterations.
    pub drifts: u32,
    pub stop: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Spend {
    pub reasoner_calls: u32,
    pub reasoner_tokens: u64,
    pub agent_runs: u32,
    pub agent_tokens: u64,
    pub usd: f64,
    pub seconds: f64,
}

impl Spend {
    pub fn tokens(&self) -> u64 {
        self.reasoner_tokens + self.agent_tokens
    }
}

impl State {
    /// The live counterfactual with the highest credence.
    pub fn lead(&self) -> Option<&Counterfactual> {
        self.counterfactuals.values().filter(|c| c.status != Status::Refuted).max_by(|a, b| a.credence.partial_cmp(&b.credence).unwrap_or(std::cmp::Ordering::Equal))
    }
    pub fn distance(&self) -> f64 {
        distance(&self.observed, self.lead().map(|c| (c, &self.variables)))
    }
    /// Prediction accuracy over all evidence: (right, scored).
    pub fn accuracy(&self) -> (u32, u32) {
        self.evidence.iter().fold((0, 0), |(r, n), e| {
            let (a, b) = e.accuracy();
            (r + a, n + b)
        })
    }
}

pub struct Ledger {
    pub dir: PathBuf,
}

impl Ledger {
    pub fn open(dir: &Path) -> Result<Ledger> {
        std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
        Ok(Ledger { dir: dir.to_path_buf() })
    }
    pub fn event(&self, kind: &str, body: serde_json::Value) {
        let line = serde_json::json!({"t": now(), "kind": kind, "body": body});
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(self.dir.join("ledger.jsonl")) {
            let _ = writeln!(f, "{line}");
        }
    }
    pub fn save(&self, s: &State) -> Result<()> {
        let tmp = self.dir.join("state.json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(s)?)?;
        std::fs::rename(&tmp, self.dir.join("state.json"))?;
        Ok(())
    }
    pub fn load(&self) -> Option<State> {
        let b = std::fs::read(self.dir.join("state.json")).ok()?;
        serde_json::from_slice(&b).ok()
    }
    pub fn events(&self) -> Vec<serde_json::Value> {
        std::fs::read_to_string(self.dir.join("ledger.jsonl")).unwrap_or_default().lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
    }
}

pub fn now() -> String {
    let d = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    format!("{}.{:03}", d.as_secs(), d.subsec_millis())
}

/// Normalized statement used to recognize a re-proposed refuted hypothesis.
pub fn norm(s: &str) -> String {
    s.to_lowercase().chars().filter(|c| c.is_alphanumeric() || c.is_whitespace()).collect::<String>().split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_load_and_events_survive() {
        let d = tempfile::tempdir().unwrap();
        let l = Ledger::open(d.path()).unwrap();
        let s = State { run_id: "r1".into(), iteration: 3, terminal: Some(TerminalReality::new("o", "p")), ..Default::default() };
        l.save(&s).unwrap();
        l.event("x", serde_json::json!({"a": 1}));
        let back = Ledger::open(d.path()).unwrap().load().unwrap();
        assert_eq!(back.iteration, 3);
        assert!(back.terminal.unwrap().intact());
        assert_eq!(l.events().len(), 1);
        assert_eq!(norm("The Cache, keys!"), "the cache keys");
    }
}
