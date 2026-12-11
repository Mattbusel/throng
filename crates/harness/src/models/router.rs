//! Routing from verified outcomes: a global table of (task kind, model) ->
//! attempts / verified passes / tokens / cost, merged from calibration
//! (`<home>/outcomes.jsonl`) and every project's knowledge ladder, and a
//! [`Router`] that picks the model with the lowest expected cost per verified
//! pass.

use super::{Registry, Route};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;

/// Beta prior on a model's pass rate: Beta(1, 1), i.e. one imaginary pass and one failure.
const PRIOR_PASS: f64 = 1.0;
const PRIOR_FAIL: f64 = 1.0;
/// Nominal cost of an attempt in USD, so a free model that keeps failing is
/// not "free": its failures still cost time and an escalation.
const ATTEMPT_FLOOR_USD: f64 = 0.0005;
/// Calibration attempts a newcomer needs on a kind before it may enter routing.
pub const MIN_CALIBRATION: u64 = 3;
/// Share of a task's tokens that are input when pricing from the registry.
const INPUT_SHARE: f64 = 0.75;

/// One verified-or-not result of a model on a task kind.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Outcome {
    pub ts_ms: u64,
    /// Registry id of the model.
    pub model: String,
    /// The route used, `provider/model`.
    pub route: String,
    pub kind: String,
    #[serde(default)]
    pub task: String,
    #[serde(default)]
    pub suite: u32,
    pub passed: bool,
    pub tokens: u64,
    pub cost_usd: f64,
    pub latency_ms: u64,
    /// "calibration" for suite runs.
    #[serde(default)]
    pub source: String,
}

pub fn outcomes_path(home: &Path) -> std::path::PathBuf {
    home.join("outcomes.jsonl")
}

pub fn read_outcomes(home: &Path) -> Vec<Outcome> {
    std::fs::read_to_string(outcomes_path(home)).map(|t| t.lines().filter_map(|l| serde_json::from_str(l).ok()).collect()).unwrap_or_default()
}

pub fn append_outcome(home: &Path, o: &Outcome) -> std::io::Result<()> {
    std::fs::create_dir_all(home)?;
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(outcomes_path(home))?;
    writeln!(f, "{}", serde_json::to_string(o).unwrap_or_default())
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Counter {
    pub attempts: u64,
    pub passes: u64,
    pub tokens: u64,
    pub cost_usd: f64,
    /// Has evidence from real work (a project's ladder), not only calibration.
    pub established: bool,
}

impl Counter {
    /// Posterior mean pass rate under the Beta prior.
    pub fn pass_rate(&self) -> f64 {
        (self.passes as f64 + PRIOR_PASS) / (self.attempts as f64 + PRIOR_PASS + PRIOR_FAIL)
    }
    fn add(&mut self, o: &Counter) {
        self.attempts += o.attempts;
        self.passes += o.passes;
        self.tokens += o.tokens;
        self.cost_usd += o.cost_usd;
        self.established |= o.established;
    }
}

/// kind -> model id -> counters.
#[derive(Clone, Debug, Default)]
pub struct OutcomeTable {
    pub by_kind: BTreeMap<String, BTreeMap<String, Counter>>,
}

impl OutcomeTable {
    pub fn add(&mut self, kind: &str, model: &str, c: Counter) {
        self.by_kind.entry(kind.to_string()).or_default().entry(model.to_string()).or_default().add(&c);
    }

    /// outcomes.jsonl under `home` plus every project ladder under `data_dir/knowledge`.
    pub fn load(home: &Path, data_dir: &Path, reg: &Registry) -> OutcomeTable {
        let mut t = OutcomeTable::default();
        for o in read_outcomes(home) {
            let est = o.source != "calibration";
            t.add(&o.kind, &o.model, Counter { attempts: 1, passes: o.passed as u64, tokens: o.tokens, cost_usd: o.cost_usd, established: est });
        }
        if let Ok(rd) = std::fs::read_dir(data_dir.join("knowledge")) {
            for d in rd.flatten() {
                let Ok(text) = std::fs::read_to_string(d.path().join("stats.json")) else { continue };
                let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else { continue };
                let Some(kinds) = v["ladder"].as_object() else { continue };
                for (kind, models) in kinds {
                    for (label, s) in models.as_object().into_iter().flatten() {
                        let attempts = s["attempts"].as_u64().unwrap_or(0);
                        if attempts == 0 {
                            continue;
                        }
                        let id = reg.resolve_label(label).map(|e| e.id.clone()).unwrap_or_else(|| label.clone());
                        t.add(
                            kind,
                            &id,
                            Counter {
                                attempts,
                                passes: s["verified"].as_u64().unwrap_or(0),
                                tokens: s["tokens"].as_u64().unwrap_or(0),
                                cost_usd: s["cost_usd"].as_f64().unwrap_or(0.0),
                                established: true,
                            },
                        );
                    }
                }
            }
        }
        t
    }

    pub fn get(&self, kind: &str, model: &str) -> Option<&Counter> {
        self.by_kind.get(kind).and_then(|m| m.get(model))
    }

    /// Counters over all kinds.
    pub fn overall(&self, model: &str) -> Counter {
        let mut c = Counter::default();
        for m in self.by_kind.values() {
            if let Some(x) = m.get(model) {
                c.add(x);
            }
        }
        c
    }
}

/// What the router chose.
#[derive(Clone, Debug, PartialEq)]
pub struct Pick {
    pub id: String,
    pub route: Route,
    pub pass_rate: f64,
    pub cost_per_attempt: f64,
    /// Expected USD per verified pass.
    pub cost_per_pass: f64,
}

pub struct Router {
    pub registry: Registry,
    pub table: OutcomeTable,
    usable: Option<Box<dyn Fn(&Route) -> bool + Send + Sync>>,
}

struct Cand<'a> {
    id: &'a str,
    c: &'a Counter,
    cpa: f64,
    ecpp: f64,
    price: f64,
}

impl Router {
    pub fn new(registry: Registry, table: OutcomeTable) -> Router {
        Router { registry, table, usable: None }
    }

    /// Load registry and outcome table from disk.
    pub fn load(home: &Path, data_dir: &Path) -> Router {
        let registry = Registry::load(home);
        let table = OutcomeTable::load(home, data_dir, &registry);
        Router::new(registry, table)
    }

    /// Only consider routes the caller can actually use (keys present, server up).
    pub fn with_usable(mut self, f: impl Fn(&Route) -> bool + Send + Sync + 'static) -> Router {
        self.usable = Some(Box::new(f));
        self
    }

    fn route_for(&self, id: &str) -> Option<Route> {
        let e = self.registry.get(id)?;
        let ok = |r: &&Route| self.usable.as_ref().map(|f| f(r)).unwrap_or(true);
        // Direct routes first: no middleman margin, one fewer hop.
        e.routes.iter().filter(ok).min_by_key(|r| (!r.is_direct(), r.label())).cloned()
    }

    /// Expected cost of one attempt: the registry's price over the model's
    /// observed tokens per attempt, else the observed average cost.
    fn cost_per_attempt(&self, id: &str, c: &Counter) -> f64 {
        if c.attempts == 0 {
            return 0.0;
        }
        let price = self.registry.get(id).and_then(|e| Some((e.price_in?, e.price_out?)));
        match price {
            Some((i, o)) if c.tokens > 0 => c.tokens as f64 / c.attempts as f64 * (i * INPUT_SHARE + o * (1.0 - INPUT_SHARE)) / 1e6,
            _ => c.cost_usd / c.attempts as f64,
        }
    }

    fn price_rank(&self, id: &str, cpa: f64) -> f64 {
        self.registry.get(id).and_then(|e| e.price_in).unwrap_or(cpa * 1e6)
    }

    fn candidates<'a>(&'a self, kind: &str) -> Vec<Cand<'a>> {
        let Some(m) = self.table.by_kind.get(kind) else { return vec![] };
        let mut all: Vec<Cand> = m
            .iter()
            .filter(|(id, _)| self.registry.get(id).is_none() || self.route_for(id).is_some())
            .map(|(id, c)| {
                let cpa = self.cost_per_attempt(id, c);
                Cand { id, c, cpa, ecpp: cpa.max(ATTEMPT_FLOOR_USD) / c.pass_rate(), price: self.price_rank(id, cpa) }
            })
            .collect();
        // Established models are routable. A newcomer (calibration only) is
        // admitted only when it beats the best established one on cost per
        // verified pass; with nothing established on this kind there is
        // nothing to beat.
        let best_established = all.iter().filter(|x| x.c.established).map(|x| x.ecpp).fold(f64::INFINITY, f64::min);
        let have_established = best_established.is_finite();
        all.retain(|x| x.c.established || !have_established && x.c.attempts >= MIN_CALIBRATION || have_established && x.c.attempts >= MIN_CALIBRATION && x.ecpp < best_established);
        all
    }

    /// Models in routing for a kind, cheapest rung first (by input price).
    pub fn rungs(&self, kind: &str) -> Vec<String> {
        let mut c = self.candidates(kind);
        c.sort_by(|a, b| a.price.partial_cmp(&b.price).unwrap_or(std::cmp::Ordering::Equal).then(a.id.cmp(b.id)));
        c.into_iter().map(|x| x.id.to_string()).collect()
    }

    /// Is this model routable for this kind (established, or a calibrated newcomer that earned it)?
    pub fn admitted(&self, kind: &str, id: &str) -> bool {
        self.candidates(kind).iter().any(|c| c.id == id)
    }

    /// The model with the lowest expected cost per verified pass for a task
    /// kind. `max_rung` limits the pick to the n+1 cheapest rungs (0 = the
    /// bottom rung only); `budget` is the most USD one attempt may be expected
    /// to cost. Kinds with no outcomes borrow the "bug" table.
    pub fn pick(&self, kind: &str, max_rung: Option<usize>, budget: Option<f64>) -> Option<Pick> {
        let mut c = self.candidates(kind);
        let mut kind = kind;
        if c.is_empty() && kind != "bug" {
            kind = "bug";
            c = self.candidates(kind);
        }
        let _ = kind;
        c.sort_by(|a, b| a.price.partial_cmp(&b.price).unwrap_or(std::cmp::Ordering::Equal).then(a.id.cmp(b.id)));
        if let Some(n) = max_rung {
            c.truncate(n + 1);
        }
        let best = c.into_iter().filter(|x| budget.map(|b| x.cpa <= b).unwrap_or(true)).min_by(|a, b| {
            a.ecpp.partial_cmp(&b.ecpp).unwrap_or(std::cmp::Ordering::Equal).then(b.c.pass_rate().partial_cmp(&a.c.pass_rate()).unwrap_or(std::cmp::Ordering::Equal)).then(a.id.cmp(b.id))
        })?;
        let route = self.route_for(best.id).or_else(|| {
            // Ids from a ladder that the registry does not know: `provider/model`.
            let (p, m) = best.id.split_once('/')?;
            Some(Route { provider: p.into(), model: m.into(), price_in: None, price_out: None, cache_read: None, cache_write: None })
        })?;
        Some(Pick { id: best.id.to_string(), route, pass_rate: best.c.pass_rate(), cost_per_attempt: best.cpa, cost_per_pass: best.ecpp })
    }

    /// Kinds for which this model is currently the pick.
    pub fn picked_kinds(&self, id: &str) -> Vec<String> {
        self.table.by_kind.keys().filter(|k| self.pick(k, None, None).map(|p| p.id == id).unwrap_or(false)).cloned().collect()
    }

    /// Beta(alpha, beta) pseudo-counts for a bandit over models on a kind
    /// (evolve's prior): the global record, never more than 8 observations so
    /// local evidence still moves it.
    pub fn bandit_prior(&self, kind: &str, id: &str) -> (f64, f64) {
        match self.table.get(kind, id) {
            Some(c) if c.attempts > 0 => {
                let scale = (8.0 / c.attempts as f64).min(1.0);
                (PRIOR_PASS + c.passes as f64 * scale, PRIOR_FAIL + (c.attempts - c.passes) as f64 * scale)
            }
            _ => (PRIOR_PASS, PRIOR_FAIL),
        }
    }

    /// Index into `labels` (`provider/model`, cheapest first) of the rung a
    /// task of `kind` should start on, by global verified cost; None when
    /// nothing global applies to these labels.
    pub fn start_rung(&self, labels: &[String], kind: &str) -> Option<usize> {
        let mut kinds = vec![kind];
        if kind != "bug" {
            kinds.push("bug");
        }
        for k in kinds {
            let rungs = self.candidates(k);
            let mut best: Option<(usize, f64)> = None;
            for (i, l) in labels.iter().enumerate() {
                let id = match self.registry.resolve_label(l) {
                    Some(e) => e.id.clone(),
                    None => l.clone(),
                };
                if let Some(c) = rungs.iter().find(|c| c.id == id) {
                    if best.map(|b| c.ecpp < b.1).unwrap_or(true) {
                        best = Some((i, c.ecpp));
                    }
                }
            }
            if let Some((i, _)) = best {
                return Some(i);
            }
        }
        None
    }
}

/// Process-wide router for the default home, refreshed every 30 seconds;
/// None until `throng models sync` has created a registry. This is how the
/// cost ladder and role defaults consult the global table.
pub fn global() -> Option<std::sync::Arc<Router>> {
    use parking_lot::Mutex;
    static G: std::sync::OnceLock<Mutex<Option<(std::time::Instant, Option<std::sync::Arc<Router>>)>>> = std::sync::OnceLock::new();
    let g = G.get_or_init(Default::default);
    let mut g = g.lock();
    if let Some((t, r)) = &*g {
        if t.elapsed() < std::time::Duration::from_secs(30) {
            return r.clone();
        }
    }
    let home = super::home_dir();
    let r = Registry::exists(&home).then(|| std::sync::Arc::new(Router::load(&home, &throng_engine::default_data_dir())));
    *g = Some((std::time::Instant::now(), r.clone()));
    r
}

impl Router {
    /// Expected USD per verified pass over all kinds, None before any outcome.
    pub fn cost_per_pass_overall(&self, id: &str) -> Option<f64> {
        let c = self.table.overall(id);
        if c.attempts == 0 {
            return None;
        }
        let cpa = self.cost_per_attempt(id, &c);
        Some(cpa.max(ATTEMPT_FLOOR_USD) / c.pass_rate())
    }
}
