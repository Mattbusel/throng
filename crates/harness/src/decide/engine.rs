//! The decision procedure: a pure function of the evidence rows, the spec,
//! the candidates and [`ENGINE_VERSION`]. Change the version whenever a
//! change here can change a result.

use super::evidence::{Kind, Row};
use super::expr::{self, Expr};
use super::{round, Candidate, MetricKind, Spec};
use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub const ENGINE_VERSION: &str = "decide-1";

/// xoshiro256** seeded by SplitMix64.
pub struct Rng([u64; 4]);

impl Rng {
    pub fn new(seed: u64) -> Rng {
        let mut x = seed;
        let mut split = || {
            x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = x;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        };
        Rng([split(), split(), split(), split()])
    }

    pub fn next_u64(&mut self) -> u64 {
        let s = &mut self.0;
        let out = s[1].wrapping_mul(5).rotate_left(7).wrapping_mul(9);
        let t = s[1] << 17;
        s[2] ^= s[0];
        s[3] ^= s[1];
        s[1] ^= s[2];
        s[0] ^= s[3];
        s[2] ^= t;
        s[3] = s[3].rotate_left(45);
        out
    }

    /// Uniform in [0, 1).
    pub fn f64(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 * (1.0 / (1u64 << 53) as f64)
    }

    /// Standard normal (Marsaglia polar method).
    fn normal(&mut self) -> f64 {
        loop {
            let (a, b) = (2.0 * self.f64() - 1.0, 2.0 * self.f64() - 1.0);
            let s = a * a + b * b;
            if s > 0.0 && s < 1.0 {
                return a * (-2.0 * s.ln() / s).sqrt();
            }
        }
    }

    /// Gamma(shape, 1) for shape >= 1 (Marsaglia-Tsang).
    pub fn gamma(&mut self, shape: f64) -> f64 {
        let d = shape - 1.0 / 3.0;
        let c = 1.0 / (9.0 * d).sqrt();
        loop {
            let x = self.normal();
            let v = 1.0 + c * x;
            if v <= 0.0 {
                continue;
            }
            let v = v * v * v;
            let u = self.f64();
            if u < 1.0 - 0.0331 * x * x * x * x || u.ln() < 0.5 * x * x + d * (1.0 - v + v.ln()) {
                return d * v;
            }
        }
    }

    pub fn beta(&mut self, a: f64, b: f64) -> f64 {
        let x = self.gamma(a);
        let y = self.gamma(b);
        x / (x + y)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ArmStats {
    pub arm: String,
    /// Measurement rows.
    pub n: u64,
    /// None for an arm with no measurements.
    pub mean_utility: Option<f64>,
    pub q05: Option<f64>,
    pub q95: Option<f64>,
    pub p_best: Option<f64>,
    /// None also when the incumbent has no measurements.
    pub p_lift: Option<f64>,
    pub p_feasible: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Outcome {
    /// "adopt", "experiment" or "reject".
    pub action: String,
    /// The adopted arm, the arm with most new trials, or the first rejected one.
    pub arm: String,
    pub authorized_tags: Vec<String>,
    /// Next trials per arm (experiment only).
    pub allocations: BTreeMap<String, u64>,
    /// Tags of rejected arms: earlier records lose them.
    pub revokes: Vec<String>,
    pub rejected: Vec<String>,
    pub per_arm: Vec<ArmStats>,
    pub hypothesis_rows: u64,
}

#[derive(Clone)]
pub(crate) enum Posterior {
    Beta(f64, f64),
    Bootstrap(Vec<f64>),
}

pub(crate) struct Arm {
    pub(crate) name: String,
    pub(crate) n: u64,
    /// One per spec metric; empty without measurements.
    pub(crate) post: Vec<Posterior>,
}

pub(crate) struct Model<'a> {
    pub(crate) names: Vec<&'a str>,
    pub(crate) utility: Expr,
    pub(crate) constraints: Vec<Expr>,
}

/// (arm index, feasible, utility)
pub(crate) type Draw = (usize, bool, f64);

impl Model<'_> {
    /// One posterior draw of an arm.
    pub(crate) fn draw(&self, i: usize, arm: &Arm, rng: &mut Rng) -> Result<Draw> {
        let values: Vec<f64> = arm
            .post
            .iter()
            .map(|p| match p {
                Posterior::Beta(a, b) => rng.beta(*a, *b),
                Posterior::Bootstrap(xs) => {
                    let (mut sum, mut total) = (0.0, 0.0);
                    for x in xs {
                        let w = rng.gamma(1.0);
                        sum += w * x;
                        total += w;
                    }
                    sum / total
                }
            })
            .collect();
        let get = |v: &str| self.names.iter().position(|n| *n == v).map_or(f64::NAN, |i| values[i]);
        let u = self.utility.eval(&get);
        if !u.is_finite() {
            bail!("utility is not finite for arm '{}'", arm.name);
        }
        Ok((i, self.constraints.iter().all(|c| c.eval(&get) <= 0.0), u))
    }
}

/// The best draw, feasible before infeasible; ties go to the first.
fn best(draws: &[Draw]) -> Option<Draw> {
    draws.iter().copied().reduce(|b, d| if (d.1, d.2) > (b.1, b.2) { d } else { b })
}

/// The arms (candidates, the incumbent and every arm with rows, sorted by
/// name) with their posteriors from the measurement rows.
pub(crate) fn build<'a>(spec: &'a Spec, candidates: &[Candidate], rows: &[Row]) -> Result<(Model<'a>, Vec<Arm>)> {
    let model = Model {
        names: spec.metrics.iter().map(|m| m.name.as_str()).collect(),
        utility: expr::parse(&spec.utility)?,
        constraints: spec.constraints.iter().map(|c| expr::parse(c)).collect::<Result<_>>()?,
    };
    let mut names: BTreeSet<&str> = candidates.iter().map(|c| c.arm.as_str()).collect();
    names.insert(&spec.incumbent);
    names.extend(rows.iter().map(|r| r.arm.as_str()));
    let arms: Vec<Arm> = names
        .iter()
        .map(|&name| {
            let own: Vec<&Row> = rows.iter().filter(|r| r.arm == name && r.kind == Kind::Measurement && model.names.iter().all(|m| r.metrics.contains_key(*m))).collect();
            let post = if own.is_empty() {
                Vec::new()
            } else {
                spec.metrics
                    .iter()
                    .map(|m| {
                        let xs: Vec<f64> = own.iter().map(|r| r.metrics[&m.name]).collect();
                        match m.kind {
                            MetricKind::Bernoulli => {
                                let s = xs.iter().filter(|x| **x == 1.0).count() as f64;
                                Posterior::Beta(1.0 + s, 1.0 + xs.len() as f64 - s)
                            }
                            MetricKind::Continuous => Posterior::Bootstrap(xs),
                        }
                    })
                    .collect()
            };
            Arm { name: name.to_string(), n: own.len() as u64, post }
        })
        .collect();
    Ok((model, arms))
}

pub fn decide(spec: &Spec, candidates: &[Candidate], rows: &[Row]) -> Result<Outcome> {
    let (model, arms) = build(spec, candidates, rows)?;
    let p = &spec.params;

    // Monte Carlo.
    let k = arms.len();
    let inc = arms.iter().position(|a| a.name == spec.incumbent && a.n > 0);
    let mut rng = Rng::new(p.seed);
    let mut utils: Vec<Vec<f64>> = vec![Vec::new(); k];
    let (mut wins, mut lifts, mut feas) = (vec![0u64; k], vec![0u64; k], vec![0u64; k]);
    let mut draws = Vec::with_capacity(k);
    for _ in 0..p.mc_samples {
        draws.clear();
        for (i, a) in arms.iter().enumerate().filter(|(_, a)| a.n > 0) {
            let d = model.draw(i, a, &mut rng)?;
            utils[i].push(d.2);
            feas[i] += d.1 as u64;
            draws.push(d);
        }
        // P(best) counts feasible winners only.
        if let Some((w, true, _)) = best(&draws) {
            wins[w] += 1;
        }
        if let Some(base) = inc.and_then(|i| draws.iter().find(|d| d.0 == i)).map(|d| d.2) {
            for d in &draws {
                lifts[d.0] += (d.2 > base) as u64;
            }
        }
    }
    let samples = p.mc_samples as f64;
    let per_arm: Vec<ArmStats> = arms
        .iter()
        .enumerate()
        .map(|(i, a)| {
            let mut u = std::mem::take(&mut utils[i]);
            u.sort_by(f64::total_cmp);
            let has = a.n > 0;
            let q = |f: f64| has.then(|| round(u[((u.len() - 1) as f64 * f).round() as usize]));
            let frac = |c: u64| has.then(|| round(c as f64 / samples));
            ArmStats {
                arm: a.name.clone(),
                n: a.n,
                mean_utility: has.then(|| round(u.iter().sum::<f64>() / u.len() as f64)),
                q05: q(0.05),
                q95: q(0.95),
                p_best: frac(wins[i]),
                p_lift: if inc.is_some() { frac(lifts[i]) } else { None },
                p_feasible: frac(feas[i]),
            }
        })
        .collect();

    // Action.
    let enough = |i: usize| arms[i].n > 0 && arms[i].n >= p.min_trials;
    let rejected: Vec<usize> = (0..k).filter(|&i| enough(i) && per_arm[i].p_best.is_some_and(|x| x < p.reject_prob)).collect();
    let top = wins.iter().copied().max().unwrap_or(0);
    let adopted = (0..k).find(|&i| {
        let s = &per_arm[i];
        arms[i].name != spec.incumbent
            && enough(i)
            && !rejected.contains(&i)
            && wins[i] == top
            && s.p_lift.is_some_and(|x| x >= p.adopt_prob)
            && s.p_feasible.is_some_and(|x| x >= p.adopt_prob)
    });
    let tags_of = |name: &str| -> Vec<String> { candidates.iter().filter(|c| c.arm == name).flat_map(|c| c.tags.iter().cloned()).collect() };
    let mut authorized: BTreeSet<String> = BTreeSet::new();
    let mut revokes: BTreeSet<String> = rejected.iter().flat_map(|&i| tags_of(&arms[i].name)).collect();
    let mut allocations = BTreeMap::new();
    let challenger_left = (0..k).any(|i| arms[i].name != spec.incumbent && !rejected.contains(&i));
    let (action, arm) = if let Some(a) = adopted {
        for t in tags_of(&arms[a].name) {
            revokes.remove(&t);
            authorized.insert(t);
        }
        ("adopt", arms[a].name.clone())
    } else if challenger_left {
        // The incumbent stays in the experiment: lift is measured against it.
        let open: Vec<usize> = (0..k).filter(|&i| arms[i].name == spec.incumbent || !rejected.contains(&i)).collect();
        for (i, n) in allocate(&model, &arms, &open, p.batch, p.top_two_beta, &mut rng)? {
            allocations.insert(arms[i].name.clone(), n);
        }
        authorized.extend(allocations.keys().map(|a| format!("experiment:{a}")));
        let most = allocations.values().copied().max().unwrap_or(0);
        let arm = allocations.iter().find(|(_, n)| **n == most).map(|(a, _)| a.clone()).unwrap_or_default();
        ("experiment", arm)
    } else {
        ("reject", rejected.first().map(|&i| arms[i].name.clone()).unwrap_or_else(|| spec.incumbent.clone()))
    };
    authorized.extend(rejected.iter().map(|&i| format!("reject:{}", arms[i].name)));

    Ok(Outcome {
        action: action.into(),
        arm,
        authorized_tags: authorized.into_iter().collect(),
        allocations,
        revokes: revokes.into_iter().collect(),
        rejected: rejected.iter().map(|&i| arms[i].name.clone()).collect(),
        per_arm,
        hypothesis_rows: rows.iter().filter(|r| r.kind == Kind::Hypothesis).count() as u64,
    })
}

/// One trial for every unmeasured arm, then the rest of the batch by top-two
/// Thompson sampling (Russo 2016) over the measured ones.
fn allocate(model: &Model, arms: &[Arm], open: &[usize], batch: u64, beta: f64, rng: &mut Rng) -> Result<BTreeMap<usize, u64>> {
    let mut out: BTreeMap<usize, u64> = open.iter().copied().filter(|&i| arms[i].n == 0).map(|i| (i, 1)).collect();
    let measured: Vec<usize> = open.iter().copied().filter(|&i| arms[i].n > 0).collect();
    let used = out.len() as u64;
    let sample = |rng: &mut Rng| -> Result<Vec<Draw>> { measured.iter().map(|&i| model.draw(i, &arms[i], rng)).collect() };
    for t in used..batch {
        let pick = if measured.is_empty() {
            open[(t - used) as usize % open.len()]
        } else {
            let mut d = sample(rng)?;
            let first = best(&d).map_or(measured[0], |x| x.0);
            if measured.len() < 2 || rng.f64() < beta {
                first
            } else {
                let mut second = None;
                for _ in 0..100 {
                    d = sample(rng)?;
                    second = best(&d).map(|x| x.0).filter(|&j| j != first);
                    if second.is_some() {
                        break;
                    }
                }
                // The leader is near certain: take the runner-up of the last draw.
                second.unwrap_or_else(|| {
                    d.retain(|x| x.0 != first);
                    best(&d).map_or(first, |x| x.0)
                })
            }
        };
        *out.entry(pick).or_insert(0) += 1;
    }
    Ok(out)
}
