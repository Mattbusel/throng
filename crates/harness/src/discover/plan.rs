//! The value model: a pure function of the hashed inputs and a seed.
//! See docs/discover.md for the formulas.

use super::policy::Policy;
use super::seq;
use super::{DParams, DSpec, Inputs, RunStat};
use crate::decide::engine::{self, Arm, Model, Posterior, Rng};
use crate::decide::evidence::{Kind, Row};
use crate::decide::{self, round, MetricKind, Spec};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Action {
    /// "measure", "build", "drop" or "hold".
    pub kind: String,
    pub slug: Option<String>,
    pub arm: Option<String>,
    /// Queue goal file name (build).
    pub goal: Option<String>,
    /// Trials (measure) or trials the built arm needs afterwards (build).
    pub n: u64,
    /// Knowledge gradient x P(reach adoption) [x P(build succeeds)], utility units.
    pub value: f64,
    pub p_reach: f64,
    pub p_build: Option<f64>,
    pub hours: f64,
    pub usd: f64,
    pub value_per_hour: f64,
    pub value_per_usd: f64,
    pub score: f64,
    pub cost_basis: String,
    pub prior_basis: String,
    pub tag: Option<String>,
    pub note: String,
    /// How a measure action lines up with the other arm of its comparison.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pair: Option<Pair>,
}

/// Task allocation of a measure action. Both arms of a comparison must cover
/// the same tasks, so `n` trials are the explicit `tasks` the other arm has
/// and this arm lacks, then `new_tasks` tasks that `with_arm` also runs.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Pair {
    /// The arm this one is compared with (the incumbent, or a challenger for the incumbent).
    pub with_arm: String,
    /// Existing task ids to run, the other arm's first.
    pub tasks: Vec<String>,
    /// Further tasks, new for both arms: `with_arm` runs the same ones.
    pub new_tasks: u64,
    /// For a companion action: the tag of the action whose cost includes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub counted_in: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Dropped {
    pub slug: String,
    pub arm: String,
    /// 1-based look (row of the slug's evidence interleaving) of the drop.
    pub look: u64,
    pub n_arm: u64,
    pub n_inc: u64,
    pub arm_upper: f64,
    pub inc_lower: f64,
    pub tag: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SlugNote {
    pub slug: String,
    pub incumbent: String,
    /// What `decide` would do on this evidence (computed, never written).
    pub decide_action: String,
    pub note: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Plan {
    pub actions: Vec<Action>,
    pub authorized_tags: Vec<String>,
    /// Best candidate per arm and goal, ranked, at most 50.
    pub considered: Vec<Action>,
    pub dropped: Vec<Dropped>,
    pub slugs: Vec<SlugNote>,
    pub unmatched_goals: Vec<String>,
    /// Seed of the tie-break among equal-score actions: blake3(seed, goal name).
    #[serde(default)]
    pub tie_seed: u64,
    pub hours_budget: f64,
    pub usd_budget: f64,
    pub hours_planned: f64,
    pub usd_planned: f64,
}

fn fin(x: f64) -> f64 {
    if x.is_finite() {
        x
    } else {
        0.0
    }
}

pub(crate) fn seed_for(seed: u64, parts: &[&str]) -> u64 {
    let mut h = blake3::Hasher::new();
    h.update(&seed.to_le_bytes());
    for p in parts {
        h.update(p.as_bytes());
        h.update(&[0]);
    }
    u64::from_le_bytes(h.finalize().as_bytes()[..8].try_into().unwrap())
}

// ---- posterior helpers -------------------------------------------------

fn metric_mean(p: &Posterior) -> f64 {
    match p {
        Posterior::Beta(a, b) => a / (a + b),
        Posterior::Bootstrap(xs) => {
            if xs.is_empty() {
                0.0
            } else {
                xs.iter().sum::<f64>() / xs.len() as f64
            }
        }
    }
}

const INFEASIBLE: f64 = -1e9;

/// Utility of the posterior-mean metrics; INFEASIBLE when a constraint fails.
fn point(model: &Model, post: &[Posterior]) -> f64 {
    let values: Vec<f64> = post.iter().map(metric_mean).collect();
    let get = |v: &str| model.names.iter().position(|n| *n == v).map_or(f64::NAN, |i| values[i]);
    if !model.constraints.iter().all(|c| c.eval(&get) <= 0.0) {
        return INFEASIBLE;
    }
    let u = model.utility.eval(&get);
    if u.is_finite() {
        u
    } else {
        INFEASIBLE
    }
}

/// `n` hypothetical trials from the posterior predictive, folded in.
fn simulate(post: &[Posterior], n: u64, rng: &mut Rng) -> Vec<Posterior> {
    post.iter()
        .map(|p| match p {
            Posterior::Beta(a, b) => {
                let th = rng.beta(*a, *b);
                let mut s = 0.0;
                for _ in 0..n {
                    if rng.f64() < th {
                        s += 1.0;
                    }
                }
                Posterior::Beta(a + s, b + n as f64 - s)
            }
            Posterior::Bootstrap(xs) => {
                if xs.is_empty() {
                    return Posterior::Bootstrap(Vec::new());
                }
                let mut cum = Vec::with_capacity(xs.len());
                let mut total = 0.0;
                for _ in xs {
                    total += rng.gamma(1.0);
                    cum.push(total);
                }
                let mut out = xs.clone();
                for _ in 0..n {
                    let u = rng.f64() * total;
                    let i = cum.partition_point(|c| *c < u).min(xs.len() - 1);
                    out.push(xs[i]);
                }
                Posterior::Bootstrap(out)
            }
        })
        .collect()
}

// ---- slug context ------------------------------------------------------

struct Ctx<'a> {
    input: &'a super::SlugInput,
    spec: &'a Spec,
    rows: &'a [Row],
    model: Model<'a>,
    /// Effective posteriors: own evidence, or a prior for unmeasured arms.
    arms: Vec<Arm>,
    prior_basis: Vec<String>,
    inc: usize,
    tags: Vec<BTreeSet<String>>,
}

/// Tags that let a measured arm inform an unmeasured one.
fn shared_tags(tags: &[String]) -> BTreeSet<String> {
    let mut out: BTreeSet<String> = tags.iter().filter(|t| t.starts_with("family:") || t.starts_with("kind:")).cloned().collect();
    for t in tags {
        if let Some(rest) = t.strip_prefix("merge:int/") {
            let rest = rest.trim_start_matches(|c: char| c.is_ascii_digit()).trim_start_matches('-');
            if let Some(kind) = rest.split('-').next().filter(|k| !k.is_empty()) {
                out.insert(format!("kind:{kind}"));
            }
        }
    }
    out
}

struct LiftObs {
    tags: BTreeSet<String>,
    n: u64,
    per_metric: BTreeMap<String, f64>,
    /// Mean of the measured arm itself, per metric (family-level prior for siblings without a baseline).
    level: BTreeMap<String, f64>,
}

fn rate(rows: &[&Row], metric: &str) -> Option<(f64, u64)> {
    let v: Vec<f64> = rows.iter().filter_map(|r| r.metrics.get(metric).copied()).collect();
    (!v.is_empty()).then(|| (v.iter().sum::<f64>() / v.len() as f64, v.len() as u64))
}

fn prior(ctx_spec: &Spec, arms: &[Arm], inc: usize, is_inc: bool, shared: &BTreeSet<String>, lifts: &[LiftObs], dp: &DParams) -> (Vec<Posterior>, String) {
    let sharing: Vec<&LiftObs> = lifts.iter().filter(|l| !l.tags.is_disjoint(shared)).collect();
    let measured: Vec<&Arm> = arms.iter().filter(|a| a.n > 0).collect();
    let mut used = BTreeSet::new();
    let mut pooled = BTreeSet::new();
    let post = ctx_spec
        .metrics
        .iter()
        .enumerate()
        .map(|(j, m)| {
            let (mut lw, mut lsum) = (0.0, 0.0);
            for l in &sharing {
                if let Some(v) = l.per_metric.get(&m.name) {
                    lw += l.n as f64;
                    lsum += *v * l.n as f64;
                    used.insert(l.tags.intersection(shared).cloned().collect::<Vec<_>>().join("+"));
                }
            }
            let lift = (lw > 0.0).then(|| lsum / lw);
            let (mut vw, mut vsum) = (0.0, 0.0);
            if !is_inc {
                for l in &sharing {
                    if let Some(v) = l.level.get(&m.name) {
                        vw += l.n as f64;
                        vsum += *v * l.n as f64;
                        pooled.insert(l.tags.intersection(shared).cloned().collect::<Vec<_>>().join("+"));
                    }
                }
            }
            let level = (vw > 0.0).then(|| vsum / vw);
            let base_arm = if arms[inc].n > 0 { Some(&arms[inc]) } else { None };
            match m.kind {
                MetricKind::Bernoulli => {
                    let base =
                        base_arm.map(|a| metric_mean(&a.post[j])).or_else(|| (!measured.is_empty()).then(|| measured.iter().map(|a| metric_mean(&a.post[j])).sum::<f64>() / measured.len() as f64));
                    match (base, lift) {
                        (Some(b), Some(l)) => {
                            let p = (b + l).clamp(0.02, 0.98);
                            Posterior::Beta(1.0 + dp.prior_strength * p, 1.0 + dp.prior_strength * (1.0 - p))
                        }
                        (None, _) if level.is_some() => {
                            let p = level.unwrap().clamp(0.02, 0.98);
                            Posterior::Beta(1.0 + dp.prior_strength * p, 1.0 + dp.prior_strength * (1.0 - p))
                        }
                        _ => Posterior::Beta(1.0, 1.0),
                    }
                }
                MetricKind::Continuous => {
                    let mut xs: Vec<f64> = match base_arm {
                        Some(a) => match &a.post[j] {
                            Posterior::Bootstrap(x) => x.clone(),
                            _ => Vec::new(),
                        },
                        None => measured.iter().flat_map(|a| if let Posterior::Bootstrap(x) = &a.post[j] { x.clone() } else { Vec::new() }).collect(),
                    };
                    if xs.is_empty() {
                        xs.push(0.0);
                    }
                    if let Some(l) = lift {
                        xs.iter_mut().for_each(|x| *x += l);
                    }
                    Posterior::Bootstrap(xs)
                }
            }
        })
        .collect();
    let basis = if used.is_empty() && !pooled.is_empty() {
        format!(
            "family prior pooled from {} measured arm(s) sharing {}: no baseline of its own, so their mean level (strength {})",
            sharing.len(),
            pooled.into_iter().collect::<Vec<_>>().join(" "),
            dp.prior_strength
        )
    } else if used.is_empty() {
        "weak uniform prior: no measured arm shares a family:/kind: tag (Beta(1,1) per bernoulli metric, pooled samples per continuous one)".to_string()
    } else {
        format!(
            "tag-shared prior from {} measured arm(s) sharing {}: their lift over their incumbent shifts this slug's incumbent, strength {}",
            sharing.len(),
            used.into_iter().collect::<Vec<_>>().join(" "),
            dp.prior_strength
        )
    };
    (post, basis)
}

// ---- value ---------------------------------------------------------------

/// Knowledge gradient of `n` more trials of arm `a`, and the probability that
/// it then meets decide's adoption conditions (P(lift), P(feasible) >= adopt_prob
/// with n >= min_trials).
fn gain(c: &Ctx, a: usize, n: u64, dp: &DParams, inc_draws: &[(bool, f64)]) -> (f64, f64) {
    let spec = c.spec;
    let key = if c.arms[a].n == 0 && c.arms[c.inc].n == 0 { "" } else { c.input.slug.as_str() };
    let mut rng = Rng::new(seed_for(dp.seed, &[key, &c.arms[a].name, &n.to_string()]));
    let pms: Vec<f64> = c.arms.iter().map(|x| point(&c.model, &x.post)).collect();
    let credited = |i: usize| c.arms[i].n > 0;
    let others = (0..c.arms.len()).filter(|&i| i != a && credited(i)).map(|i| pms[i]).fold(f64::NEG_INFINITY, f64::max);
    let hold = if others.is_finite() { others } else { pms[a] };
    let v0 = if credited(a) { hold.max(pms[a]) } else { hold };
    let s = dp.kg_samples;
    let (mut sum, mut reach) = (0.0, 0.0);
    let total_n = c.arms[a].n_eff() + n;
    for _ in 0..s {
        let post = simulate(&c.arms[a].post, n, &mut rng);
        sum += hold.max(point(&c.model, &post));
        if a == c.inc {
            continue;
        }
        if total_n >= spec.params.min_trials {
            let arm = Arm { name: String::new(), n: total_n, post, paired: None };
            let (mut lift, mut feas) = (0u64, 0u64);
            for inc in inc_draws.iter().take(dp.lift_samples as usize) {
                if let Ok(d) = c.model.draw(a, &arm, &mut rng) {
                    lift += (d.2 > inc.1) as u64;
                    feas += d.1 as u64;
                }
            }
            let m = dp.lift_samples as f64;
            if lift as f64 / m >= spec.params.adopt_prob && feas as f64 / m >= spec.params.adopt_prob {
                reach += 1.0;
            }
        }
    }
    let kg = (sum / s as f64 - v0).max(0.0);
    let p_reach = if a == c.inc { (c.arms[a].n < spec.params.min_trials) as u8 as f64 } else { reach / s as f64 };
    (fin(kg), fin(p_reach))
}

/// Estimated per-trial value of `metric`: the arm's own mean shrunk toward
/// the slug's pooled mean by `prior_n` pseudo-trials; root pool, then the
/// default, when the slug has none.
fn est(metric: &str, own: &[&Row], slug: &[&Row], root: &BTreeMap<&str, (f64, u64)>, default: f64, k: f64) -> (f64, String) {
    let (pool, src) = match rate(slug, metric) {
        Some((m, _)) => (Some(m), "slug pool"),
        None => match root.get(metric) {
            Some((s, n)) if *n > 0 => (Some(s / *n as f64), "root pool"),
            _ => (None, "default"),
        },
    };
    match (rate(own, metric), pool) {
        (Some((m, n)), Some(p)) => ((n as f64 * m + k * p) / (n as f64 + k), format!("{metric}: own n={n} + {src}")),
        (Some((m, n)), None) => (m, format!("{metric}: own n={n}")),
        (None, Some(p)) => (p, format!("{metric}: {src}")),
        (None, None) => (default, format!("{metric}: default")),
    }
}

pub fn plan(spec: &DSpec, inputs: &Inputs, all_rows: &[Vec<Row>], hours: f64, usd: f64) -> Result<Plan> {
    let pol = inputs.policy.as_ref().map(|c| Policy::parse(&c.name)).transpose()?.unwrap_or_default();
    let mut dp_owned = spec.params.clone();
    if let Some(ps) = pol.prior_strength {
        dp_owned.prior_strength = ps;
    }
    if !pol.is_kg() {
        dp_owned.size_multiples = vec![1];
    }
    let dp = &dp_owned;
    let mut allocs: Vec<BTreeMap<String, u64>> = Vec::new();
    let mut notes: Vec<SlugNote> = Vec::new();
    let mut skipped: Vec<(String, String)> = inputs.skipped.clone();

    // Decide specs, owned first so contexts can borrow them.
    let mut parsed: Vec<(usize, Spec)> = Vec::new();
    for (i, s) in inputs.slugs.iter().enumerate() {
        match Spec::parse(&s.spec) {
            Ok(sp) => parsed.push((i, sp)),
            Err(e) => skipped.push((s.slug.clone(), format!("{e:#}"))),
        }
    }
    let mut ctxs: Vec<Ctx> = Vec::new();
    for (i, sp) in &parsed {
        let input = &inputs.slugs[*i];
        let rows = &all_rows[*i][..];
        let (model, arms) = engine::build(sp, &input.candidates, rows)?;
        let inc = arms.iter().position(|a| a.name == sp.incumbent).unwrap_or(0);
        let tags = arms.iter().map(|a| shared_tags(&input.candidates.iter().filter(|c| c.arm == a.name).flat_map(|c| c.tags.clone()).collect::<Vec<_>>())).collect();
        ctxs.push(Ctx { input, spec: sp, rows, model, arms, prior_basis: Vec::new(), inc, tags });
    }

    // Lift observations of measured arms, for tag-shared priors.
    let mut lifts: Vec<LiftObs> = Vec::new();
    for c in &ctxs {
        for (i, a) in c.arms.iter().enumerate().filter(|(i, a)| *i != c.inc && a.n > 0) {
            let per_metric = if c.arms[c.inc].n == 0 {
                BTreeMap::new()
            } else {
                c.spec.metrics.iter().enumerate().map(|(j, m)| (m.name.clone(), metric_mean(&a.post[j]) - metric_mean(&c.arms[c.inc].post[j]))).collect()
            };
            let level = c.spec.metrics.iter().enumerate().map(|(j, m)| (m.name.clone(), metric_mean(&a.post[j]))).collect();
            lifts.push(LiftObs { tags: c.tags[i].clone(), n: a.n, per_metric, level });
        }
    }
    // Priors for unmeasured arms.
    for c in ctxs.iter_mut() {
        let mut basis = vec![String::new(); c.arms.len()];
        let mut fills: Vec<(usize, Vec<Posterior>)> = Vec::new();
        for i in 0..c.arms.len() {
            if c.arms[i].n > 0 {
                basis[i] = format!("own evidence ({} rows)", c.arms[i].n);
            } else {
                let (post, b) = prior(c.spec, &c.arms, c.inc, i == c.inc, &c.tags[i], &lifts, dp);
                basis[i] = b;
                fills.push((i, post));
            }
        }
        for (i, post) in fills {
            c.arms[i].post = post;
        }
        c.prior_basis = basis;
    }

    // Root-wide cost pools.
    let mut root_pool: BTreeMap<&str, (f64, u64)> = BTreeMap::new();
    for rows in all_rows {
        for r in rows.iter().filter(|r| r.kind == Kind::Measurement) {
            for m in ["latency_s", "cost_usd"] {
                if let Some(v) = r.metrics.get(m) {
                    let e = root_pool.entry(m).or_insert((0.0, 0));
                    e.0 += v;
                    e.1 += 1;
                }
            }
        }
    }

    // Goals: built or not, and the arm each one produces.
    let built = |g: &str| inputs.runs.iter().any(|r| r.goal.as_deref() == Some(g) && r.success);
    let stem = |g: &str| g.strip_suffix(".txt").unwrap_or(g).to_string();
    let mut unmatched = Vec::new();
    let mut goal_arm: BTreeMap<String, (usize, usize)> = BTreeMap::new();
    for g in &inputs.goals {
        let tag = format!("merge:int/{}", stem(&g.name));
        let id = g.name.strip_suffix(".sonnet.txt").unwrap_or(&g.name).trim_start_matches(|c: char| c.is_ascii_digit()).trim_start_matches('-').to_string();
        let mut found = None;
        for (ci, c) in ctxs.iter().enumerate() {
            if let Some(ai) = c.arms.iter().position(|a| c.input.candidates.iter().any(|x| x.arm == a.name && x.tags.contains(&tag))) {
                found = Some((ci, ai));
                break;
            }
        }
        if found.is_none() {
            if let Some((ci, c)) = ctxs.iter().enumerate().find(|(_, c)| c.input.slug == format!("scout-{id}")) {
                found = c.arms.iter().position(|a| a.name == "with").map(|ai| (ci, ai));
            }
        }
        match found {
            Some(f) => {
                goal_arm.insert(g.name.clone(), f);
            }
            None => unmatched.push(g.name.clone()),
        }
    }
    // A scout slug's arms exist only once the goal is built AND its manifest is in the tree;
    // before that neither arm can be measured. Other goals: built = a successful run.
    let ready = |g: &str, ci: usize| -> bool {
        if ctxs[ci].input.slug.starts_with("scout-") {
            let f = inputs.builds.iter().find(|f| f.goal == g);
            (built(g) || f.is_some_and(|f| f.tag)) && f.is_some_and(|f| f.manifest)
        } else {
            built(g)
        }
    };
    let unbuilt_arms: BTreeSet<(usize, usize)> = goal_arm.iter().filter(|(g, v)| !ready(g, v.0)).map(|(_, v)| *v).collect();
    let unready_scout: BTreeSet<usize> = goal_arm.iter().filter(|(g, v)| ctxs[v.0].input.slug.starts_with("scout-") && !ready(g, v.0)).map(|(_, v)| v.0).collect();

    let mut dropped = Vec::new();
    let mut considered: Vec<Action> = Vec::new();
    let mut inc_draw_cache: Vec<Vec<(bool, f64)>> = Vec::new();
    let mut skip_slug: Vec<bool> = Vec::new();

    for (ci, c) in ctxs.iter().enumerate() {
        let slug = &c.input.slug;
        let sp = c.spec;
        let incumbent = &sp.incumbent;
        let outcome = engine::decide(sp, &c.input.candidates, c.rows)?;
        allocs.push(outcome.allocations.clone());
        let mut note = String::new();
        let mut skip = false;
        if outcome.action == "adopt" {
            note = format!("decide adopts {}: adoption for a release still needs the pre-registered held-out evaluation; no more exploration here", outcome.arm);
            skip = true;
        } else if outcome.action == "reject" {
            note = "decide has rejected every challenger".into();
            skip = true;
        }
        // Early rejection: anytime-valid, sticky, per arm.
        let (lo, hi) = dp.ranges.get(slug).map(|r| (r[0], r[1])).unwrap_or((0.0, 1.0));
        let full = |r: &&Row| r.kind == Kind::Measurement && c.model.names.iter().all(|m| r.metrics.contains_key(*m));
        let util = |r: &Row| {
            let get = |v: &str| r.metrics.get(v).copied().unwrap_or(f64::NAN);
            let u = c.model.utility.eval(&get);
            if u.is_finite() {
                ((u - lo) / (hi - lo)).clamp(0.0, 1.0)
            } else {
                0.0
            }
        };
        for a in c.arms.iter().filter(|a| pol.early_drop() && a.name != *incumbent && a.n > 0) {
            let order: Vec<(bool, f64)> = c.rows.iter().filter(full).filter(|r| r.arm == a.name || r.arm == *incumbent).map(|r| (r.arm == a.name, util(r))).collect();
            let stride = (order.len() / 200).max(1);
            if let Some(d) = seq::first_drop(&order, dp.alpha, dp.min_looks as usize, stride) {
                dropped.push(Dropped {
                    slug: slug.clone(),
                    arm: a.name.clone(),
                    look: d.look as u64,
                    n_arm: d.n_arm as u64,
                    n_inc: d.n_inc as u64,
                    arm_upper: round(d.arm_upper),
                    inc_lower: round(d.inc_lower),
                    tag: format!("drop:{slug}:{}", a.name),
                });
            }
        }
        let is_dropped = |arm: &str| dropped.iter().any(|d| d.slug == *slug && d.arm == arm);
        if !skip && !c.arms.iter().any(|a| a.name != *incumbent) {
            note = "no challenger arm".into();
            skip = true;
        }
        notes.push(SlugNote { slug: slug.clone(), incumbent: incumbent.clone(), decide_action: outcome.action.clone(), note });
        skip_slug.push(skip);
        // Incumbent posterior draws, once per slug.
        let inc_arm = &c.arms[c.inc];
        let mut rng = Rng::new(seed_for(dp.seed, &[if inc_arm.n == 0 { "" } else { slug.as_str() }, "incumbent"]));
        let draws: Vec<(bool, f64)> = if skip { Vec::new() } else { (0..dp.lift_samples).filter_map(|_| c.model.draw(c.inc, inc_arm, &mut rng).ok().map(|d| (d.1, d.2))).collect() };
        inc_draw_cache.push(draws);
        if skip {
            continue;
        }

        let slug_rows: Vec<&Row> = c.rows.iter().filter(|r| r.kind == Kind::Measurement).collect();
        let costs = |ai: usize, n: u64| -> (f64, f64, String) {
            let own: Vec<&Row> = slug_rows.iter().copied().filter(|r| r.arm == c.arms[ai].name).collect();
            let (lat, b1) = est("latency_s", &own, &slug_rows, &root_pool, dp.default_latency_s, dp.prior_n);
            let (cost, b2) = est("cost_usd", &own, &slug_rows, &root_pool, dp.default_cost_usd, dp.prior_n);
            (n as f64 * lat / 3600.0, n as f64 * cost, format!("{b1}; {b2}"))
        };
        let paired_slug = sp.params.pairing.as_deref() != Some("unpaired");
        let tasks_of = |arm: &str| -> BTreeSet<&str> { slug_rows.iter().filter(|r| r.arm == arm && c.model.names.iter().all(|m| r.metrics.contains_key(*m))).map(|r| r.task.as_str()).collect() };
        let live = |ai: usize| -> bool { !outcome.rejected.contains(&c.arms[ai].name) && !is_dropped(&c.arms[ai].name) && !unbuilt_arms.contains(&(ci, ai)) };
        for (ai, a) in c.arms.iter().enumerate() {
            let rejected = outcome.rejected.contains(&a.name);
            if rejected || is_dropped(&a.name) || unbuilt_arms.contains(&(ci, ai)) || unready_scout.contains(&ci) || (ai == c.inc && a.n >= sp.params.min_trials) {
                continue;
            }
            let mut best: Option<Action> = None;
            for m in &dp.size_multiples {
                let n = pol.batch.unwrap_or(sp.params.batch) * m;
                let (kg, reach) = if pol.is_kg() { gain(c, ai, n, dp, &inc_draw_cache[ci]) } else { (0.0, 0.0) };
                let value = kg * reach;
                let (mut h, mut d, mut basis) = costs(ai, n);
                // Paired allocation: the other arm's tasks this arm lacks first, then new tasks for both.
                let mut pair = None;
                if paired_slug {
                    let partner = if ai == c.inc { (0..c.arms.len()).find(|&j| j != c.inc && live(j)) } else { Some(c.inc) };
                    if let Some(pj) = partner {
                        let have = tasks_of(&a.name);
                        let reference: BTreeSet<&str> =
                            if ai == c.inc { (0..c.arms.len()).filter(|&j| j != c.inc && live(j)).flat_map(|j| tasks_of(&c.arms[j].name)).collect() } else { tasks_of(&c.arms[c.inc].name) };
                        let missing: Vec<String> = reference.difference(&have).take(n as usize).map(|t| t.to_string()).collect();
                        let new_tasks = n - missing.len() as u64;
                        if new_tasks > 0 {
                            let (ph, pd, _) = costs(pj, new_tasks);
                            h += ph;
                            d += pd;
                            basis = format!("{basis}; plus {new_tasks} new tasks of {} run together", c.arms[pj].name);
                        }
                        pair = Some(Pair { with_arm: c.arms[pj].name.clone(), tasks: missing, new_tasks, counted_in: None });
                    }
                }
                let act = scored(
                    Action {
                        pair: None,
                        kind: "measure".into(),
                        slug: Some(slug.clone()),
                        arm: Some(a.name.clone()),
                        goal: None,
                        n,
                        value,
                        p_reach: reach,
                        p_build: None,
                        hours: h,
                        usd: d,
                        value_per_hour: 0.0,
                        value_per_usd: 0.0,
                        score: 0.0,
                        cost_basis: basis,
                        prior_basis: c.prior_basis[ai].clone(),
                        tag: Some(format!("measure:{slug}:{}", a.name)),
                        note: format!("knowledge gradient {kg:.6}"),
                    },
                    hours,
                    usd,
                    dp,
                );
                let mut act = act;
                act.pair = pair;
                if !pol.is_kg() {
                    // Baseline policies rank by their own rule, not by value.
                    let pos = c.input.candidates.iter().position(|x| x.arm == a.name).map_or(0, |p| p + 1);
                    act.score = match pol.kind {
                        super::policy::Kind::Fifo => -((ci * 100_000 + pos) as f64),
                        super::policy::Kind::Uniform => -(a.n as f64) - ci as f64 * 1e-6,
                        _ => allocs[ci].get(&a.name).copied().unwrap_or(0) as f64 - ci as f64 * 1e-6,
                    };
                    act.note = format!("policy {}", pol.name());
                }
                if best.as_ref().is_none_or(|b| act.score > b.score) {
                    best = Some(act);
                }
            }
            considered.extend(best);
        }
    }

    // Builds.
    for g in &inputs.goals {
        let Some(&(ci, ai)) = goal_arm.get(&g.name) else { continue };
        if ready(&g.name, ci) || skip_slug[ci] {
            continue;
        }
        let c = &ctxs[ci];
        let slug = &c.input.slug;
        if dropped.iter().any(|d| d.slug == *slug && d.arm == c.arms[ai].name) {
            continue;
        }
        let mine: Vec<&RunStat> = inputs.runs.iter().filter(|r| r.goal.as_deref() == Some(&g.name)).collect();
        let (pool, basis): (Vec<&RunStat>, String) = if mine.is_empty() {
            (inputs.runs.iter().collect(), format!("pool of {} past runs (none for this goal)", inputs.runs.len()))
        } else {
            (mine.clone(), format!("{} past runs of this goal", mine.len()))
        };
        let (bh, bu, bbasis) = if pool.is_empty() {
            (dp.default_build_hours, dp.default_build_usd, "default build cost (no run logs)".to_string())
        } else {
            let k = pool.len() as f64;
            (pool.iter().map(|r| r.wall_ms as f64).sum::<f64>() / k / 3.6e6, pool.iter().map(|r| r.cost_usd).sum::<f64>() / k, basis)
        };
        let p_build = (1.0 + pool.iter().filter(|r| r.success).count() as f64) / (2.0 + pool.len() as f64);
        let need = c.spec.params.min_trials.saturating_sub(c.arms[ai].n).max(1);
        let (kg, reach) = gain(c, ai, need, dp, &inc_draw_cache[ci]);
        let slug_rows: Vec<&Row> = c.rows.iter().filter(|r| r.kind == Kind::Measurement).collect();
        let own: Vec<&Row> = slug_rows.iter().copied().filter(|r| r.arm == c.arms[ai].name).collect();
        let mut root_pool2: BTreeMap<&str, (f64, u64)> = BTreeMap::new();
        for (k, v) in &root_pool {
            root_pool2.insert(*k, *v);
        }
        let (lat, b1) = est("latency_s", &own, &slug_rows, &root_pool2, dp.default_latency_s, dp.prior_n);
        let (cost, b2) = est("cost_usd", &own, &slug_rows, &root_pool2, dp.default_cost_usd, dp.prior_n);
        let (mut h, mut d) = (bh + need as f64 * lat / 3600.0, bu + need as f64 * cost);
        let mut both = String::new();
        if unready_scout.contains(&ci) {
            // The incumbent ("without") arm needs its min_trials too, after the build.
            let need_inc = c.spec.params.min_trials.saturating_sub(c.arms[c.inc].n);
            let own_inc: Vec<&Row> = slug_rows.iter().copied().filter(|r| r.arm == c.arms[c.inc].name).collect();
            let (l2, _) = est("latency_s", &own_inc, &slug_rows, &root_pool2, dp.default_latency_s, dp.prior_n);
            let (c2, _) = est("cost_usd", &own_inc, &slug_rows, &root_pool2, dp.default_cost_usd, dp.prior_n);
            h += need_inc as f64 * l2 / 3600.0;
            d += need_inc as f64 * c2;
            both = format!("; plus {need_inc} trials of {}", c.arms[c.inc].name);
        }
        let value = kg * reach * p_build;
        considered.push(scored(
            Action {
                pair: None,
                kind: "build".into(),
                slug: Some(slug.clone()),
                arm: Some(c.arms[ai].name.clone()),
                goal: Some(g.name.clone()),
                n: need,
                value,
                p_reach: reach,
                p_build: Some(p_build),
                hours: h,
                usd: d,
                value_per_hour: 0.0,
                value_per_usd: 0.0,
                score: 0.0,
                cost_basis: format!("build: {bbasis}; then {need} trials: {b1}; {b2}{both}"),
                prior_basis: c.prior_basis[ai].clone(),
                tag: Some(format!("build:{}", g.name)),
                note: format!(
                    "knowledge gradient {kg:.6}{}",
                    if unready_scout.contains(&ci) { "; neither arm is measurable before this build (no build, or no bench/integrations manifest)" } else { "" }
                ),
            },
            hours,
            usd,
            dp,
        ));
    }

    let tie = |a: &Action| seed_for(dp.seed, &["tie", a.goal.as_deref().unwrap_or("")]);
    considered.sort_by(|a, b| b.score.total_cmp(&a.score).then_with(|| tie(a).cmp(&tie(b))).then_with(|| (&a.kind, &a.slug, &a.arm, &a.goal).cmp(&(&b.kind, &b.slug, &b.arm, &b.goal))));
    let (mut h_left, mut u_left) = (hours, usd);
    let mut actions: Vec<Action> = Vec::new();
    for a in &considered {
        if actions.len() as u64 >= dp.max_actions {
            break;
        }
        if (pol.is_kg() && a.value <= dp.min_value) || (!pol.is_kg() && a.kind == "build") || a.hours > h_left || a.usd > u_left {
            continue;
        }
        h_left -= a.hours;
        u_left -= a.usd;
        actions.push(a.clone());
    }
    let (hours_planned, usd_planned) = (hours - h_left, usd - u_left);
    // A measure action on tasks the other arm has not run comes with the other arm's matching action.
    let companions: Vec<Action> = actions
        .iter()
        .filter(|a| a.kind == "measure")
        .filter_map(|a| {
            let p = a.pair.as_ref().filter(|p| p.new_tasks > 0)?;
            let slug = a.slug.clone()?;
            let tag = format!("measure:{slug}:{}", p.with_arm);
            Some(Action {
                pair: Some(Pair { with_arm: a.arm.clone().unwrap_or_default(), tasks: Vec::new(), new_tasks: p.new_tasks, counted_in: a.tag.clone() }),
                kind: "measure".into(),
                slug: Some(slug),
                arm: Some(p.with_arm.clone()),
                goal: None,
                n: p.new_tasks,
                value: 0.0,
                p_reach: 0.0,
                p_build: None,
                hours: 0.0,
                usd: 0.0,
                value_per_hour: 0.0,
                value_per_usd: 0.0,
                score: 0.0,
                cost_basis: format!("counted in {}", a.tag.clone().unwrap_or_default()),
                prior_basis: String::new(),
                tag: Some(tag),
                note: format!("the same {} new tasks as the paired action on {}", p.new_tasks, a.arm.clone().unwrap_or_default()),
            })
        })
        .collect();
    actions.extend(companions);
    for d in &dropped {
        actions.insert(
            0,
            Action {
                pair: None,
                kind: "drop".into(),
                slug: Some(d.slug.clone()),
                arm: Some(d.arm.clone()),
                goal: None,
                n: 0,
                value: 0.0,
                p_reach: 0.0,
                p_build: None,
                hours: 0.0,
                usd: 0.0,
                value_per_hour: 0.0,
                value_per_usd: 0.0,
                score: 0.0,
                cost_basis: "free".into(),
                prior_basis: String::new(),
                tag: Some(d.tag.clone()),
                note: format!("anytime-valid test at level {}: arm upper bound {} < incumbent lower bound {} after {} + {} rows", dp.alpha, d.arm_upper, d.inc_lower, d.n_arm, d.n_inc),
            },
        );
    }
    if !actions.iter().any(|a| a.kind == "measure" || a.kind == "build") {
        actions.push(Action {
            pair: None,
            kind: "hold".into(),
            slug: None,
            arm: None,
            goal: None,
            n: 0,
            value: 0.0,
            p_reach: 0.0,
            p_build: None,
            hours: 0.0,
            usd: 0.0,
            value_per_hour: 0.0,
            value_per_usd: 0.0,
            score: 0.0,
            cost_basis: String::new(),
            prior_basis: String::new(),
            tag: None,
            note: "nothing is worth its cost within the budget".into(),
        });
    }
    let authorized: BTreeSet<String> = actions.iter().filter_map(|a| a.tag.clone()).collect();
    considered.truncate(50);
    // `decide` is the only component that adopts; nothing here may say so.
    debug_assert!(authorized.iter().all(|t| t.starts_with("measure:") || t.starts_with("build:") || t.starts_with("drop:")));
    notes.extend(skipped.into_iter().map(|(slug, e)| SlugNote { slug, incumbent: String::new(), decide_action: "skipped".into(), note: e }));
    let _ = decide::ENGINE_VERSION;
    Ok(Plan {
        actions,
        authorized_tags: authorized.into_iter().collect(),
        considered,
        dropped,
        slugs: notes,
        unmatched_goals: unmatched,
        tie_seed: dp.seed,
        hours_budget: hours,
        usd_budget: usd,
        hours_planned: round(hours_planned),
        usd_planned: round(usd_planned),
    })
}

/// Fill in value per hour and per dollar and the weighted, budget-normalized score:
/// `w * (value / hours) * H + (1 - w) * (value / usd) * B`.
fn scored(mut a: Action, hours_budget: f64, usd_budget: f64, dp: &DParams) -> Action {
    a.value = fin(a.value);
    a.value_per_hour = fin(a.value / a.hours.max(1e-3));
    a.value_per_usd = fin(a.value / a.usd.max(1e-2));
    a.score = fin(dp.weight_hours * a.value_per_hour * hours_budget + (1.0 - dp.weight_hours) * a.value_per_usd * usd_budget);
    a
}
