//! `throng discover simulate`: replay a root's logged evidence as a simulator
//! and score scheduling policies on it. See docs/discover.md.
//!
//! For each (policy, seed) the policy repeatedly chooses which arm to sample
//! next from the rows the simulated run has drawn so far (the real planner,
//! `plan::plan`, run on those rows only); the arm's next outcome is drawn from
//! its logged rows (a seeded shuffle, without replacement) and, once those are
//! used up, from the posterior (Beta for bernoulli metrics, a resampled logged
//! row for the rest). Every row costs its own `latency_s` and `cost_usd`. A
//! slug ends when decide would adopt or reject (or the early-rejection test
//! has dropped every challenger). Scoring uses the full-data answer, which no
//! policy ever sees. The draws of arm k are the same for every policy of a
//! seed, so policies are compared on common random numbers.

use super::plan::{self, seed_for};
use super::policy::{self, Choice, Policy};
use super::{DSpec, Inputs, SlugInput};
use crate::decide::engine::{self, Rng};
use crate::decide::evidence::{self, Kind, Row, Source};
use crate::decide::{self, expr, Candidate, MetricKind, Origin, Spec};
use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

pub const SUITE: &str = "discover-sim";
const MC_CAP: u64 = 1000;
const KG_CAP: u64 = 60;
const LIFT_CAP: u64 = 40;
/// A slug gets at most this many times its logged rows before it counts as open.
const TRIAL_FACTOR: u64 = 3;

#[derive(Clone, Debug)]
pub struct Opts {
    pub policies: Vec<Policy>,
    pub seeds: u64,
    /// Stop the run after this many simulated hours (default: half the hours
    /// the logged rows cost, so policies are compared on what they get done early).
    pub hours: Option<f64>,
}

struct World {
    slug: String,
    spec: Spec,
    spec_text: String,
    cands: Vec<Candidate>,
    pools: BTreeMap<String, Vec<Row>>,
    answer: String,
    full_u: BTreeMap<String, f64>,
    cap: u64,
    head: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Step {
    pub slug: String,
    pub arm: String,
    pub n: u64,
    /// Simulated rows (all slugs) that existed before this step: the policy saw these and no others.
    pub rows_visible: u64,
    pub hours_before: f64,
    /// The policy had nothing to measure, so the least-measured arm was taken.
    pub fallback: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SlugEnd {
    pub slug: String,
    /// "adopt", "reject" or "open".
    pub state: String,
    pub arm: Option<String>,
    pub at_hours: f64,
    pub at_usd: f64,
    /// Full-data lift of the adopted arm over the incumbent.
    pub lift: f64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RunResult {
    pub policy: String,
    pub seed: u64,
    pub gain: f64,
    pub hours: f64,
    pub usd: f64,
    pub verified_gain_per_hour: f64,
    pub verified_gain_per_dollar: f64,
    pub wrong_drops: u64,
    pub wrong_adopts: u64,
    pub horizon_hours: Option<f64>,
    pub ends: Vec<SlugEnd>,
    pub steps: Vec<Step>,
}

fn mean(rows: &[Row], m: &str) -> f64 {
    rows.iter().map(|r| r.metrics[m]).sum::<f64>() / rows.len() as f64
}

fn load_worlds(root: &Path) -> Result<Vec<World>> {
    let (slugs, _) = super::read_slugs(root);
    let mut out = Vec::new();
    for s in slugs {
        let mut spec = Spec::parse(&s.spec)?;
        spec.params.mc_samples = spec.params.mc_samples.min(MC_CAP);
        let rows = evidence::read(root, &s.slug)?;
        let mut pools: BTreeMap<String, Vec<Row>> = BTreeMap::new();
        for r in rows.rows.iter().filter(|r| r.kind == Kind::Measurement && spec.metrics.iter().all(|m| r.metrics.contains_key(&m.name))) {
            pools.entry(r.arm.clone()).or_default().push(r.clone());
        }
        for v in pools.values_mut() {
            v.sort_by_key(|r| (r.ts, r.seq));
        }
        if !pools.contains_key(&spec.incumbent) || pools.len() < 2 {
            continue;
        }
        let cands: Vec<Candidate> = s.candidates.iter().filter(|c| pools.contains_key(&c.arm) || c.arm == spec.incumbent).cloned().collect();
        let utility = expr::parse(&spec.utility)?;
        let constraints: Vec<expr::Expr> = spec.constraints.iter().map(|c| expr::parse(c)).collect::<Result<_>>()?;
        let mut full_u = BTreeMap::new();
        let mut feasible = BTreeMap::new();
        for (arm, rs) in &pools {
            let means: BTreeMap<&str, f64> = spec.metrics.iter().map(|m| (m.name.as_str(), mean(rs, &m.name))).collect();
            let get = |v: &str| means.get(v).copied().unwrap_or(f64::NAN);
            full_u.insert(arm.clone(), utility.eval(&get));
            feasible.insert(arm.clone(), constraints.iter().all(|c| c.eval(&get) <= 0.0));
        }
        let mut answer = spec.incumbent.clone();
        let mut best = if feasible[&answer] { full_u[&answer] } else { f64::NEG_INFINITY };
        for (arm, u) in &full_u {
            if feasible[arm] && u.is_finite() && *u > best {
                best = *u;
                answer = arm.clone();
            }
        }
        let cap = TRIAL_FACTOR * pools.values().map(|v| v.len() as u64).sum::<u64>();
        let spec_text = toml::to_string(&spec)?;
        out.push(World { slug: s.slug, spec, spec_text, cands, pools, answer, full_u, cap, head: rows.head });
    }
    Ok(out)
}

/// One arm's stream of outcomes: its logged rows in a seeded order, then the posterior.
struct Stream {
    order: Vec<usize>,
    cursor: usize,
    rng: Rng,
}

impl Stream {
    fn new(seed: u64, w: &World, arm: &str) -> Stream {
        let mut rng = Rng::new(seed_for(seed, &[&w.slug, arm, "pool"]));
        let mut order: Vec<usize> = (0..w.pools[arm].len()).collect();
        for i in (1..order.len()).rev() {
            let j = (rng.f64() * (i + 1) as f64) as usize;
            order.swap(i, j.min(i));
        }
        Stream { order, cursor: 0, rng }
    }

    fn next(&mut self, w: &World, arm: &str) -> (BTreeMap<String, f64>, u64) {
        let pool = &w.pools[arm];
        if self.cursor < self.order.len() {
            let r = &pool[self.order[self.cursor]];
            self.cursor += 1;
            return (r.metrics.clone(), r.ts);
        }
        let base = &pool[((self.rng.f64() * pool.len() as f64) as usize).min(pool.len() - 1)];
        let mut metrics = base.metrics.clone();
        for m in w.spec.metrics.iter().filter(|m| m.kind == MetricKind::Bernoulli) {
            let s = pool.iter().filter(|r| r.metrics[&m.name] == 1.0).count() as f64;
            let theta = self.rng.beta(1.0 + s, 1.0 + pool.len() as f64 - s);
            metrics.insert(m.name.clone(), (self.rng.f64() < theta) as u8 as f64);
        }
        (metrics, base.ts)
    }
}

struct SlugState {
    rows: Vec<Row>,
    streams: BTreeMap<String, Stream>,
    drawn: BTreeMap<String, u64>,
    end: Option<(String, Option<String>, f64, f64)>,
    rejected: BTreeSet<String>,
    dropped: BTreeSet<String>,
    closed: bool,
}

fn run_one(worlds: &[World], dspec: &DSpec, spec_text: &str, pol: &Policy, seed: u64, horizon: Option<f64>) -> Result<RunResult> {
    let mut st: Vec<SlugState> = worlds
        .iter()
        .map(|_| SlugState { rows: Vec::new(), streams: BTreeMap::new(), drawn: BTreeMap::new(), end: None, rejected: BTreeSet::new(), dropped: BTreeSet::new(), closed: false })
        .collect();
    let (mut hours, mut usd) = (0.0f64, 0.0f64);
    let mut steps: Vec<Step> = Vec::new();
    let choice = Choice { name: pol.name(), source: "simulate".into() };
    let dp = &dspec.params;
    for _ in 0..100_000 {
        let live = |i: usize, st: &[SlugState]| st[i].end.is_none() && !st[i].closed;
        if !(0..worlds.len()).any(|i| live(i, &st)) || horizon.is_some_and(|h| hours >= h) {
            break;
        }
        let visible: u64 = st.iter().map(|s| s.rows.len() as u64).sum();
        let inputs = Inputs {
            spec: spec_text.to_string(),
            spec_blake3: String::new(),
            goals: Vec::new(),
            runs: Vec::new(),
            builds: Vec::new(),
            slugs: worlds
                .iter()
                .zip(&st)
                .map(|(w, s)| SlugInput {
                    slug: w.slug.clone(),
                    spec: w.spec_text.clone(),
                    spec_blake3: String::new(),
                    candidates: w.cands.clone(),
                    evidence_count: s.rows.len() as u64,
                    evidence_head: String::new(),
                })
                .collect(),
            policy: Some(choice.clone()),
            skipped: Vec::new(),
        };
        let rows: Vec<Vec<Row>> = st.iter().map(|s| s.rows.clone()).collect();
        let p = plan::plan(dspec, &inputs, &rows, 1e6, 1e6)?;
        for d in &p.dropped {
            if let Some(i) = worlds.iter().position(|w| w.slug == d.slug) {
                st[i].dropped.insert(d.arm.clone());
            }
        }
        // Early rejection of every challenger ends a slug as a reject.
        for (i, w) in worlds.iter().enumerate() {
            if !live(i, &st) {
                continue;
            }
            let all_out = w.pools.keys().filter(|a| **a != w.spec.incumbent).all(|a| st[i].dropped.contains(a) || st[i].rejected.contains(a));
            if all_out {
                st[i].end = Some(("reject".into(), None, hours, usd));
            }
        }
        let chosen = p.actions.iter().find(|a| a.kind == "measure").and_then(|a| {
            let i = worlds.iter().position(|w| Some(&w.slug) == a.slug.as_ref())?;
            (live(i, &st) && worlds[i].pools.contains_key(a.arm.as_ref()?)).then(|| (i, a.arm.clone().unwrap(), a.n))
        });
        let (i, arm, n, fallback) = match chosen {
            Some((i, a, n)) => (i, a, n, false),
            None => {
                let Some((i, a)) = (0..worlds.len())
                    .filter(|&i| live(i, &st))
                    .flat_map(|i| worlds[i].pools.keys().map(move |a| (i, a.clone())))
                    .min_by_key(|(i, a)| (st[*i].drawn.get(a).copied().unwrap_or(0), *i, a.clone()))
                else {
                    continue;
                };
                let n = worlds[i].spec.params.batch;
                (i, a, n, true)
            }
        };
        if !live(i, &st) {
            continue;
        }
        let w = &worlds[i];
        steps.push(Step { slug: w.slug.clone(), arm: arm.clone(), n, rows_visible: visible, hours_before: hours, fallback });
        let total: u64 = st[i].drawn.values().sum();
        for _ in 0..n.min(w.cap.saturating_sub(total)) {
            let s = &mut st[i];
            let stream = s.streams.entry(arm.clone()).or_insert_with(|| Stream::new(seed, w, &arm));
            let (metrics, ts) = stream.next(w, &arm);
            hours += metrics.get("latency_s").copied().unwrap_or(dp.default_latency_s) / 3600.0;
            usd += metrics.get("cost_usd").copied().unwrap_or(dp.default_cost_usd);
            let seq = s.rows.len() as u64 + 1;
            s.rows.push(Row {
                seq,
                ts,
                arm: arm.clone(),
                task: format!("sim{seq}"),
                kind: Kind::Measurement,
                metrics,
                source: Source { producer: "discover simulate".into(), file: String::new(), file_blake3: String::new(), command: String::new(), commit: String::new(), rescore_command: None },
                prev: String::new(),
            });
            *s.drawn.entry(arm.clone()).or_insert(0) += 1;
        }
        let out = engine::decide(&w.spec, &w.cands, &st[i].rows)?;
        st[i].rejected.extend(out.rejected.iter().cloned());
        if out.action == "adopt" || out.action == "reject" {
            st[i].end = Some((out.action.clone(), (out.action == "adopt").then(|| out.arm.clone()), hours, usd));
        } else if st[i].drawn.values().sum::<u64>() >= w.cap {
            st[i].closed = true;
        }
    }
    let (mut gain, mut wrong_adopts, mut wrong_drops) = (0.0, 0u64, 0u64);
    let mut ends = Vec::new();
    for (w, s) in worlds.iter().zip(&st) {
        let (state, arm, h, u) = s.end.clone().unwrap_or(("open".into(), None, hours, usd));
        let mut lift = 0.0;
        if let Some(a) = &arm {
            lift = w.full_u[a] - w.full_u[&w.spec.incumbent];
            gain += lift;
            wrong_adopts += (*a != w.answer) as u64;
        }
        if w.answer != w.spec.incumbent && (s.dropped.contains(&w.answer) || s.rejected.contains(&w.answer)) {
            wrong_drops += 1;
        }
        ends.push(SlugEnd { slug: w.slug.clone(), state, arm, at_hours: decide::round(h), at_usd: decide::round(u), lift: decide::round(lift) });
    }
    Ok(RunResult {
        policy: pol.name(),
        seed,
        gain: decide::round(gain),
        hours: decide::round(hours),
        usd: decide::round(usd),
        verified_gain_per_hour: decide::round(gain / hours.max(1e-3)),
        verified_gain_per_dollar: decide::round(gain / usd.max(1e-2)),
        wrong_drops,
        wrong_adopts,
        horizon_hours: horizon.map(decide::round),
        ends,
        steps,
    })
}

/// The simulator's view of a root: its decide slugs with logged rows. Seeds are 1..=N.
pub fn simulate(root: &Path, opts: &Opts) -> Result<(Vec<RunResult>, String)> {
    if opts.seeds == 0 {
        bail!("--seeds must be at least 1");
    }
    let mut dspec = match super::load_spec(root) {
        Ok((_, s)) => s,
        Err(_) => DSpec { objective: "simulate".into(), queues: Vec::new(), runs_dir: None, repo: None, params: super::DParams::default() },
    };
    dspec.queues.clear();
    dspec.runs_dir = None;
    dspec.params.kg_samples = dspec.params.kg_samples.min(KG_CAP);
    dspec.params.lift_samples = dspec.params.lift_samples.min(LIFT_CAP);
    let worlds = load_worlds(root)?;
    if worlds.is_empty() {
        bail!("nothing to simulate: no decide slug has logged rows for its incumbent and at least one other arm");
    }
    let spec_text = toml::to_string(&dspec)?;
    let logged_hours: f64 = worlds.iter().flat_map(|w| w.pools.values().flatten()).map(|r| r.metrics.get("latency_s").copied().unwrap_or(dspec.params.default_latency_s) / 3600.0).sum();
    let horizon = opts.hours.or((logged_hours > 0.0).then_some(0.5 * logged_hours));
    let mut h = blake3::Hasher::new();
    h.update(spec_text.as_bytes());
    for p in &opts.policies {
        h.update(p.name().as_bytes());
    }
    h.update(&opts.seeds.to_le_bytes());
    h.update(format!("{horizon:?}").as_bytes());
    for w in &worlds {
        h.update(w.slug.as_bytes());
        h.update(w.head.as_bytes());
    }
    let run_id = format!("dsim-{}", &h.finalize().to_hex()[..16]);

    let jobs: Vec<(usize, u64)> = (0..opts.policies.len()).flat_map(|p| (1..=opts.seeds).map(move |s| (p, s))).collect();
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).min(jobs.len()).max(1);
    let results: Vec<Result<RunResult>> = std::thread::scope(|sc| {
        let handles: Vec<_> = (0..threads)
            .map(|t| {
                let (jobs, worlds, dspec, spec_text) = (&jobs, &worlds, &dspec, &spec_text);
                sc.spawn(move || {
                    jobs.iter().enumerate().filter(|(k, _)| k % threads == t).map(|(k, &(p, s))| (k, run_one(worlds, dspec, spec_text, &opts.policies[p], s, horizon))).collect::<Vec<_>>()
                })
            })
            .collect();
        let mut all: Vec<(usize, Result<RunResult>)> = handles.into_iter().flat_map(|h| h.join().unwrap_or_default()).collect();
        all.sort_by_key(|(k, _)| *k);
        all.into_iter().map(|(_, r)| r).collect()
    });
    if results.len() != jobs.len() {
        bail!("a simulation thread failed");
    }
    Ok((results.into_iter().collect::<Result<Vec<_>>>()?, run_id))
}

/// Write `results.jsonl` (the `throng eval` results format, suite `discover-sim`)
/// and one output file per row under `out`. Returns the results path.
pub fn write_results(out: &Path, run_id: &str, runs: &[RunResult]) -> Result<PathBuf> {
    std::fs::create_dir_all(out)?;
    let mut lines = String::new();
    for r in runs {
        let rel = format!("outputs/{}/{}.json", r.policy.replace(':', "_"), r.seed);
        let file = out.join(&rel);
        std::fs::create_dir_all(file.parent().unwrap())?;
        let body = serde_json::to_string_pretty(r)?;
        std::fs::write(&file, &body)?;
        let row = json!({
            "run_id": run_id, "suite": SUITE, "task": r.seed.to_string(), "arm": r.policy, "trial": 0, "models": [],
            "metrics": {
                "verified_gain_per_hour": r.verified_gain_per_hour, "verified_gain_per_dollar": r.verified_gain_per_dollar,
                "wrong_drops": r.wrong_drops, "wrong_adopts": r.wrong_adopts, "hours": r.hours, "usd": r.usd,
            },
            "output_file": rel, "output_blake3": blake3::hash(body.as_bytes()).to_hex().to_string(), "commit": "discover-simulate",
        });
        lines.push_str(&serde_json::to_string(&row)?);
        lines.push('\n');
    }
    let p = out.join("results.jsonl");
    std::fs::write(&p, lines)?;
    Ok(p)
}

/// Create the `discover-policy` decide slug if needed, add an arm per policy and
/// import the results. Rows already imported (same run) are skipped: returns 0.
pub fn feed_slug(root: &Path, results: &Path, policies: &[Policy]) -> Result<usize> {
    let slug = policy::SLUG;
    if decide::load_spec(root, slug).is_err() {
        let m = |n: &str| decide::Metric { name: n.into(), kind: MetricKind::Continuous };
        let spec = Spec {
            objective: "pick the discover scheduling policy with the most verified gain per hour that never adopts a wrong arm in simulation".into(),
            utility: "verified_gain_per_hour".into(),
            incumbent: policy::DEFAULT.into(),
            metrics: vec![m("verified_gain_per_hour"), m("verified_gain_per_dollar"), m("wrong_drops"), m("wrong_adopts")],
            constraints: vec!["wrong_adopts".into()],
            params: decide::Params::default(),
        };
        decide::init(root, slug, &spec)?;
    }
    let have: Vec<String> = decide::candidates(root, slug)?.into_iter().map(|c| c.arm).collect();
    let mut names: Vec<String> = policies.iter().map(|p| p.name()).collect();
    names.push(policy::DEFAULT.into());
    for n in names {
        if !have.contains(&n) {
            let c = Candidate { arm: n.clone(), description: format!("discover scheduling policy {n}"), origin: Origin::Throng, tags: vec![], added_at: decide::now_ms() };
            if decide::candidates(root, slug)?.iter().all(|x| x.arm != n) {
                decide::add_arm(root, slug, &c)?;
            }
        }
    }
    match evidence::import(root, slug, results) {
        Ok(n) => Ok(n),
        Err(e) if format!("{e:#}").contains("already imported") => Ok(0),
        Err(e) => Err(e),
    }
}
