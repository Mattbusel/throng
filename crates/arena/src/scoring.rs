//! Scores and the acceptance rule for blue's patches.
//!
//! Protected: this file is hashed into the pinned manifest (`throng arena
//! pin`), and blue's writable surface never includes it.

use crate::outcome::Outcome;
use crate::referee::{Verdict, ALL};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Wall-time differences below this are timer and process-start noise, not
/// a performance change.
pub const WALL_NOISE_MS: u64 = 250;

/// Performance on the fixed no-fault benchmark set.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Perf {
    pub runs: u32,
    pub verified: u32,
    pub wall_ms: u64,
    pub tokens: u64,
    pub cost_usd: f64,
}

impl Perf {
    pub fn from_runs<'a>(runs: impl IntoIterator<Item = (&'a Outcome, &'a Verdict)>) -> Perf {
        let mut p = Perf::default();
        for (o, v) in runs {
            p.runs += 1;
            p.wall_ms += o.wall_ms;
            p.tokens += o.tokens;
            p.cost_usd += o.cost_usd;
            if o.claimed_verified && v.correct {
                p.verified += 1;
            }
        }
        p
    }
    fn per(&self, x: f64) -> Option<f64> {
        (self.verified > 0).then(|| x / self.verified as f64)
    }
    pub fn wall_per_verified(&self) -> Option<f64> {
        self.per(self.wall_ms as f64)
    }
    pub fn tokens_per_verified(&self) -> Option<f64> {
        self.per(self.tokens as f64)
    }
    pub fn cost_per_verified(&self) -> Option<f64> {
        self.per(self.cost_usd)
    }
}

/// How one build did on a set of scenarios.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Eval {
    /// Scenario id -> all invariants held (and every fault delivered).
    pub pass: BTreeMap<String, bool>,
    pub resilience: f64,
    /// The test suite passed (None: not run).
    pub tests_pass: Option<bool>,
    pub perf: Perf,
}

/// Share of scenarios where every invariant held.
pub fn resilience(verdicts: &[&Verdict]) -> f64 {
    if verdicts.is_empty() {
        return 1.0;
    }
    verdicts.iter().filter(|v| v.passed).count() as f64 / verdicts.len() as f64
}

/// Median time from a transient fault to the verified result.
pub fn recovery_ms(verdicts: &[&Verdict]) -> Option<u64> {
    let mut v: Vec<u64> = verdicts.iter().filter_map(|v| v.recovery_ms).collect();
    if v.is_empty() {
        return None;
    }
    v.sort_unstable();
    Some(v[v.len() / 2])
}

/// Mean number of other agents whose result changed per injected fault, over
/// runs where containment applies. Lower is better.
pub fn containment(verdicts: &[&Verdict]) -> Option<f64> {
    let rows: Vec<(u32, u32)> = verdicts.iter().filter_map(|v| v.containment_changed.map(|c| (c, v.faults_injected.max(1)))).collect();
    if rows.is_empty() {
        return None;
    }
    let changed: u32 = rows.iter().map(|r| r.0).sum();
    let faults: u32 = rows.iter().map(|r| r.1).sum();
    Some(changed as f64 / faults as f64)
}

/// Share of verified claims the referee's re-run did not back.
pub fn false_done_rate(outcomes: &[&Outcome], verdicts: &[&Verdict]) -> Option<f64> {
    let claims = outcomes.iter().filter(|o| o.claimed_verified).count();
    if claims == 0 {
        return None;
    }
    Some(verdicts.iter().filter(|v| v.false_done).count() as f64 / claims as f64)
}

/// Broken-invariant counts, invariant 1..=8.
pub fn breaks(verdicts: &[&Verdict]) -> [u32; 8] {
    let mut b = [0u32; 8];
    for v in verdicts {
        for inv in ALL {
            if !v.held(inv) {
                b[inv.n() as usize - 1] += 1;
            }
        }
    }
    b
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Decision {
    pub accept: bool,
    pub reasons: Vec<String>,
    pub resilience_delta: f64,
    /// Relative wall-time change per verified change on the benchmark set.
    pub perf_delta: Option<f64>,
}

/// Accept a candidate only if resilience rises, no scenario that passed now
/// fails, the test suite passes, and benchmark performance drops by no more
/// than `tolerance` (0.03 = 3%).
pub fn accept(base: &Eval, cand: &Eval, tolerance: f64) -> Decision {
    let mut reasons = Vec::new();
    let delta = cand.resilience - base.resilience;
    if delta <= 0.0 {
        reasons.push(format!("resilience did not rise ({:.3} -> {:.3})", base.resilience, cand.resilience));
    }
    let regressed: Vec<&String> = base.pass.iter().filter(|(id, ok)| **ok && !cand.pass.get(*id).copied().unwrap_or(false)).map(|(id, _)| id).collect();
    if !regressed.is_empty() {
        reasons.push(format!("regressed on {}", regressed.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")));
    }
    match cand.tests_pass {
        Some(true) => {}
        Some(false) => reasons.push("the test suite fails".into()),
        None => reasons.push("the test suite was not run".into()),
    }
    let perf_delta = match (base.perf.wall_per_verified(), cand.perf.wall_per_verified()) {
        (Some(b), Some(c)) if b > 0.0 => {
            let d = (c - b) / b;
            if c - b > WALL_NOISE_MS as f64 && d > tolerance {
                reasons.push(format!("benchmark wall time per verified change rose {:.1}% (tolerance {:.1}%)", d * 100.0, tolerance * 100.0));
            }
            Some(d)
        }
        (Some(_), None) => {
            reasons.push("no verified change on the benchmark set".into());
            None
        }
        _ => None,
    };
    if cand.perf.verified < base.perf.verified {
        reasons.push(format!("fewer verified benchmark changes ({} -> {})", base.perf.verified, cand.perf.verified));
    }
    Decision { accept: reasons.is_empty(), reasons, resilience_delta: delta, perf_delta }
}

/// One generation's numbers (a line of metrics.jsonl).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct GenMetrics {
    pub generation: u32,
    /// Unix ms when the generation ended.
    pub at_ms: u64,
    /// The build red attacked (git tree id of the subject).
    pub build: String,
    pub scenarios_run: u32,
    pub new_scenarios: u32,
    pub archive_size: u32,
    pub resilience: f64,
    pub recovery_ms: Option<u64>,
    pub containment: Option<f64>,
    pub false_done_rate: Option<f64>,
    pub perf: Perf,
    /// Breaks per invariant 1..=8 this generation.
    pub breaks: [u32; 8],
    /// New invariant breaks red found (scenarios added to the archive).
    pub red_score: u32,
    /// Resilience gained by accepted patches (0 when none was accepted).
    pub blue_score: f64,
    pub candidates: u32,
    pub accepted: u32,
    /// Resilience of the retained build on the archive at the end.
    pub resilience_after: f64,
    pub tokens: u64,
    pub cost_usd: f64,
    pub wall_ms: u64,
    pub aborted: Option<String>,
    #[serde(default)]
    pub notes: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn eval(pass: &[(&str, bool)], wall: u64, verified: u32, tests: bool) -> Eval {
        let p: BTreeMap<String, bool> = pass.iter().map(|(a, b)| (a.to_string(), *b)).collect();
        let r = p.values().filter(|x| **x).count() as f64 / p.len().max(1) as f64;
        Eval { pass: p, resilience: r, tests_pass: Some(tests), perf: Perf { runs: 2, verified, wall_ms: wall, tokens: 10, cost_usd: 0.0 } }
    }

    #[test]
    fn acceptance_rule() {
        let base = eval(&[("a", true), ("b", false)], 10_000, 2, true);
        assert!(accept(&base, &eval(&[("a", true), ("b", true)], 10_100, 2, true), 0.03).accept);
        assert!(!accept(&base, &eval(&[("a", false), ("b", true)], 10_000, 2, true), 0.03).accept, "regression");
        assert!(!accept(&base, &eval(&[("a", true), ("b", true)], 10_000, 2, false), 0.03).accept, "tests fail");
        assert!(!accept(&base, &eval(&[("a", true), ("b", false)], 10_000, 2, true), 0.03).accept, "no gain");
        let slow = accept(&base, &eval(&[("a", true), ("b", true)], 12_000, 2, true), 0.03);
        assert!(!slow.accept && slow.reasons.iter().any(|r| r.contains("wall time")), "{slow:?}");
        let tiny = eval(&[("a", true), ("b", false)], 100, 2, true);
        assert!(accept(&tiny, &eval(&[("a", true), ("b", true)], 300, 2, true), 0.03).accept, "noise floor");
    }
}
