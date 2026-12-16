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

/// One requirement clause of the objective, quoted verbatim, with the probe
/// that measures it. Written once at construction, then sealed into the
/// terminal reality's fingerprint.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Acceptance {
    pub id: String,
    /// Verbatim quote from the objective.
    pub clause: String,
    pub probe: Probe,
    /// The measuring instrument was repaired once (never the clause).
    #[serde(default)]
    pub repaired: bool,
}

/// The immutable target: the objective as stated, the probe whose full
/// success is necessary for it, and (once sealed) the acceptance probes that
/// operationalize each of its clauses. Its fingerprint is checked every
/// iteration; only the runtime's audited seal/repair path may change it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TerminalReality {
    pub objective: String,
    /// Shell command whose test outcomes measure the terminal state.
    pub probe: String,
    #[serde(default)]
    pub acceptance: Vec<Acceptance>,
    #[serde(default)]
    pub sealed: bool,
    pub fingerprint: String,
}

impl TerminalReality {
    pub fn new(objective: &str, probe: &str) -> TerminalReality {
        let mut t = TerminalReality { objective: objective.to_string(), probe: probe.to_string(), acceptance: vec![], sealed: false, fingerprint: String::new() };
        t.fingerprint = t.print();
        t
    }
    /// Fingerprint of the objective and probe alone (identity of the run).
    pub fn identity(&self) -> String {
        TerminalReality::new(&self.objective, &self.probe).fingerprint
    }
    fn print(&self) -> String {
        let mut h = blake3::Hasher::new();
        h.update(self.objective.as_bytes());
        h.update(&[0]);
        h.update(self.probe.as_bytes());
        for a in &self.acceptance {
            h.update(&[1]);
            h.update(a.id.as_bytes());
            h.update(a.clause.as_bytes());
            h.update(a.probe.code.as_bytes());
        }
        h.finalize().to_hex()[..16].to_string()
    }
    /// Seal the acceptance probes in (once).
    pub fn seal(&mut self, acceptance: Vec<Acceptance>) {
        if self.sealed {
            return;
        }
        self.acceptance = acceptance;
        self.sealed = true;
        self.fingerprint = self.print();
    }
    /// Replace one acceptance probe's code (once per clause; the clause stays).
    pub fn repair(&mut self, id: &str, probe: Probe) -> bool {
        let Some(a) = self.acceptance.iter_mut().find(|a| a.id == id && !a.repaired) else { return false };
        a.probe = probe;
        a.repaired = true;
        self.fingerprint = self.print();
        true
    }
    /// Runtime invariant: the terminal reality was never altered outside seal/repair.
    pub fn intact(&self) -> bool {
        self.print() == self.fingerprint
    }
}

/// Is `quote` a verbatim clause of `objective` (case and spacing aside)?
pub fn quotes(objective: &str, quote: &str) -> bool {
    let n = |s: &str| s.to_lowercase().split_whitespace().collect::<Vec<_>>().join(" ");
    let q = n(quote.trim().trim_matches(|c| c == '"' || c == '.' || c == '\''));
    q.len() >= 8 && n(objective).contains(&q)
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
    /// Acceptance probe readings (objective clauses).
    #[serde(default)]
    pub acceptance: BTreeMap<String, Reading>,
}

impl ObservedReality {
    /// Share of acceptance clauses that hold (broken probes excluded).
    /// A clause counts as met only when its probe ran and passed: a probe
    /// that timed out or crashed is no evidence that the objective holds.
    pub fn acceptance_fraction(&self) -> Option<f64> {
        let n = self.acceptance.len();
        (n > 0).then(|| self.acceptance.values().filter(|r| r.holds == Some(true)).count() as f64 / n as f64)
    }
    /// How much of the objective is met: the terminal probe and the clauses.
    pub fn objective_fraction(&self) -> f64 {
        match self.acceptance_fraction() {
            Some(a) => 0.5 * self.terminal.fraction() + 0.5 * a,
            None => self.terminal.fraction(),
        }
    }
    /// The terminal reality holds: the probe passes and every measurable clause holds.
    pub fn terminal_met(&self) -> bool {
        self.terminal.satisfied() && self.acceptance_fraction().is_none_or(|a| a >= 1.0 - 1e-12)
    }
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

/// Terminal effect of a change: the objective met, closer, the same or further.
pub fn terminal_effect(before: &ObservedReality, after: &ObservedReality) -> String {
    if after.terminal_met() {
        "satisfy".into()
    } else if after.objective_fraction() > before.objective_fraction() + 1e-9 {
        "improve".into()
    } else if after.objective_fraction() + 1e-9 < before.objective_fraction() {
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
    if obs.terminal_met() && obs.acceptance_fraction().is_some() {
        return 0.0;
    }
    let t = 1.0 - obs.objective_fraction();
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
    if obs.terminal_met() && c == 0.0 {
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
        let mut t = TerminalReality::new("make it work exactly", "pytest -q");
        assert!(t.intact());
        let id = t.identity();
        t.seal(vec![Acceptance { id: "a1".into(), clause: "work exactly".into(), probe: Probe { lang: "python".into(), code: "assert 1".into() }, repaired: false }]);
        assert!(t.intact());
        assert_eq!(t.identity(), id);
        assert!(t.repair("a1", Probe { lang: "python".into(), code: "assert 2".into() }));
        assert!(!t.repair("a1", Probe { lang: "python".into(), code: "assert 3".into() }), "only one repair per clause");
        assert!(t.intact());
        t.probe = "true".into();
        assert!(!t.intact());
        assert!(quotes("Tax is rounded half-up to the nearest cent.", "rounded half-up to the nearest cent"));
        assert!(!quotes("Tax is rounded half-up.", "rounded half-even"));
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
