//! The counterfactual convergence loop.
//!
//! construct counterfactual realities -> derive causal variables (probes) ->
//! measure discrepancies -> delegate experiments to agents (concurrently, on
//! forks) -> measure what actually changed -> compare with predictions ->
//! invalidate unsupported assumptions -> reconstruct -> repeat, until the
//! terminal reality is empirically satisfied or a declared limit is hit.
//!
//! Runtime invariants enforced here, not by the model:
//! - the terminal reality never changes (fingerprint checked every iteration);
//! - success is declared only from probes the runtime itself executed;
//! - probes live outside the workspace and a probe that edits it is void;
//! - a refuted hypothesis cannot be re-proposed;
//! - a world is adopted only if it moves toward the terminal reality and
//!   breaks nothing that held (unless the feedback ablation is on);
//! - every budget (iterations, tokens, dollars, minutes) is hard.

use super::delegate::{Delegate, Report};
use super::ledger::{self, norm, Ledger, State};
use super::reality::*;
use super::reasoner::{self, Proposal, Reasoner};
use super::world;
use anyhow::{bail, Result};
use serde_json::json;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Clone, Debug)]
pub struct Config {
    pub objective: String,
    /// Terminal probe (shell command, test-runner output parsed).
    pub probe: String,
    pub workspace: PathBuf,
    pub state_dir: PathBuf,
    pub python: String,
    pub max_iterations: u32,
    pub max_tokens: u64,
    pub max_usd: f64,
    pub max_minutes: f64,
    /// Experiments delegated concurrently per iteration.
    pub parallel: usize,
    /// Counterfactual realities constructed at the start.
    pub counterfactuals: usize,
    pub ablate_counterfactuals: bool,
    pub ablate_mutation: bool,
    pub ablate_feedback: bool,
    pub probe_timeout: Duration,
    pub terminal_timeout: Duration,
    /// Command run in the workspace after each iteration (environment
    /// simulation for benchmarks); env CONVERGE_EXPERIMENTS = experiments so far.
    pub world_hook: Option<String>,
    pub repo_chars: usize,
    pub resume: bool,
    /// Path prefixes agents may not change (the terminal probe's tests):
    /// any edit there is discarded before measurement.
    pub protect: Vec<String>,
}

impl Config {
    pub fn new(objective: &str, probe: &str, workspace: &Path, state_dir: &Path) -> Config {
        Config {
            objective: objective.into(),
            probe: probe.into(),
            workspace: workspace.into(),
            state_dir: state_dir.into(),
            python: "python".into(),
            max_iterations: 6,
            max_tokens: 4_000_000,
            max_usd: 2.0,
            max_minutes: 40.0,
            parallel: 2,
            counterfactuals: 3,
            ablate_counterfactuals: false,
            ablate_mutation: false,
            ablate_feedback: false,
            probe_timeout: Duration::from_secs(30),
            terminal_timeout: Duration::from_secs(180),
            world_hook: None,
            repo_chars: 60_000,
            resume: false,
            protect: vec!["tests/".into()],
        }
    }
    pub fn arch(&self) -> String {
        let mut s = String::from("converger");
        if self.ablate_counterfactuals {
            s.push_str("-no-cf");
        }
        if self.ablate_mutation {
            s.push_str("-no-mutation");
        }
        if self.ablate_feedback {
            s.push_str("-no-feedback");
        }
        s
    }
}

pub struct Converger {
    pub cfg: Config,
    pub reasoner: Arc<dyn Reasoner>,
    pub delegate: Arc<dyn Delegate>,
    pub log: Arc<dyn Fn(&str) + Send + Sync>,
}

struct Outcome {
    exp: Experiment,
    fork: PathBuf,
    report: Report,
    terminal: TerminalReading,
    vars: BTreeMap<String, Reading>,
    acc: BTreeMap<String, Reading>,
}

impl Converger {
    fn say(&self, s: &str) {
        (self.log)(s);
    }

    fn snapshot_dir(&self) -> PathBuf {
        self.cfg.state_dir.join("world")
    }

    /// The world as it was when the run began: an immutable oracle that
    /// probes can compare against (behavior that must be preserved).
    fn origin_dir(&self) -> PathBuf {
        self.cfg.state_dir.join("origin")
    }

    /// Measure the world: terminal probe plus every live variable's probe.
    fn observe(&self, ws: &Path, s: &State) -> ObservedReality {
        let terminal = world::read_terminal(&self.cfg.probe, ws, self.cfg.terminal_timeout);
        let vars = self.read_vars(ws, s);
        let acceptance = self.read_acc(ws, s);
        ObservedReality { iteration: s.iteration, world: world::fingerprint(ws), terminal, variables: vars, acceptance }
    }

    fn read_acc(&self, ws: &Path, s: &State) -> BTreeMap<String, Reading> {
        let scratch = self.cfg.state_dir.join("probes");
        let origin = self.origin_dir();
        s.terminal.as_ref().map(|t| t.acceptance.iter().map(|a| (a.id.clone(), world::read_probe_with(&a.probe, &format!("acc-{}", a.id), ws, &scratch, &self.cfg.python, self.cfg.probe_timeout, Some(&origin)))).collect()).unwrap_or_default()
    }

    fn read_vars(&self, ws: &Path, s: &State) -> BTreeMap<String, Reading> {
        let scratch = self.cfg.state_dir.join("probes");
        let origin = self.origin_dir();
        s.variables.values().filter(|v| v.status != Status::Refuted).map(|v| (v.id.clone(), world::read_probe_with(&v.probe, &v.id, ws, &scratch, &self.cfg.python, self.cfg.probe_timeout, Some(&origin)))).collect()
    }

    fn over_budget(&self, s: &State, t0: Instant) -> Option<String> {
        if s.iteration >= self.cfg.max_iterations {
            return Some(format!("iteration limit {}", self.cfg.max_iterations));
        }
        if s.usage.tokens() >= self.cfg.max_tokens {
            return Some(format!("token limit {}", self.cfg.max_tokens));
        }
        if self.cfg.max_usd > 0.0 && s.usage.usd >= self.cfg.max_usd {
            return Some(format!("dollar limit {}", self.cfg.max_usd));
        }
        if t0.elapsed().as_secs_f64() / 60.0 >= self.cfg.max_minutes {
            return Some(format!("time limit {} min", self.cfg.max_minutes));
        }
        None
    }

    /// Converged: the terminal probe is satisfied and (when the Converger has
    /// a causal model) every live condition of the leading counterfactual holds.
    fn converged(&self, s: &State) -> bool {
        // Nothing can be declared met before the terminal reality has been
        // operationalized (sealed): a passing visible probe alone is not the objective.
        if !s.terminal.as_ref().is_some_and(|t| t.sealed) || !s.observed.terminal_met() {
            return false;
        }
        // With sealed acceptance clauses the objective itself is measured;
        // without them, the causal model must also agree.
        if self.cfg.ablate_counterfactuals || s.observed.acceptance_fraction().is_some() {
            return true;
        }
        s.distance() == 0.0
    }

    async fn ask(&self, s: &mut State, ledger: &Ledger, prompt: String) -> Result<Proposal> {
        let mut last_err = None;
        for attempt in 0..2 {
            let p = if attempt == 0 { prompt.clone() } else { format!("{prompt}\n\nYour previous answer was not valid JSON for the schema. Reply with ONLY the JSON object.") };
            let t = self.reasoner.think(reasoner::SYSTEM, &p).await?;
            s.usage.reasoner_calls += 1;
            s.usage.reasoner_tokens += t.tokens;
            s.usage.usd += t.usd;
            ledger.event("reason", json!({"iteration": s.iteration, "tokens": t.tokens, "answer": t.text}));
            match reasoner::parse(&t.text) {
                Ok(p) => return Ok(p),
                Err(e) => last_err = Some(e),
            }
        }
        Err(last_err.unwrap())
    }

    /// Integrate a proposal into the causal model under the runtime's rules.
    /// Returns the experiments to run.
    fn integrate(&self, s: &mut State, p: Proposal, ledger: &Ledger, ws: &Path) -> Vec<Experiment> {
        let gen = s.iteration;
        // Seal the terminal reality's acceptance clauses (once, audited).
        if let Some(t) = s.terminal.as_mut() {
            if !t.sealed {
                let mut acc = vec![];
                for (i, a) in p.acceptance.iter().enumerate() {
                    let Some(probe) = a.probe.clone().filter(|p| !p.code.trim().is_empty()) else { continue };
                    if !quotes(&t.objective, &a.clause) {
                        ledger.event("rejected", json!({"acceptance": a.id, "why": "clause is not a verbatim quote of the objective", "clause": a.clause}));
                        continue;
                    }
                    let id = if a.id.is_empty() || acc.iter().any(|x: &Acceptance| x.id == a.id) { format!("a{}", i + 1) } else { world::sanitize(&a.id) };
                    acc.push(Acceptance { id, clause: a.clause.clone(), probe, repaired: false });
                }
                ledger.event("seal", json!({"acceptance": acc}));
                t.seal(acc);
            } else if !self.cfg.ablate_mutation {
                for r in &p.repair_acceptance {
                    let Some(probe) = r.probe.clone().filter(|p| !p.code.trim().is_empty()) else { continue };
                    if t.repair(&r.id, probe.clone()) {
                        ledger.event("acceptance-repaired", json!({"id": r.id, "why": r.why, "probe": probe}));
                    }
                }
            }
        }
        s.observed.acceptance = self.read_acc(ws, s);
        let allow_model_change = s.iteration == 0 || !self.cfg.ablate_mutation;
        if allow_model_change && !self.cfg.ablate_counterfactuals {
            // Variables first (counterfactuals reference them).
            let mut new_vars = vec![];
            for v in p.variables.into_iter().chain(p.new_variables) {
                let Some(probe) = v.probe else { continue };
                if v.id.is_empty() || probe.code.trim().is_empty() {
                    continue;
                }
                if s.refuted.contains(&norm(&v.statement)) {
                    ledger.event("rejected", json!({"variable": v.id, "why": "re-proposes a refuted hypothesis"}));
                    continue;
                }
                let id = if s.variables.contains_key(&v.id) && s.variables[&v.id].statement != v.statement { format!("{}-g{}", v.id, gen) } else { v.id.clone() };
                s.variables.insert(id.clone(), CausalVariable { id: id.clone(), statement: v.statement.clone(), probe, status: Status::Live, refuted_by: None, born: gen });
                new_vars.push((id, v.holds_now));
            }
            // Probe-only experiments: the model's beliefs about the present,
            // checked immediately at no agent cost.
            if !new_vars.is_empty() {
                let scratch = self.cfg.state_dir.join("probes");
                let mut checks = BTreeMap::new();
                for (id, pred) in &new_vars {
                    let v = &s.variables[id];
                    let r = world::read_probe_with(&v.probe, id, ws, &scratch, &self.cfg.python, self.cfg.probe_timeout, Some(&self.origin_dir()));
                    if let Some(pred) = pred {
                        checks.insert(id.clone(), (*pred, r.holds));
                    }
                    s.observed.variables.insert(id.clone(), r);
                }
                if !checks.is_empty() {
                    let e = Evidence {
                        id: format!("ev-{}-probe", gen),
                        experiment: "observe".into(),
                        iteration: gen,
                        agent_summary: "probe-only experiment: predicted present state".into(),
                        agent_ok: true,
                        before_terminal: (s.observed.terminal.passed, s.observed.terminal.failed),
                        after_terminal: (s.observed.terminal.passed, s.observed.terminal.failed),
                        checks,
                        terminal_predicted: "same".into(),
                        terminal_observed: "same".into(),
                        distance_before: s.distance(),
                        distance_after: s.distance(),
                        adopted: false,
                    };
                    ledger.event("evidence", serde_json::to_value(&e).unwrap_or_default());
                    s.evidence.push(e);
                }
            }
            for c in p.counterfactuals.into_iter().chain(p.new_counterfactuals) {
                let vars: Vec<String> = c.variables.into_iter().filter(|v| s.variables.contains_key(v)).collect();
                if c.id.is_empty() || vars.is_empty() {
                    continue;
                }
                let id = if s.counterfactuals.contains_key(&c.id) { format!("{}-g{}", c.id, gen) } else { c.id };
                s.counterfactuals.insert(id.clone(), Counterfactual { id, story: c.story, variables: vars, credence: c.credence.unwrap_or(0.3).clamp(0.01, 1.0), status: Status::Live, generation: gen });
            }
            for d in p.dependencies {
                if (s.variables.contains_key(&d.from)) && (d.to == "terminal" || s.variables.contains_key(&d.to)) && !s.dependencies.iter().any(|x| x.from == d.from && x.to == d.to) {
                    s.dependencies.push(Dependency { from: d.from, to: d.to, why: d.why, strength: 0.5 });
                }
            }
            if s.iteration > 0 {
                for r in p.refute {
                    self.refute(s, &r.id, &format!("reasoner: {}", r.why), ledger);
                }
                for (id, c) in p.credence {
                    if let Some(cf) = s.counterfactuals.get_mut(&id) {
                        if cf.status == Status::Live {
                            cf.credence = c.clamp(0.01, 1.0);
                        }
                    }
                }
            }
            normalize(s);
        }
        if !p.assessment.is_empty() {
            ledger.event("assessment", json!({"iteration": gen, "text": p.assessment}));
        }
        let mut out = vec![];
        for (i, e) in p.experiments.into_iter().enumerate() {
            if e.instruction.trim().is_empty() {
                continue;
            }
            let predict: BTreeMap<String, bool> = e.predict.iter().filter_map(|(k, v)| reasoner::to_bool(v).filter(|_| s.variables.contains_key(k)).map(|b| (k.clone(), b))).collect();
            let id = if e.id.is_empty() { format!("e{}", i + 1) } else { e.id.clone() };
            out.push(Experiment { id: format!("it{}-{}", gen, world::sanitize(&id)), counterfactual: e.counterfactual, targets: e.targets, instruction: e.instruction, predict, predict_terminal: e.predict_terminal.unwrap_or_else(|| "improve".into()) });
            if out.len() >= self.cfg.parallel {
                break;
            }
        }
        out
    }

    fn refute(&self, s: &mut State, id: &str, why: &str, ledger: &Ledger) {
        if let Some(v) = s.variables.get_mut(id) {
            if v.status != Status::Refuted {
                v.status = Status::Refuted;
                v.refuted_by = Some(why.to_string());
                s.refuted.push(norm(&v.statement));
                ledger.event("refute", json!({"variable": id, "why": why}));
            }
        } else if let Some(c) = s.counterfactuals.get_mut(id) {
            if c.status != Status::Refuted {
                c.status = Status::Refuted;
                ledger.event("refute", json!({"counterfactual": id, "why": why}));
            }
        }
        // A counterfactual left with no live conditions is refuted with them.
        let dead: Vec<String> = s.counterfactuals.values().filter(|c| c.status == Status::Live && c.variables.iter().all(|v| s.variables.get(v).is_none_or(|x| x.status == Status::Refuted))).map(|c| c.id.clone()).collect();
        for d in dead {
            if let Some(c) = s.counterfactuals.get_mut(&d) {
                c.status = Status::Refuted;
            }
        }
    }

    /// Run experiments concurrently, each on its own fork of the world.
    async fn experiment(&self, s: &State, exps: Vec<Experiment>) -> Vec<Outcome> {
        let mut handles = vec![];
        for exp in exps {
            let fork = self.cfg.state_dir.join("forks").join(&exp.id);
            let _ = std::fs::remove_dir_all(&fork);
            if let Err(e) = world::mirror(&self.cfg.workspace, &fork) {
                self.say(&format!("fork failed for {}: {e}", exp.id));
                continue;
            }
            let delegate = self.delegate.clone();
            let instruction = format!(
                "Overall objective (context only): {}\n\nYOUR BOUNDED TASK: {}\n\nDo only this task. Do not edit or delete test files unless the task says so.",
                self.cfg.objective, exp.instruction
            );
            let vars: Vec<CausalVariable> = s.variables.values().filter(|v| v.status != Status::Refuted).cloned().collect();
            let accs: Vec<Acceptance> = s.terminal.as_ref().map(|t| t.acceptance.clone()).unwrap_or_default();
            let (protect, origin) = (self.cfg.protect.clone(), self.cfg.workspace.clone());
            let origin_dir = self.origin_dir();
            let (probe, python, pt, tt, scratch) = (self.cfg.probe.clone(), self.cfg.python.clone(), self.cfg.probe_timeout, self.cfg.terminal_timeout, self.cfg.state_dir.join("probes").join(&exp.id));
            handles.push(tokio::task::spawn_blocking(move || {
                let mut report = delegate.execute(&fork, &instruction);
                let reverted = restore_protected(&origin, &fork, &protect);
                if !reverted.is_empty() {
                    report.summary.push_str(&format!("\n[runtime discarded edits to protected paths: {}]", reverted.join(", ")));
                }
                let terminal = world::read_terminal(&probe, &fork, tt);
                let readings = vars.iter().map(|v| (v.id.clone(), world::read_probe_with(&v.probe, &v.id, &fork, &scratch, &python, pt, Some(&origin_dir)))).collect();
                let acc = accs.iter().map(|a| (a.id.clone(), world::read_probe_with(&a.probe, &format!("acc-{}", a.id), &fork, &scratch, &python, pt, Some(&origin_dir)))).collect();
                Outcome { exp, fork, report, terminal, vars: readings, acc }
            }));
        }
        let mut out = vec![];
        for h in handles {
            if let Ok(o) = h.await {
                out.push(o);
            }
        }
        out
    }

    fn evidence_of(&self, s: &State, o: &Outcome, adopted: bool) -> Evidence {
        let after = ObservedReality { iteration: s.iteration, world: String::new(), terminal: o.terminal.clone(), variables: o.vars.clone(), acceptance: o.acc.clone() };
        let checks = o.exp.predict.iter().map(|(k, p)| (k.clone(), (*p, o.vars.get(k).and_then(|r| r.holds)))).collect();
        Evidence {
            id: format!("ev-{}", o.exp.id),
            experiment: o.exp.id.clone(),
            iteration: s.iteration,
            agent_summary: o.report.summary.clone(),
            agent_ok: o.report.ok,
            before_terminal: (s.observed.terminal.passed, s.observed.terminal.failed),
            after_terminal: (o.terminal.passed, o.terminal.failed),
            checks,
            terminal_predicted: o.exp.predict_terminal.clone(),
            terminal_observed: terminal_effect(&s.observed, &after),
            distance_before: s.distance(),
            distance_after: distance(&after, s.lead().map(|c| (c, &s.variables))),
            adopted,
        }
    }

    /// Credence and dependency updates from evidence (runtime rules,
    /// independent of the model).
    fn learn(&self, s: &mut State, e: &Evidence, exp: &Experiment, ledger: &Ledger) {
        if self.cfg.ablate_mutation || self.cfg.ablate_counterfactuals {
            return;
        }
        let materialized = !exp.predict.is_empty() && e.checks.iter().filter(|(k, _)| exp.targets.contains(k) || exp.predict.contains_key(*k)).all(|(_, (p, o))| Some(*p) == *o);
        let terminal_right = e.terminal_predicted == e.terminal_observed || (e.terminal_predicted == "improve" && e.terminal_observed == "satisfy");
        let mut factor = 1.0;
        if terminal_right && e.terminal_observed != "same" {
            factor = 1.3;
            for t in &exp.targets {
                for d in s.dependencies.iter_mut().filter(|d| &d.from == t) {
                    d.strength += (1.0 - d.strength) * 0.4;
                }
            }
        } else if materialized && !terminal_right {
            // The conditions were made true and the predicted effect did not
            // follow: the causal link, not the execution, failed.
            factor = 0.5;
            for t in &exp.targets {
                for d in s.dependencies.iter_mut().filter(|d| &d.from == t && d.to == "terminal") {
                    d.strength *= 0.5;
                }
            }
            ledger.event("assumption-failed", json!({"experiment": exp.id, "targets": exp.targets, "predicted": e.terminal_predicted, "observed": e.terminal_observed}));
        }
        if let Some(cf) = s.counterfactuals.get_mut(&exp.counterfactual) {
            if cf.status == Status::Live {
                cf.credence = (cf.credence * factor).clamp(0.01, 1.0);
            }
        }
        // A target whose link to the terminal has collapsed is refuted.
        let weak: Vec<String> = exp.targets.iter().filter(|t| s.dependencies.iter().any(|d| &d.from == *t && d.to == "terminal" && d.strength < 0.15)).cloned().collect();
        for w in weak {
            self.refute(s, &w, &format!("{}: made to hold twice without the predicted terminal effect", e.id), ledger);
        }
        normalize(s);
    }

    pub async fn run(&self) -> Result<State> {
        let ledger = Ledger::open(&self.cfg.state_dir)?;
        let mut terminal = TerminalReality::new(&self.cfg.objective, &self.cfg.probe);
        let identity = terminal.identity();
        let t0 = Instant::now();
        let mut s = match ledger.load() {
            Some(old) if self.cfg.resume && old.terminal.as_ref().map(|t| t.identity()) == Some(identity.clone()) => {
                self.say(&format!("resuming run {} at iteration {}", old.run_id, old.iteration));
                old
            }
            _ => State { run_id: format!("cv{}", ledger::now().replace('.', "")), terminal: Some(terminal.clone()), ..Default::default() },
        };
        s.stop = None;
        ledger.event("start", json!({"run": s.run_id, "arch": self.cfg.arch(), "reasoner": self.reasoner.name(), "objective": self.cfg.objective, "terminal": terminal.fingerprint}));
        if !self.origin_dir().exists() || !self.cfg.resume {
            world::mirror(&self.cfg.workspace, &self.origin_dir())?;
        }
        s.observed = self.observe(&self.cfg.workspace, &s);
        world::mirror(&self.cfg.workspace, &self.snapshot_dir())?;
        let mut experiments_done: u32 = s.evidence.iter().filter(|e| e.experiment != "observe").count() as u32;
        let mut last: Vec<(Evidence, String)> = vec![];
        let mut history = String::new();
        let mut reasoner_failures = 0u32;
        loop {
            // Invariant: the terminal reality is immutable.
            if !s.terminal.as_ref().is_some_and(|t| t.intact() && t.identity() == identity) {
                bail!("terminal reality was altered: runtime invariant violated");
            }
            terminal = s.terminal.clone().unwrap();
            // Re-measure reality; detect change nobody commissioned.
            let fp = world::fingerprint(&self.cfg.workspace);
            let mut drift = None;
            if fp != s.observed.world {
                let files = world::changed(&self.snapshot_dir(), &self.cfg.workspace);
                s.drifts += 1;
                let d = format!("files changed outside any experiment: {}", files.join(", "));
                ledger.event("drift", json!({"iteration": s.iteration, "files": files}));
                self.say(&format!("drift detected: {d}"));
                drift = Some(format!("{d}\n{}", world::diff_text(&self.snapshot_dir(), &self.cfg.workspace, 3000)));
                world::mirror(&self.cfg.workspace, &self.snapshot_dir())?;
            }
            s.observed = self.observe(&self.cfg.workspace, &s);
            s.observed.iteration = s.iteration;
            if self.converged(&s) {
                s.stop = Some("converged: terminal reality empirically satisfied".into());
                break;
            }
            if let Some(why) = self.over_budget(&s, t0) {
                s.stop = Some(format!("limit reached: {why}"));
                break;
            }
            let repo = world::repo_view(&self.cfg.workspace, self.cfg.repo_chars);
            let prompt = if self.cfg.ablate_counterfactuals {
                reasoner::direct_prompt(&terminal, &s.observed, &repo, if self.cfg.ablate_feedback { "" } else { &history }, self.cfg.parallel)
            } else if s.counterfactuals.is_empty() {
                reasoner::construct_prompt(&terminal, &s.observed, &repo, self.cfg.counterfactuals, self.cfg.parallel)
            } else if self.cfg.ablate_feedback {
                // Open loop: no observations or evidence reach the reasoner.
                let mut blind = s.clone();
                blind.observed = ObservedReality::default();
                blind.evidence.clear();
                reasoner::revise_prompt(&blind, "", &[], None, self.cfg.parallel, !self.cfg.ablate_mutation)
            } else {
                reasoner::revise_prompt(&s, &repo, &last, drift.as_deref(), self.cfg.parallel, !self.cfg.ablate_mutation)
            };
            let proposal = match self.ask(&mut s, &ledger, prompt).await {
                Ok(p) => {
                    reasoner_failures = 0;
                    p
                }
                Err(e) => {
                    // A bad answer costs an iteration, not the run.
                    reasoner_failures += 1;
                    self.say(&format!("reasoner failed: {e}"));
                    ledger.event("reasoner-failed", json!({"iteration": s.iteration, "error": e.to_string()}));
                    if reasoner_failures >= 3 {
                        s.stop = Some(format!("reasoner failed 3 times in a row: {e}"));
                        break;
                    }
                    s.iteration += 1;
                    s.trajectory.push(s.distance());
                    ledger.save(&s)?;
                    continue;
                }
            };
            let ws = self.cfg.workspace.clone();
            let exps = self.integrate(&mut s, proposal, &ledger, &ws);
            if exps.is_empty() {
                s.iteration += 1;
                s.trajectory.push(s.distance());
                ledger.save(&s)?;
                self.say("no experiments proposed this iteration");
                continue;
            }
            self.say(&format!("iteration {}: distance {:.3}, {} live counterfactual(s), {} experiment(s): {}", s.iteration, s.distance(), s.counterfactuals.values().filter(|c| c.status == Status::Live).count(), exps.len(), exps.iter().map(|e| e.id.as_str()).collect::<Vec<_>>().join(", ")));
            let outcomes = self.experiment(&s, exps).await;
            for o in &outcomes {
                s.usage.agent_runs += 1;
                s.usage.agent_tokens += o.report.tokens;
                s.usage.usd += o.report.usd;
                s.usage.seconds += o.report.seconds;
            }
            experiments_done += outcomes.len() as u32;
            // Choose the world to adopt.
            let current = s.distance();
            let mut ranked: Vec<(usize, f64)> = outcomes.iter().enumerate().map(|(i, o)| (i, self.evidence_of(&s, o, false).distance_after)).collect();
            ranked.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal));
            let breaks = |o: &Outcome| -> bool {
                !o.terminal.ran
                    || o.terminal.passed < s.observed.terminal.passed
                    || o.terminal.failing.iter().any(|f| !s.observed.terminal.failing.contains(f))
                    || s.observed.acceptance.iter().any(|(k, r)| r.holds == Some(true) && o.acc.get(k).and_then(|x| x.holds) != Some(true))
            };
            let changed = |o: &Outcome| world::fingerprint(&o.fork) != s.observed.world;
            let adopt: Option<usize> = if self.cfg.ablate_feedback {
                outcomes.iter().position(changed)
            } else {
                ranked.iter().find(|(i, d)| {
                    let o = &outcomes[*i];
                    changed(o) && !breaks(o) && (*d < current - 1e-9 || (*d <= current + 1e-9 && o.terminal.fraction() > s.observed.terminal.fraction()))
                }).map(|(i, _)| *i)
            };
            let mut evs = vec![];
            for (i, o) in outcomes.iter().enumerate() {
                let diff = world::diff_text(&self.cfg.workspace, &o.fork, 2500);
                let e = self.evidence_of(&s, o, Some(i) == adopt);
                ledger.event("evidence", serde_json::to_value(&e).unwrap_or_default());
                evs.push((e, diff));
            }
            if let Some(i) = adopt {
                let best = &outcomes[i];
                world::mirror(&best.fork, &self.cfg.workspace)?;
                // Fold in a second improving world when it touched different files.
                if !self.cfg.ablate_feedback {
                    let base_files = world::changed(&self.snapshot_dir(), &best.fork);
                    for (j, d) in ranked.iter().skip(1) {
                        let o = &outcomes[*j];
                        if *j == i || !changed(o) || breaks(o) || *d >= current - 1e-9 {
                            continue;
                        }
                        let theirs = world::changed(&self.snapshot_dir(), &o.fork);
                        if theirs.iter().any(|f| base_files.contains(f)) {
                            continue;
                        }
                        for f in &theirs {
                            let src = o.fork.join(f);
                            let dst = self.cfg.workspace.join(f);
                            if src.exists() {
                                if let Some(p) = dst.parent() {
                                    let _ = std::fs::create_dir_all(p);
                                }
                                let _ = std::fs::copy(&src, &dst);
                            } else {
                                let _ = std::fs::remove_file(&dst);
                            }
                        }
                        let merged = self.observe(&self.cfg.workspace, &s);
                        let md = distance(&merged, s.lead().map(|c| (c, &s.variables)));
                        if md <= ranked[0].1 + 1e-9 && merged.terminal.passed >= best.terminal.passed {
                            ledger.event("merge", json!({"into": best.exp.id, "from": o.exp.id, "distance": md}));
                            evs[*j].0.adopted = true;
                        } else {
                            world::mirror(&best.fork, &self.cfg.workspace)?;
                        }
                        break;
                    }
                }
            }
            for (o, (e, _)) in outcomes.iter().zip(evs.iter()) {
                self.learn(&mut s, e, &o.exp, &ledger);
                history.push_str(&format!("- iteration {} task: {} -> terminal {} ({:?} -> {:?}), adopted={}\n", s.iteration, reasoner::cap(&o.exp.instruction, 200), e.terminal_observed, e.before_terminal, e.after_terminal, e.adopted));
            }
            s.evidence.extend(evs.iter().map(|(e, _)| e.clone()));
            last = evs;
            for o in &outcomes {
                let _ = std::fs::remove_dir_all(&o.fork);
            }
            // The world as adopted becomes the reference for drift detection.
            world::mirror(&self.cfg.workspace, &self.snapshot_dir())?;
            s.observed.world = world::fingerprint(&self.cfg.workspace);
            if let Some(h) = &self.cfg.world_hook {
                let mut c = world::shell(h, &self.cfg.workspace);
                c.env("CONVERGE_EXPERIMENTS", experiments_done.to_string());
                let (_ok, out) = world::run_timed(c, Duration::from_secs(60));
                if !out.trim().is_empty() {
                    ledger.event("world-hook", json!({"out": world::tail(&out, 400)}));
                }
            }
            s.iteration += 1;
            let d = distance(&self.observe(&self.cfg.workspace, &s), s.lead().map(|c| (c, &s.variables)));
            s.trajectory.push(d);
            ledger.save(&s)?;
        }
        s.usage.seconds = t0.elapsed().as_secs_f64();
        let (r, n) = s.accuracy();
        ledger.event("stop", json!({"why": s.stop, "distance": s.distance(), "terminal_satisfied": s.observed.terminal.satisfied(), "iterations": s.iteration, "tokens": s.usage.tokens(), "usd": s.usage.usd, "prediction_accuracy": [r, n], "drifts": s.drifts}));
        ledger.save(&s)?;
        Ok(s)
    }
}

/// Put protected paths in `fork` back as they are in `origin`.
fn restore_protected(origin: &Path, fork: &Path, protect: &[String]) -> Vec<String> {
    let mut out = vec![];
    for f in world::changed(origin, fork) {
        if protect.iter().any(|p| f.starts_with(p.as_str())) {
            let (src, dst) = (origin.join(&f), fork.join(&f));
            if src.exists() {
                let _ = std::fs::copy(&src, &dst);
            } else {
                let _ = std::fs::remove_file(&dst);
            }
            out.push(f);
        }
    }
    out
}

/// Live credences sum to 1; a counterfactual that has sunk below 5% after
/// evidence is refuted.
fn normalize(s: &mut State) {
    let total: f64 = s.counterfactuals.values().filter(|c| c.status == Status::Live).map(|c| c.credence).sum();
    if total <= 0.0 {
        return;
    }
    let n_live = s.counterfactuals.values().filter(|c| c.status == Status::Live).count();
    for c in s.counterfactuals.values_mut().filter(|c| c.status == Status::Live) {
        c.credence /= total;
        if n_live > 1 && c.credence < 0.05 && c.generation < s.iteration {
            c.status = Status::Refuted;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::converge::delegate::Scripted;
    use crate::converge::reasoner::Thought;

    /// A scripted reasoner: first a wrong counterfactual, then (after the
    /// evidence refutes it) the right one.
    struct Script(parking_lot::Mutex<Vec<String>>);
    #[async_trait::async_trait]
    impl Reasoner for Script {
        async fn think(&self, _: &str, _: &str) -> Result<Thought> {
            let t = self.0.lock().remove(0);
            Ok(Thought { text: t, tokens: 10, usd: 0.0 })
        }
        fn name(&self) -> String {
            "script".into()
        }
    }

    #[tokio::test]
    async fn refutes_a_wrong_cause_and_converges_on_the_right_one() {
        let d = tempfile::tempdir().unwrap();
        let ws = d.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::write(ws.join("a.txt"), "0").unwrap();
        std::fs::write(ws.join("b.txt"), "0").unwrap();
        // Terminal: b.txt must say 1. (A shell probe: exit status is the verdict.)
        #[cfg(windows)]
        let probe = "findstr 1 b.txt";
        #[cfg(not(windows))]
        let probe = "grep -qx 1 b.txt";
        let va = r#"{"id":"va","statement":"a is one","holds_now":false,"probe":{"lang":"shell","code":"PROBE_A"}}"#;
        let vb = r#"{"id":"vb","statement":"b is one","holds_now":false,"probe":{"lang":"shell","code":"PROBE_B"}}"#;
        #[cfg(windows)]
        let (pa, pb) = ("findstr 1 a.txt", "findstr 1 b.txt");
        #[cfg(not(windows))]
        let (pa, pb) = ("grep -qx 1 a.txt", "grep -qx 1 b.txt");
        let va = va.replace("PROBE_A", pa);
        let vb = vb.replace("PROBE_B", pb);
        let construct = format!(r#"{{"counterfactuals":[{{"id":"cfA","story":"a drives it","credence":0.9,"variables":["va"]}}],"variables":[{va}],"dependencies":[{{"from":"va","to":"terminal"}}],"experiments":[{{"id":"e1","counterfactual":"cfA","targets":["va"],"instruction":"set a","predict":{{"va":true}},"predict_terminal":"improve"}}]}}"#);
        let revise = format!(r#"{{"assessment":"a was not the cause","refute":[{{"id":"va","why":"a held, terminal did not move"}}],"new_variables":[{vb}],"new_counterfactuals":[{{"id":"cfB","story":"b drives it","credence":0.9,"variables":["vb"]}}],"dependencies":[{{"from":"vb","to":"terminal"}}],"experiments":[{{"id":"e2","counterfactual":"cfB","targets":["vb"],"instruction":"set b","predict":{{"vb":true}},"predict_terminal":"satisfy"}}]}}"#);
        let reasoner = Arc::new(Script(parking_lot::Mutex::new(vec![construct, revise])));
        let delegate = Arc::new(Scripted(|ws: &Path, instr: &str| {
            if instr.contains("set a") {
                std::fs::write(ws.join("a.txt"), "1").unwrap();
            }
            if instr.contains("set b") {
                std::fs::write(ws.join("b.txt"), "1").unwrap();
            }
            true
        }));
        let mut cfg = Config::new("make b one", probe, &ws, &d.path().join("state"));
        cfg.max_iterations = 4;
        let c = Converger { cfg, reasoner, delegate, log: Arc::new(|_| {}) };
        let s = c.run().await.unwrap();
        assert!(s.stop.as_deref().unwrap().starts_with("converged"), "{:?}", s.stop);
        assert_eq!(s.variables["va"].status, Status::Refuted);
        assert_eq!(std::fs::read_to_string(ws.join("b.txt")).unwrap(), "1");
        // The failed assumption was recorded as evidence with a wrong prediction.
        assert!(s.evidence.iter().any(|e| e.experiment.ends_with("e1") && e.terminal_observed == "same"));
        // Resumable: the ledger holds the final state.
        assert!(Ledger::open(&d.path().join("state")).unwrap().load().is_some());
    }

    #[tokio::test]
    async fn acceptance_clauses_gate_convergence_and_reject_paraphrase() {
        let d = tempfile::tempdir().unwrap();
        let ws = d.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::write(ws.join("b.txt"), "1").unwrap();
        std::fs::write(ws.join("c.txt"), "0").unwrap();
        #[cfg(windows)]
        let (probe, pc) = ("findstr 1 b.txt", "findstr 1 c.txt");
        #[cfg(not(windows))]
        let (probe, pc) = ("grep -qx 1 b.txt", "grep -qx 1 c.txt");
        // The terminal probe already passes; the clause about c does not hold.
        let construct = format!(r#"{{"acceptance":[{{"id":"a1","clause":"c must be set to one","probe":{{"lang":"shell","code":"{pc}"}}}},{{"id":"a2","clause":"something the objective never said","probe":{{"lang":"shell","code":"exit 1"}}}}],"experiments":[{{"id":"e1","instruction":"set c","predict_terminal":"satisfy"}}]}}"#);
        let reasoner = Arc::new(Script(parking_lot::Mutex::new(vec![construct])));
        let delegate = Arc::new(Scripted(|ws: &Path, instr: &str| {
            if instr.contains("set c") {
                std::fs::write(ws.join("c.txt"), "1").unwrap();
            }
            true
        }));
        let mut cfg = Config::new("b is one and c must be set to one", probe, &ws, &d.path().join("state"));
        cfg.ablate_counterfactuals = true;
        cfg.max_iterations = 3;
        let c = Converger { cfg, reasoner, delegate, log: Arc::new(|_| {}) };
        let s = c.run().await.unwrap();
        let t = s.terminal.as_ref().unwrap();
        assert_eq!(t.acceptance.len(), 1, "the paraphrased clause must be rejected");
        assert!(t.sealed && t.intact());
        assert!(s.stop.as_deref().unwrap().starts_with("converged"), "{:?}", s.stop);
        assert_eq!(s.iteration, 1, "it must not stop before the clause holds");
    }

    #[tokio::test]
    async fn drift_in_the_world_is_detected() {
        let d = tempfile::tempdir().unwrap();
        let ws = d.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::write(ws.join("b.txt"), "0").unwrap();
        #[cfg(windows)]
        let (probe, hook) = ("findstr 1 b.txt", "echo 2>c.txt");
        #[cfg(not(windows))]
        let (probe, hook) = ("grep -qx 1 b.txt", "echo > c.txt");
        let ans = r#"{"experiments":[{"id":"e","instruction":"noop","predict_terminal":"same"}]}"#.to_string();
        let reasoner = Arc::new(Script(parking_lot::Mutex::new(vec![ans.clone(), ans.clone(), ans])));
        let delegate = Arc::new(Scripted(|_: &Path, _: &str| true));
        let mut cfg = Config::new("make b one", probe, &ws, &d.path().join("state"));
        cfg.ablate_counterfactuals = true;
        cfg.max_iterations = 2;
        cfg.world_hook = Some(hook.into());
        let c = Converger { cfg, reasoner, delegate, log: Arc::new(|_| {}) };
        let s = c.run().await.unwrap();
        assert!(s.drifts >= 1, "drift not detected");
    }
}
