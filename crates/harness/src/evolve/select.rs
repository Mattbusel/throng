//! Dynamic model selection: a Thompson-sampling bandit over the configured
//! models. Reward of a child = score improvement over its parent (clipped at
//! 0) per dollar; local models are priced at a tiny epsilon so they are not
//! free-infinite. A fixed share of children explores uniformly.

use serde::Serialize;
use std::collections::BTreeMap;

/// Default cost floor in dollars (also the price of a local model's call).
pub const DEFAULT_EPSILON_USD: f64 = 1e-6;
/// Share of children that pick a model uniformly at random.
pub const EXPLORE_FLOOR: f64 = 0.10;

#[derive(Clone, Debug, Default, Serialize)]
pub struct ModelStats {
    pub children: u64,
    pub valid: u64,
    pub improvements: u64,
    pub cost_usd: f64,
    pub tokens: u64,
    #[serde(skip)]
    pub rewards: Vec<f64>,
}

impl ModelStats {
    pub fn valid_rate(&self) -> f64 {
        if self.children == 0 {
            0.0
        } else {
            self.valid as f64 / self.children as f64
        }
    }
}

pub struct Bandit {
    pub models: Vec<String>,
    pub stats: BTreeMap<String, ModelStats>,
    pub epsilon: f64,
    pub floor: f64,
}

/// Reward per dollar of one child.
pub fn reward(gain: f64, cost_usd: f64, epsilon: f64) -> f64 {
    gain.max(0.0) / cost_usd.max(epsilon).max(1e-12)
}

fn normal(rng: &mut fastrand::Rng) -> f64 {
    let u1 = rng.f64().max(1e-12);
    let u2 = rng.f64();
    (-2.0 * u1.ln()).sqrt() * (2.0 * std::f64::consts::PI * u2).cos()
}

/// Gamma(shape, 1) by Marsaglia-Tsang.
fn gamma(shape: f64, rng: &mut fastrand::Rng) -> f64 {
    if shape < 1.0 {
        return gamma(shape + 1.0, rng) * rng.f64().max(1e-12).powf(1.0 / shape);
    }
    let d = shape - 1.0 / 3.0;
    let c = 1.0 / (9.0 * d).sqrt();
    loop {
        let x = normal(rng);
        let v = (1.0 + c * x).powi(3);
        if v <= 0.0 {
            continue;
        }
        let u = rng.f64().max(1e-12);
        if u.ln() < 0.5 * x * x + d - d * v + d * v.ln() {
            return d * v;
        }
    }
}

pub fn beta(a: f64, b: f64, rng: &mut fastrand::Rng) -> f64 {
    let x = gamma(a, rng);
    let y = gamma(b, rng);
    x / (x + y).max(1e-300)
}

impl Bandit {
    pub fn new(models: Vec<String>, epsilon: f64) -> Bandit {
        let stats = models.iter().map(|m| (m.clone(), ModelStats::default())).collect();
        Bandit { models, stats, epsilon: if epsilon > 0.0 { epsilon } else { DEFAULT_EPSILON_USD }, floor: EXPLORE_FLOOR }
    }

    /// Choose a model for the next child.
    pub fn pick(&self, rng: &mut fastrand::Rng) -> usize {
        let n = self.models.len();
        if n <= 1 {
            return 0;
        }
        if rng.f64() < self.floor {
            return rng.usize(..n);
        }
        let rmax = self.stats.values().flat_map(|s| s.rewards.iter().copied()).fold(0.0f64, f64::max);
        let mut best = (0, f64::NEG_INFINITY);
        for (i, m) in self.models.iter().enumerate() {
            let s = &self.stats[m];
            let n_obs = s.rewards.len() as f64;
            let succ: f64 = if rmax > 0.0 { s.rewards.iter().map(|r| (r / rmax).clamp(0.0, 1.0)).sum() } else { 0.0 };
            let draw = beta(1.0 + succ, 1.0 + (n_obs - succ).max(0.0), rng);
            if draw > best.1 {
                best = (i, draw);
            }
        }
        best.0
    }

    /// Record one finished child.
    pub fn record(&mut self, model: &str, valid: bool, gain: f64, cost_usd: f64, tokens: u64) {
        let eps = self.epsilon;
        let s = self.stats.entry(model.to_string()).or_default();
        s.children += 1;
        s.cost_usd += cost_usd;
        s.tokens += tokens;
        let r = if valid { reward(gain, cost_usd, eps) } else { 0.0 };
        if valid {
            s.valid += 1;
        }
        if valid && gain > 0.0 {
            s.improvements += 1;
        }
        s.rewards.push(r);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn favours_the_improving_model() {
        let mut b = Bandit::new(vec!["good".into(), "bad".into()], 1e-6);
        for _ in 0..10 {
            b.record("good", true, 2.0, 0.01, 100);
            b.record("bad", true, 0.0, 0.01, 100);
        }
        let mut rng = fastrand::Rng::with_seed(7);
        let good = (0..400).filter(|_| b.pick(&mut rng) == 0).count();
        assert!(good > 320, "good picked {good}/400");
    }

    #[test]
    fn local_models_are_not_free() {
        assert!(reward(1.0, 0.0, 1e-6).is_finite());
        assert_eq!(reward(1.0, 0.0, 1e-6), 1e6);
        assert_eq!(reward(-3.0, 0.5, 1e-6), 0.0);
    }

    #[test]
    fn beta_in_unit_interval() {
        let mut rng = fastrand::Rng::with_seed(1);
        for _ in 0..200 {
            let x = beta(0.5, 3.0, &mut rng);
            assert!((0.0..=1.0).contains(&x));
        }
    }
}
