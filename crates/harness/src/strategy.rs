//! Worker strategies: each worker of a wave gets a distinct approach so the
//! swarm is a team, not clones. The text goes in the per-agent part of the
//! prompt, never in the shared prefix.

/// One built-in approach.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Strategy {
    pub name: &'static str,
    pub text: &'static str,
}

pub const STRATEGIES: [Strategy; 4] = [
    Strategy { name: "minimal-fix", text: "Strategy: minimal fix. Make the smallest change that makes the reproduction or failing test pass. Do not refactor or touch anything else." },
    Strategy { name: "root-cause", text: "Strategy: root cause. Find out why the bug exists and fix it there, even if the change is larger than a patch at the symptom." },
    Strategy { name: "test-first", text: "Strategy: test first. Write or extend a test that captures the issue and confirm it fails, then make the fix." },
    Strategy { name: "read-callers", text: "Strategy: read the callers. Before editing, check every call site of the function you will change, and make the fix safe for all of them." },
];

pub fn by_name(name: &str) -> Option<Strategy> {
    STRATEGIES.iter().find(|s| s.name == name).copied()
}

/// Pick `n` strategies for the workers with global indexes `first..first+n`.
/// `stats` holds (attempts, verified) per strategy name. Without any recorded
/// attempts: round-robin by worker index. With stats: each slot goes to the
/// strategy with the highest smoothed success rate divided by the number of
/// slots it already holds in this wave (D'Hondt), so winners get more slots.
pub fn assign(first: usize, n: usize, stats: &dyn Fn(&str) -> (u64, u64)) -> Vec<Strategy> {
    let k = STRATEGIES.len();
    let seen: Vec<(u64, u64)> = STRATEGIES.iter().map(|s| stats(s.name)).collect();
    if seen.iter().all(|(a, _)| *a == 0) {
        return (0..n).map(|i| STRATEGIES[(first + i) % k]).collect();
    }
    let w: Vec<f64> = seen.iter().map(|(a, v)| (*v as f64 + 1.0) / (*a as f64 + 2.0)).collect();
    let mut held = vec![0usize; k];
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        let mut best = 0;
        for j in 1..k {
            if w[j] / (held[j] + 1) as f64 > w[best] / (held[best] + 1) as f64 + 1e-12 {
                best = j;
            }
        }
        held[best] += 1;
        out.push(STRATEGIES[best]);
    }
    out
}
