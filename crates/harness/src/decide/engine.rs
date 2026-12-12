//! The decision procedure: a pure function of the evidence rows, the spec,
//! the candidates and [`ENGINE_VERSION`]. Change the version whenever a
//! change here can change a result.

use super::evidence::{Kind, Row};
use super::expr::{self, Expr};
use super::{round, Candidate, MetricKind, Spec};
use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub const ENGINE_VERSION: &str = "decide-3";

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
    /// How p_lift (and the arm's utility relative to the incumbent) was
    /// computed: "paired" (tasks both arms measured), "unpaired", "incumbent"
    /// or "none" (no measurements).
    pub lift_path: String,
    /// Tasks both the arm and the incumbent measured (paired path; else 0).
    pub n_paired: u64,
    /// Paired tasks where the arm beat the incumbent / the incumbent beat the arm.
    pub b: u64,
    pub c: u64,
    /// Mean per-task utility difference (arm minus incumbent) on the paired tasks.
    pub mean_diff: Option<f64>,
    /// The tasks used by the paired path.
    pub paired_tasks: Vec<String>,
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

/// An arm against the incumbent on the tasks both measured.
pub(crate) struct Paired {
    pub(crate) b: u64,
    pub(crate) c: u64,
    pub(crate) tasks: Vec<String>,
    /// Per-task utility difference (arm minus incumbent), in task order.
    pub(crate) deltas: Vec<f64>,
    /// `deltas` plus the weak symmetric prior (+-max|d|, or +-1 when all are 0).
    /// The Bayesian bootstrap only supports observed values, so without it a
    /// sample of all non-negative differences would give P(mean d > 0) = 1
    /// whatever n is.
    pub(crate) prior_deltas: Vec<f64>,
}

pub(crate) struct Arm {
    pub(crate) name: String,
    pub(crate) n: u64,
    /// One per spec metric; empty without measurements.
    pub(crate) post: Vec<Posterior>,
    /// Set for a non-incumbent arm sharing tasks with the measured incumbent.
    pub(crate) paired: Option<Paired>,
}

impl Arm {
    /// Trials that count towards `min_trials`: paired tasks on the paired path.
    pub(crate) fn n_eff(&self) -> u64 {
        self.paired.as_ref().map_or(self.n, |p| p.tasks.len() as u64)
    }
}

/// Mean of `xs` under Bayesian bootstrap weights.
fn boot_mean(xs: &[f64], rng: &mut Rng) -> f64 {
    let (mut sum, mut total) = (0.0, 0.0);
    for x in xs {
        let w = rng.gamma(1.0);
        sum += w * x;
        total += w;
    }
    sum / total
}

/// P(theta > 0.5) under Beta(1 + b, 1 + c), exactly: P(Binomial(b + c + 1, 1/2) <= b).
pub(crate) fn p_theta_above_half(b: u64, c: u64) -> f64 {
    let n = b + c + 1;
    let mut ln_fact = vec![0.0f64; n as usize + 1];
    for i in 1..=n as usize {
        ln_fact[i] = ln_fact[i - 1] + (i as f64).ln();
    }
    let ln2 = std::f64::consts::LN_2;
    (0..=b as usize).map(|k| (ln_fact[n as usize] - ln_fact[k] - ln_fact[n as usize - k] - n as f64 * ln2).exp()).sum::<f64>().min(1.0)
}

/// True when the utility is an affine increasing function of exactly one
/// bernoulli metric (so the sign of a task's utility difference is the sign of
/// that metric's difference).
fn utility_is_affine_in_one_bernoulli(spec: &Spec, utility: &Expr) -> bool {
    let vars = utility.vars();
    let [v] = vars.iter().collect::<Vec<_>>()[..] else { return false };
    if !spec.metrics.iter().any(|m| &m.name == v && m.kind == MetricKind::Bernoulli) {
        return false;
    }
    let at = |x: f64| utility.eval(&|n: &str| if n == v { x } else { f64::NAN });
    let (u0, uh, u1) = (at(0.0), at(0.5), at(1.0));
    let tol = 1e-9 * (1.0 + u0.abs() + u1.abs());
    u0.is_finite() && uh.is_finite() && u1.is_finite() && u1 > u0 && (uh - (u0 + u1) / 2.0).abs() <= tol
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
                Posterior::Bootstrap(xs) => boot_mean(xs, rng),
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

/// Per-task (utility of the task's mean metrics, rows) of an arm.
fn task_utils(model: &Model, spec: &Spec, rows: &[Row], arm: &str) -> BTreeMap<String, (f64, u64)> {
    let mut sums: BTreeMap<&str, (Vec<f64>, f64)> = BTreeMap::new();
    for r in rows.iter().filter(|r| r.arm == arm && r.kind == Kind::Measurement && model.names.iter().all(|m| r.metrics.contains_key(*m))) {
        let e = sums.entry(r.task.as_str()).or_insert_with(|| (vec![0.0; spec.metrics.len()], 0.0));
        for (j, m) in spec.metrics.iter().enumerate() {
            e.0[j] += r.metrics[&m.name];
        }
        e.1 += 1.0;
    }
    sums.into_iter()
        .map(|(t, (s, k))| {
            let vals: Vec<f64> = s.iter().map(|x| x / k).collect();
            let get = |v: &str| model.names.iter().position(|n| *n == v).map_or(f64::NAN, |i| vals[i]);
            (t.to_string(), (model.utility.eval(&get), k as u64))
        })
        .filter(|(_, (u, _))| u.is_finite())
        .collect()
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
            Arm { name: name.to_string(), n: own.len() as u64, post, paired: None }
        })
        .collect();
    let mut arms = arms;
    if spec.params.pairing.as_deref() != Some("unpaired") {
        if let Some(inc) = arms.iter().position(|a| a.name == spec.incumbent && a.n > 0) {
            let base = task_utils(&model, spec, rows, &spec.incumbent);
            for i in 0..arms.len() {
                if i == inc || arms[i].n == 0 {
                    continue;
                }
                let mine = task_utils(&model, spec, rows, &arms[i].name);
                let (mut tasks, mut deltas, mut b, mut c) = (Vec::new(), Vec::new(), 0, 0);
                for (t, (u, k)) in &mine {
                    // A task counts when both arms ran it the same number of times.
                    if let Some((v, _)) = base.get(t).filter(|(_, bk)| bk == k) {
                        let d = u - v;
                        b += (d > 0.0) as u64;
                        c += (d < 0.0) as u64;
                        tasks.push(t.clone());
                        deltas.push(d);
                    }
                }
                if !tasks.is_empty() {
                    let m = deltas.iter().fold(0.0f64, |m, d| m.max(d.abs()));
                    let m = if m > 0.0 { m } else { 1.0 };
                    let mut prior_deltas = deltas.clone();
                    prior_deltas.extend([m, -m]);
                    arms[i].paired = Some(Paired { b, c, tasks, deltas, prior_deltas });
                }
            }
        }
    }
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
    let mut paired_lifts = vec![0u64; k];
    for _ in 0..p.mc_samples {
        draws.clear();
        let inc_draw = match inc {
            Some(i) => Some(model.draw(i, &arms[i], &mut rng)?),
            None => None,
        };
        for (i, a) in arms.iter().enumerate().filter(|(_, a)| a.n > 0) {
            let mut d = match (inc, inc_draw) {
                (Some(j), Some(d)) if j == i => d,
                _ => model.draw(i, a, &mut rng)?,
            };
            if let (Some(pr), Some(base)) = (&a.paired, inc_draw) {
                // Paired: the incumbent's draw plus the mean difference on shared tasks.
                let delta = boot_mean(&pr.prior_deltas, &mut rng);
                paired_lifts[i] += (delta > 0.0) as u64;
                d.2 = base.2 + delta;
            }
            utils[i].push(d.2);
            feas[i] += d.1 as u64;
            draws.push(d);
        }
        // P(best) counts feasible winners only.
        if let Some((w, true, _)) = best(&draws) {
            wins[w] += 1;
        }
        if let Some(base) = inc_draw.map(|d| d.2) {
            for d in draws.iter().filter(|d| arms[d.0].paired.is_none()) {
                lifts[d.0] += (d.2 > base) as u64;
            }
        }
    }
    let single_bernoulli = utility_is_affine_in_one_bernoulli(spec, &model.utility);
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
            let p_lift = match (&a.paired, inc.is_some()) {
                (Some(pr), _) if single_bernoulli => Some(p_theta_above_half(pr.b, pr.c)),
                (Some(_), _) => frac(paired_lifts[i]),
                (None, true) => frac(lifts[i]),
                _ => None,
            };
            let path = if !has {
                "none"
            } else if a.paired.is_some() {
                "paired"
            } else if inc == Some(i) {
                "incumbent"
            } else {
                "unpaired"
            };
            ArmStats {
                arm: a.name.clone(),
                n: a.n,
                mean_utility: has.then(|| round(u.iter().sum::<f64>() / u.len() as f64)),
                q05: q(0.05),
                q95: q(0.95),
                p_best: frac(wins[i]),
                p_lift,
                p_feasible: frac(feas[i]),
                lift_path: path.into(),
                n_paired: a.paired.as_ref().map_or(0, |pr| pr.tasks.len() as u64),
                b: a.paired.as_ref().map_or(0, |pr| pr.b),
                c: a.paired.as_ref().map_or(0, |pr| pr.c),
                mean_diff: a.paired.as_ref().map(|pr| round(pr.deltas.iter().sum::<f64>() / pr.deltas.len() as f64)),
                paired_tasks: a.paired.as_ref().map(|pr| pr.tasks.clone()).unwrap_or_default(),
            }
        })
        .collect();

    // Action.
    let enough = |i: usize| arms[i].n > 0 && arms[i].n_eff() >= p.min_trials;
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
