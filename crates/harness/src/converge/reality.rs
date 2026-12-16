//! The Converger's computational primitives: observed reality, the terminal
//! reality, counterfactual realities, causal variables and dependencies,
//! experiments, evidence and the convergence metric.
//!
//! These are data, owned and checked by Rust. The reasoning model proposes
//! them; it never holds them. Every claim the model makes about the world is
//! a probe the runtime can execute, and every prediction is compared with an
//! observation before it is allowed to change anything.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// An executable observation: code the runtime runs (read-only, in the
/// workspace, outside the agents' reach) whose exit status says whether a
/// condition holds.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Probe {
    /// "python" (code run with the configured interpreter) or "shell".
    #[serde(default = "python")]
    pub lang: String,
    pub code: String,
}

fn python() -> String {
    "python".into()
}

/// One measurement of one probe.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Reading {
    /// None: the probe itself broke (crashed, timed out, mutated the workspace).
    pub holds: Option<bool>,
    pub tail: String,
}

/// The immutable target: the objective as stated plus the probe whose full
/// success is necessary for it. Its fingerprint is checked every iteration;
/// nothing in the runtime may change it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TerminalReality {
    pub objective: String,
    /// Shell command whose test outcomes measure the terminal state.
    pub probe: String,
    pub fingerprint: String,
}

impl TerminalReality {
    pub fn new(objective: &str, probe: &str) -> TerminalReality {
        let fingerprint = Self::print(objective, probe);
        TerminalReality { objective: objective.to_string(), probe: probe.to_string(), fingerprint }
    }
    fn print(objective: &str, probe: &str) -> String {
        let mut h = blake3::Hasher::new();
        h.update(objective.as_bytes());
        h.update(&[0]);
        h.update(probe.as_bytes());
        h.finalize().to_hex()[..16].to_string()
    }
    /// Runtime invariant: the terminal reality was never altered.
    pub fn intact(&self) -> bool {
        Self::print(&self.objective, &self.probe) == self.fingerprint
    }
}

/// The terminal probe's outcome.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TerminalReading {
    pub passed: u64,
    pub failed: u64,
    pub failing: Vec<String>,
    /// The probe ran and reported (false: did not build/collect/run).
    pub ran: bool,
    pub tail: String,
}

impl TerminalReading {
    pub fn satisfied(&self) -> bool {
        self.ran && self.failed == 0 && self.passed > 0
    }
    pub fn fraction(&self) -> f64 {
        if !self.ran || self.passed + self.failed == 0 {
            return 0.0;
        }
        self.passed as f64 / (self.passed + self.failed) as f64
    }
}

/// A persistent, measurable snapshot of the world as it is.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ObservedReality {
    pub iteration: u32,
    /// Content hash of the workspace (detects change made by anyone).
    pub world: String,
    pub terminal: TerminalReading,
    pub variables: BTreeMap<String, Reading>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Live,
    Refuted,
    Realized,
}

/// A condition hypothesized to be responsible for the terminal outcome.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CausalVariable {
    pub id: String,
    pub statement: String,
    pub probe: Probe,
    pub status: Status,
    /// Why it was refuted (the evidence id and what was observed).
    #[serde(default)]
    pub refuted_by: Option<String>,
    /// Iteration it was introduced.
    #[serde(default)]
    pub born: u32,
}

/// "`from` must hold for `to` to hold" (`to` is a variable id or "terminal").
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Dependency {
    pub from: String,
    pub to: String,
    #[serde(default)]
    pub why: String,
    /// Confidence in [0,1], updated by evidence.
    #[serde(default = "half")]
    pub strength: f64,
}

fn half() -> f64 {
    0.5
}

/// A hypothetical world in which the objective has already been achieved,
/// and the conditions that make it true there.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Counterfactual {
    pub id: String,
    pub story: String,
    pub variables: Vec<String>,
    /// Credence in [0,1]; the runtime normalizes over live counterfactuals.
    pub credence: f64,
    pub status: Status,
    #[serde(default)]
    pub generation: u32,
}

/// A bounded action delegated to an agent, with falsifiable predictions.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Experiment {
    pub id: String,
    /// Counterfactual this experiment tests or materializes.
    #[serde(default)]
    pub counterfactual: String,
    pub targets: Vec<String>,
    /// The bounded task handed to the agent.
    pub instruction: String,
    /// Variable id -> predicted reading after the experiment.
    #[serde(default)]
    pub predict: BTreeMap<String, bool>,
    /// Predicted terminal effect: "improve", "same" or "satisfy".
    #[serde(default = "improve")]
    pub predict_terminal: String,
}

fn improve() -> String {
    "improve".into()
}

/// What an experiment actually did to reality, and how wrong the prediction was.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Evidence {
    pub id: String,
    pub experiment: String,
    pub iteration: u32,
    pub agent_summary: String,
    pub agent_ok: bool,
    pub before_terminal: (u64, u64),
    pub after_terminal: (u64, u64),
    /// Variable id -> (predicted, observed).
    pub checks: BTreeMap<String, (bool, Option<bool>)>,
    pub terminal_predicted: String,
    pub terminal_observed: String,
    /// Distance before and after (lower is closer).
    pub distance_before: f64,
    pub distance_after: f64,
    /// Was the resulting world adopted as the new observed reality?
    pub adopted: bool,
}

impl Evidence {
    /// Correct predictions / predictions that could be scored.
    pub fn accuracy(&self) -> (u32, u32) {
        let mut right = 0;
        let mut n = 0;
        for (p, o) in self.checks.values() {
            if let Some(o) = o {
                n += 1;
                if p == o {
                    right += 1;
                }
            }
        }
        n += 1;
        if self.terminal_predicted == self.terminal_observed || (self.terminal_predicted == "improve" && self.terminal_observed == "satisfy") {
            right += 1;
        }
        (right, n)
    }
}

/// Terminal effect of a change, from pass/fail counts before and after.
pub fn terminal_effect(before: &TerminalReading, after: &TerminalReading) -> String {
    if after.satisfied() {
        "satisfy".into()
    } else if after.fraction() > before.fraction() + 1e-9 {
        "improve".into()
    } else if after.fraction() + 1e-9 < before.fraction() {
        "regress".into()
    } else {
        "same".into()
    }
}

/// Distance between observed reality and the terminal reality, in [0,1].
///
/// Half from the terminal probe (fraction failing), half from the leading
/// counterfactual's conditions that do not yet hold. A world that passes the
/// probe while the Converger's best causal account says necessary conditions
/// are missing is not at distance 0: execution without convergence is not
/// success.
pub fn distance(obs: &ObservedReality, lead: Option<(&Counterfactual, &BTreeMap<String, CausalVariable>)>) -> f64 {
    let t = 1.0 - obs.terminal.fraction();
    let c = match lead {
        Some((cf, vars)) => {
            let live: Vec<&String> = cf.variables.iter().filter(|v| vars.get(*v).is_some_and(|x| x.status != Status::Refuted)).collect();
            if live.is_empty() {
                t
            } else {
                let held = live.iter().filter(|v| obs.variables.get(**v).and_then(|r| r.holds) == Some(true)).count();
                1.0 - held as f64 / live.len() as f64
            }
        }
        None => t,
    };
    if obs.terminal.satisfied() && c == 0.0 {
        0.0
    } else {
        0.5 * t + 0.5 * c
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_fingerprint_detects_tampering() {
        let mut t = TerminalReality::new("make it work", "pytest -q");
        assert!(t.intact());
        t.probe = "true".into();
        assert!(!t.intact());
    }

    #[test]
    fn distance_requires_both_probe_and_causal_conditions() {
        let mut vars = BTreeMap::new();
        vars.insert("v1".to_string(), CausalVariable { id: "v1".into(), statement: "s".into(), probe: Probe { lang: "python".into(), code: "".into() }, status: Status::Live, refuted_by: None, born: 0 });
        let cf = Counterfactual { id: "c".into(), story: "".into(), variables: vec!["v1".into()], credence: 1.0, status: Status::Live, generation: 0 };
        let mut obs = ObservedReality { terminal: TerminalReading { passed: 4, failed: 0, failing: vec![], ran: true, tail: String::new() }, ..Default::default() };
        obs.variables.insert("v1".into(), Reading { holds: Some(false), tail: String::new() });
        let d = distance(&obs, Some((&cf, &vars)));
        assert!((d - 0.5).abs() < 1e-9, "{d}");
        obs.variables.insert("v1".into(), Reading { holds: Some(true), tail: String::new() });
        assert_eq!(distance(&obs, Some((&cf, &vars))), 0.0);
    }

    #[test]
    fn accuracy_counts_terminal_prediction() {
        let mut checks = BTreeMap::new();
        checks.insert("a".to_string(), (true, Some(true)));
        checks.insert("b".to_string(), (true, Some(false)));
        let e = Evidence { id: "e".into(), experiment: "x".into(), iteration: 1, agent_summary: String::new(), agent_ok: true, before_terminal: (1, 1), after_terminal: (2, 0), checks, terminal_predicted: "improve".into(), terminal_observed: "satisfy".into(), distance_before: 0.5, distance_after: 0.0, adopted: true };
        assert_eq!(e.accuracy(), (2, 3));
    }
}
