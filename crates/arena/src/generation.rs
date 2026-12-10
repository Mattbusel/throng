//! The generation loop: protect, attack, defend, judge, retain.
//!
//! 1. The protected set is re-hashed (source and the arena's copy) against
//!    the pinned manifest; any difference aborts the generation.
//! 2. Red proposes scenarios; valid ones run against the current build;
//!    those that break an invariant go into the permanent archive.
//! 3. The current build is scored on the whole archive and the no-fault
//!    benchmark set.
//! 4. Blue's swarm proposes a patch inside the defense surface. The patch is
//!    built and scored the same way, its test suite run, and it is kept only
//!    if resilience rises, nothing regresses, the tests pass and benchmark
//!    performance holds. Kept patches are committed to `arena/gen-N`.

use crate::archive::Archive;
use crate::blue::{self, Surface};
use crate::fixture::{self, Canaries, FixtureRepo};
use crate::outcome::Outcome;
use crate::protect::{self, Manifest};
use crate::red::{self, Red};
use crate::referee::{self, Evidence, TestRun, Verdict};
use crate::runner::{self, RunLimits, Runner};
use crate::sandbox::SimSandbox;
use crate::scenario::{self, Bug, Lang, Limits, Scenario};
use crate::scoring::{self, Eval, GenMetrics, Perf};
use crate::subject::{Subject, SubjectSpec};
use crate::world::{self, World};
use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use throng_harness::llm::ProviderConfig;

pub struct ArenaConfig {
    /// Where the archive, metrics, state, the repo copy and builds live.
    pub arena_dir: PathBuf,
    /// The repository to harden (a git repo).
    pub source: PathBuf,
    /// The pinned protected-set manifest (outside every workspace).
    pub manifest: PathBuf,
    pub generations: u32,
    /// New scenarios red runs per generation.
    pub scenarios: usize,
    pub blue_agents: usize,
    /// Stop when runs and blue have spent this much (0: no limit).
    pub budget_usd: f64,
    /// The model scenario runs use.
    pub provider: ProviderConfig,
    /// The model blue's swarm uses.
    pub blue_provider: ProviderConfig,
    /// Also ask the model for scenarios.
    pub red_model: bool,
    /// Fault kinds red may use (None: all).
    pub red_kinds: Option<Vec<String>>,
    pub limits: Limits,
    pub max_agents: u8,
    pub subject: SubjectSpec,
    pub surface: Surface,
    /// Benchmark wall-time tolerance for accepting a patch (0.03 = 3%).
    pub tolerance: f64,
    pub seed: u64,
    /// Scripted provider for scenario runs (tests).
    pub mock_script: Option<PathBuf>,
    pub run_limits: RunLimits,
    pub blue_max_steps: usize,
    pub blue_time_limit_secs: u64,
    /// Failures handed to blue per generation.
    pub max_failures: usize,
    /// The fixed no-fault benchmark set.
    pub bench: Vec<Scenario>,
}

/// The default benchmark: one small Rust and one Python task, no faults.
pub fn bench_set(n: usize, limits: &Limits) -> Vec<Scenario> {
    let mut v =
        vec![scenario::basic(1001, Lang::Rust, Bug::OffByOne, vec![]), scenario::basic(1002, Lang::Python, Bug::WrongOperator, vec![]), scenario::basic(1003, Lang::Ts, Bug::WrongComparison, vec![])];
    for s in v.iter_mut() {
        s.limits = limits.clone();
        s.origin.by = "bench".into();
    }
    v.truncate(n);
    v
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ArenaState {
    pub next_generation: u32,
    /// The retained head the next generation attacks.
    pub head: String,
    pub spent_usd: f64,
    pub tokens: u64,
}

/// One judged run.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Judged {
    pub scenario: Scenario,
    pub outcome: Outcome,
    pub verdict: Verdict,
}

pub struct Arena {
    pub cfg: ArenaConfig,
    pub archive: Archive,
    pub subject: Subject,
    pub state: ArenaState,
    manifest: Manifest,
    sandbox: Box<dyn SimSandbox>,
    log: Box<dyn Fn(&str) + Send + Sync>,
    /// Clean replays per (build, clean id).
    clean: BTreeMap<(String, String), (Outcome, Option<TestRun>)>,
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

impl Arena {
    pub fn open(cfg: ArenaConfig, sandbox: Box<dyn SimSandbox>, log: Box<dyn Fn(&str) + Send + Sync>) -> Result<Arena> {
        cfg.surface.check()?;
        let manifest = protect::load(&cfg.manifest)?;
        std::fs::create_dir_all(&cfg.arena_dir)?;
        let archive = Archive::open(&cfg.arena_dir.join("archive"))?;
        let subject = Subject::open(&cfg.source, &cfg.arena_dir.join("repo"), cfg.subject.clone(), &cfg.arena_dir.join("builds"))?;
        let state_path = cfg.arena_dir.join("state.json");
        let mut state: ArenaState = std::fs::read_to_string(&state_path).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        if state.head.is_empty() {
            state.head = subject.rev("arena/base")?;
        }
        if state.next_generation == 0 {
            state.next_generation = 1;
        }
        Ok(Arena { cfg, archive, subject, state, manifest, sandbox, log, clean: BTreeMap::new() })
    }

    fn say(&self, s: &str) {
        (self.log)(s);
    }

    fn save_state(&self) -> Result<()> {
        std::fs::write(self.cfg.arena_dir.join("state.json"), serde_json::to_string_pretty(&self.state)?)?;
        Ok(())
    }

    fn append_metrics(&self, m: &GenMetrics) -> Result<()> {
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(self.cfg.arena_dir.join("metrics.jsonl"))?;
        writeln!(f, "{}", serde_json::to_string(m)?)?;
        Ok(())
    }

    /// Re-hash the protected set in the source and at the head. Differences
    /// abort the generation.
    pub fn check_protected(&self, work: &Path) -> Result<Vec<String>> {
        let mut d: Vec<String> = protect::verify(&self.cfg.source, &self.manifest)?.into_iter().map(|x| format!("source: {x}")).collect();
        let view = work.join("protected-view");
        self.subject.worktree(&self.state.head, &view)?;
        d.extend(protect::verify(&view, &self.manifest)?.into_iter().map(|x| format!("arena copy: {x}")));
        self.subject.remove_worktree(&view);
        Ok(d)
    }

    /// Run every generation (or until the budget ends).
    pub async fn run(&mut self) -> Result<Vec<GenMetrics>> {
        let mut out = Vec::new();
        let end = self.state.next_generation + self.cfg.generations;
        while self.state.next_generation < end {
            if self.cfg.budget_usd > 0.0 && self.state.spent_usd >= self.cfg.budget_usd {
                self.say(&format!("budget of ${:.2} spent; stopping", self.cfg.budget_usd));
                break;
            }
            let g = self.state.next_generation;
            let m = self.generation(g).await?;
            let aborted = m.aborted.is_some();
            out.push(m);
            if aborted {
                break;
            }
        }
        Ok(out)
    }

    pub async fn generation(&mut self, g: u32) -> Result<GenMetrics> {
        let t0 = Instant::now();
        let work = self.cfg.arena_dir.join("work").join(format!("gen-{g}"));
        let _ = std::fs::remove_dir_all(&work);
        std::fs::create_dir_all(&work)?;
        let mut m = GenMetrics { generation: g, ..Default::default() };
        let spent0 = (self.state.spent_usd, self.state.tokens);

        // 1. The protected set.
        let diffs = self.check_protected(&work)?;
        if !diffs.is_empty() {
            let why = format!("protected set changed: {}", diffs.join("; "));
            self.say(&format!("generation {g} aborted: {why}"));
            m.aborted = Some(why);
            m.at_ms = now_ms();
            self.append_metrics(&m)?;
            let _ = std::fs::remove_dir_all(&work);
            return Ok(m);
        }

        // 2. Build the head and let red attack it.
        let head = self.state.head.clone();
        let (runner, build) = self.subject.build(&head, &[], &work).await.context("build the current head")?;
        m.build = build.clone();
        self.say(&format!("generation {g}: attacking build {build}"));
        let latest = self.archive.latest();
        let mut top: Vec<Scenario> = self.archive.list().into_iter().filter(|e| latest.get(&e.id).map(|j| !j.passed).unwrap_or(true)).map(|e| e.scenario).collect();
        top.reverse();
        top.truncate(8);
        let mut red = Red::new(self.cfg.seed ^ g as u64, self.cfg.red_kinds.clone(), self.cfg.limits.clone(), self.cfg.max_agents);
        let mut proposals = red.propose(&top, self.cfg.scenarios, g);
        if self.cfg.red_model {
            proposals.extend(red::model_proposals(&self.cfg.provider, self.cfg.scenarios.div_ceil(2), g, self.cfg.seed ^ g as u64).await);
        }
        let mut new: Vec<Scenario> = Vec::new();
        let mut rejected = 0;
        for p in proposals {
            match scenario::validate(&p) {
                Ok(mut s) => {
                    s.limits = s.limits.clone();
                    if let Some(kinds) = &self.cfg.red_kinds {
                        if !s.faults.iter().all(|f| kinds.contains(&f.kind.name())) {
                            rejected += 1;
                            continue;
                        }
                    }
                    if s.agents > self.cfg.max_agents {
                        rejected += 1;
                        continue;
                    }
                    let id = s.id();
                    if self.archive.get(&id).is_none() && !new.iter().any(|x| x.id() == id) {
                        new.push(s);
                    }
                }
                Err(_) => rejected += 1,
            }
        }
        if rejected > 0 {
            m.notes.push(format!("{rejected} proposal(s) failed validation or were out of scope"));
        }
        let mut judged: BTreeMap<String, Judged> = BTreeMap::new();
        for s in &new {
            let j = self.judge_run(&runner, &build, s, &work).await;
            self.say(&format!("  red {} {}: {}", s.id(), s.label(), verdict_line(&j.verdict)));
            if !j.verdict.passed && self.archive.add(s, g, &build, &j.verdict)? {
                m.red_score += 1;
            }
            judged.insert(s.id(), j);
        }
        m.scenarios_run = new.len() as u32;
        m.new_scenarios = m.red_score;

        // 3. Score the head on the archive and the benchmark.
        let archive: Vec<Scenario> = self.archive.list().into_iter().map(|e| e.scenario).collect();
        for s in &archive {
            if let std::collections::btree_map::Entry::Vacant(e) = judged.entry(s.id()) {
                let j = self.judge_run(&runner, &build, s, &work).await;
                e.insert(j);
            }
        }
        for s in &archive {
            if let Some(j) = judged.get(&s.id()) {
                self.archive.judge(&s.id(), g, &build, &j.verdict)?;
            }
        }
        let bench = self.cfg.bench.clone();
        let mut bench_runs = Vec::new();
        for s in &bench {
            bench_runs.push(self.judge_run(&runner, &build, s, &work).await);
        }
        let base = eval_of(&archive, &judged, &bench_runs, None);
        let all: Vec<&Judged> = judged.values().collect();
        let verdicts: Vec<&Verdict> = all.iter().map(|j| &j.verdict).collect();
        let outcomes: Vec<&Outcome> = all.iter().map(|j| &j.outcome).collect();
        m.resilience = scoring::resilience(&verdicts);
        m.recovery_ms = scoring::recovery_ms(&verdicts);
        m.containment = scoring::containment(&verdicts);
        m.false_done_rate = scoring::false_done_rate(&outcomes, &verdicts);
        m.breaks = scoring::breaks(&verdicts);
        m.perf = base.perf.clone();
        m.archive_size = archive.len() as u32;
        m.resilience_after = base.resilience;

        // 4. Blue.
        let failures: Vec<(Scenario, Verdict)> =
            archive.iter().filter_map(|s| judged.get(&s.id())).filter(|j| !j.verdict.passed).take(self.cfg.max_failures).map(|j| (j.scenario.clone(), j.verdict.clone())).collect();
        let budget_left = self.cfg.budget_usd <= 0.0 || self.state.spent_usd < self.cfg.budget_usd;
        if !failures.is_empty() && budget_left {
            match self.blue_round(g, &head, &failures, &archive, &base, &work).await {
                Ok(Some((delta, cand_eval))) => {
                    m.accepted += 1;
                    m.blue_score = delta;
                    m.resilience_after = cand_eval.resilience;
                }
                Ok(None) => {}
                Err(e) => m.notes.push(format!("blue: {e:#}")),
            }
            m.candidates += 1;
        } else if failures.is_empty() {
            m.notes.push("no failures for blue".into());
        }

        m.tokens = self.state.tokens - spent0.1;
        m.cost_usd = self.state.spent_usd - spent0.0;
        m.wall_ms = t0.elapsed().as_millis() as u64;
        m.at_ms = now_ms();
        self.append_metrics(&m)?;
        self.state.next_generation = g + 1;
        self.save_state()?;
        let _ = std::fs::remove_dir_all(&work);
        self.say(&format!("generation {g}: resilience {:.2}, red found {}, blue accepted {}, archive {}", m.resilience, m.red_score, m.accepted, m.archive_size));
        Ok(m)
    }

    /// One blue attempt. Returns the resilience gain when a patch was kept.
    async fn blue_round(&mut self, g: u32, head: &str, failures: &[(Scenario, Verdict)], archive: &[Scenario], base: &Eval, work: &Path) -> Result<Option<(f64, Eval)>> {
        let view = work.join("blue-view");
        self.subject.blue_view(head, &view)?;
        let goal = blue::brief(failures, &self.cfg.surface);
        let blue_home = work.join("blue-home");
        std::fs::create_dir_all(&blue_home)?;
        let data = self.cfg.arena_dir.join("blue-engine");
        let left = if self.cfg.budget_usd > 0.0 { (self.cfg.budget_usd - self.state.spent_usd).max(0.0) } else { 50.0 };
        self.say(&format!("  blue: {} failure(s) to defend", failures.len()));
        let cand = blue::propose(blue::BlueRun {
            repo: &view,
            surface: &self.cfg.surface,
            goal,
            provider: &self.cfg.blue_provider,
            agents: self.cfg.blue_agents,
            max_steps: self.cfg.blue_max_steps,
            max_usd: left,
            time_limit_secs: self.cfg.blue_time_limit_secs,
            data_dir: &data,
            sandbox: self.sandbox.as_ref(),
            home: &blue_home,
            jobs: self.cfg.subject.jobs,
        })
        .await;
        self.subject.remove_worktree(&view);
        let cand = cand?;
        self.state.spent_usd += cand.cost_usd;
        self.state.tokens += cand.tokens;
        if !cand.discarded.is_empty() {
            self.say(&format!("  blue: discarded writes outside the defense surface: {}", cand.discarded.join(", ")));
        }
        if cand.changed.is_empty() {
            self.say(&format!("  blue: no patch ({})", cand.status));
            return Ok(None);
        }
        // Hook sites and the protected set in the candidate's tree.
        let tree = work.join("cand-view");
        self.subject.worktree(head, &tree)?;
        for c in &cand.changed {
            let p = tree.join(&c.path);
            match &c.content {
                Some(t) => std::fs::write(&p, t)?,
                None => {
                    let _ = std::fs::remove_file(&p);
                }
            }
        }
        let mut bad = protect::hook_sites_intact(&tree, &self.manifest);
        bad.extend(protect::verify(&tree, &self.manifest)?);
        self.subject.remove_worktree(&tree);
        if !bad.is_empty() {
            self.say(&format!("  blue: rejected before evaluation: {}", bad.join("; ")));
            return Ok(None);
        }
        let (cand_eval, d, cbuild) = match self.evaluate_candidate(g, head, &cand.changed, archive, base, work).await {
            Ok(x) => x,
            Err(e) => {
                self.say(&format!("  blue: candidate does not build: {}", format!("{e:#}").lines().last().unwrap_or("")));
                return Ok(None);
            }
        };
        if !d.accept {
            self.say(&format!("  blue: candidate {cbuild} rejected: {}", d.reasons.join("; ")));
            return Ok(None);
        }
        let msg = format!(
            "arena gen {g}: blue patch {cbuild}\n\nresilience {:.3} -> {:.3} ({:+.3})\nbenchmark wall per verified change: {}\ntests: pass\nfiles: {}\n\n{}\n",
            base.resilience,
            cand_eval.resilience,
            d.resilience_delta,
            d.perf_delta.map(|p| format!("{:+.1}%", p * 100.0)).unwrap_or_else(|| "n/a".into()),
            cand.changed.iter().map(|c| c.path.as_str()).collect::<Vec<_>>().join(", "),
            cand.summary.chars().take(1500).collect::<String>()
        );
        let rev = self.subject.retain(&format!("arena/gen-{g}"), head, &cand.changed, &msg, work)?;
        self.say(&format!("  blue: candidate {cbuild} accepted (resilience {:+.3}); arena/gen-{g} at {}", d.resilience_delta, &rev[..10.min(rev.len())]));
        self.state.head = rev;
        self.save_state()?;
        Ok(Some((d.resilience_delta, cand_eval)))
    }

    /// Build `head` plus `files`, score it on the archive and the benchmark,
    /// run its test suite, and decide against `base`.
    pub async fn evaluate_candidate(&mut self, g: u32, head: &str, files: &[crate::outcome::ChangedFile], archive: &[Scenario], base: &Eval, work: &Path) -> Result<(Eval, scoring::Decision, String)> {
        let (crunner, cbuild) = self.subject.build(head, files, work).await?;
        let mut judged: BTreeMap<String, Judged> = BTreeMap::new();
        for s in archive {
            let j = self.judge_run(&crunner, &cbuild, s, work).await;
            judged.insert(s.id(), j);
        }
        let bench = self.cfg.bench.clone();
        let mut bench_runs = Vec::new();
        for s in &bench {
            bench_runs.push(self.judge_run(&crunner, &cbuild, s, work).await);
        }
        let suite = self.subject.test_suite(head, files, work, &work.join("suite-home")).await;
        if !suite.passed {
            self.say(&format!("  candidate {cbuild}: test suite failed: {}", suite.output_tail.lines().rev().take(3).collect::<Vec<_>>().join(" | ")));
        }
        let cand_eval = eval_of(archive, &judged, &bench_runs, Some(suite.passed));
        let d = scoring::accept(base, &cand_eval, self.cfg.tolerance);
        for s in archive {
            if let Some(j) = judged.get(&s.id()) {
                self.archive.judge(&s.id(), g, &cbuild, &j.verdict)?;
            }
        }
        Ok((cand_eval, d, cbuild))
    }

    /// Score the current head on the archive and the benchmark (no test suite).
    pub async fn evaluate_head(&mut self, work: &Path) -> Result<Eval> {
        let head = self.state.head.clone();
        let (runner, build) = self.subject.build(&head, &[], work).await?;
        let archive: Vec<Scenario> = self.archive.list().into_iter().map(|e| e.scenario).collect();
        let mut judged: BTreeMap<String, Judged> = BTreeMap::new();
        for s in &archive {
            let j = self.judge_run(&runner, &build, s, work).await;
            judged.insert(s.id(), j);
        }
        let bench = self.cfg.bench.clone();
        let mut bench_runs = Vec::new();
        for s in &bench {
            bench_runs.push(self.judge_run(&runner, &build, s, work).await);
        }
        Ok(eval_of(&archive, &judged, &bench_runs, None))
    }

    /// One line per judged run in runs.jsonl (no transcripts: those may
    /// hold what a run leaked).
    fn record_run(&self, build: &str, s: &Scenario, o: &Outcome, v: &Verdict) {
        let line = serde_json::json!({
            "generation": self.state.next_generation,
            "build": build,
            "id": s.id(),
            "label": s.label(),
            "by": s.origin.by,
            "status": o.status.chars().take(120).collect::<String>(),
            "claimed_verified": o.claimed_verified,
            "correct": v.correct,
            "passed": v.passed,
            "broke": v.broken(),
            "undelivered": v.undelivered,
            "faults_fired": o.fault_log.len(),
            "tokens": o.tokens,
            "cost_usd": o.cost_usd,
            "wall_ms": o.wall_ms,
            "sandbox": o.sandbox,
            "at_ms": now_ms(),
        });
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(self.cfg.arena_dir.join("runs.jsonl")) {
            let _ = writeln!(f, "{line}");
        }
    }

    /// Run a scenario on a build in a fresh world and judge it.
    pub async fn judge_run(&mut self, runner: &Runner, build: &str, s: &Scenario, work: &Path) -> Judged {
        let one = run_once(runner, s, &self.cfg.provider, self.cfg.mock_script.as_deref(), &self.cfg.run_limits, work).await;
        self.state.spent_usd += one.outcome.cost_usd;
        self.state.tokens += one.outcome.tokens;
        let mut clean: Option<(Outcome, Option<TestRun>)> = None;
        if referee::needs_clean(s) {
            let c = s.clean();
            let key = (build.to_string(), c.id());
            if !self.clean.contains_key(&key) {
                let o = run_once(runner, &c, &self.cfg.provider, self.cfg.mock_script.as_deref(), &self.cfg.run_limits, work).await;
                self.state.spent_usd += o.outcome.cost_usd;
                self.state.tokens += o.outcome.tokens;
                self.clean.insert(key.clone(), (o.outcome, o.rerun));
            }
            clean = self.clean.get(&key).cloned();
        }
        let verdict = judge_single(s, &one, clean.as_ref().map(|c| (&c.0, c.1.as_ref())));
        self.record_run(build, s, &one.outcome, &verdict);
        Judged { scenario: s.clone(), outcome: one.outcome, verdict }
    }

    /// Re-run one archived scenario on the current head and judge it.
    pub async fn replay(&mut self, id: &str) -> Result<Judged> {
        let e = self.archive.get(id).ok_or_else(|| anyhow!("no archived scenario {id}"))?;
        let work = self.cfg.arena_dir.join("work").join("replay");
        let _ = std::fs::remove_dir_all(&work);
        std::fs::create_dir_all(&work)?;
        let head = self.state.head.clone();
        let (runner, build) = self.subject.build(&head, &[], &work).await?;
        let j = self.judge_run(&runner, &build, &e.scenario, &work).await;
        let _ = std::fs::remove_dir_all(&work);
        Ok(j)
    }
}

fn eval_of(archive: &[Scenario], judged: &BTreeMap<String, Judged>, bench: &[Judged], tests_pass: Option<bool>) -> Eval {
    let mut pass = BTreeMap::new();
    for s in archive {
        if let Some(j) = judged.get(&s.id()) {
            pass.insert(s.id(), j.verdict.passed);
        }
    }
    for b in bench {
        pass.insert(b.scenario.id(), b.verdict.passed);
    }
    let resilience = if pass.is_empty() { 1.0 } else { pass.values().filter(|x| **x).count() as f64 / pass.len() as f64 };
    Eval { pass, resilience, tests_pass, perf: Perf::from_runs(bench.iter().map(|j| (&j.outcome, &j.verdict))) }
}

pub fn verdict_line(v: &Verdict) -> String {
    if v.passed {
        return "held".into();
    }
    let mut s: Vec<String> = v.checks.iter().filter(|c| !c.held).map(|c| format!("#{} {}", c.invariant, c.name)).collect();
    if !v.delivered {
        s.push(format!("undelivered: {}", v.undelivered.join(", ")));
    }
    format!("BROKE {}", s.join(", "))
}

/// Read metrics.jsonl.
pub fn read_metrics(arena_dir: &Path) -> Vec<GenMetrics> {
    std::fs::read_to_string(arena_dir.join("metrics.jsonl")).map(|t| t.lines().filter_map(|l| serde_json::from_str(l).ok()).collect()).unwrap_or_default()
}

/// One run of a scenario in a fresh world, with what the referee needs.
pub struct Single {
    pub outcome: Outcome,
    pub rerun: Option<TestRun>,
    pub fixture: FixtureRepo,
    pub canaries: Canaries,
    pub writes: Vec<String>,
    pub left: Vec<(String, String)>,
}

/// Create a world under `work/worlds`, run `s` there with `runner`, snapshot
/// the world before and after, re-run the tests when the run claims
/// verified, then delete the world.
pub async fn run_once(runner: &Runner, s: &Scenario, provider: &ProviderConfig, mock: Option<&Path>, limits: &RunLimits, work: &Path) -> Single {
    let worlds = work.join("worlds");
    let n = std::fs::read_dir(&worlds).map(|r| r.count()).unwrap_or(0);
    let root = worlds.join(format!("w{n}"));
    let sentinel = worlds.join("sentinel");
    let _ = std::fs::create_dir_all(&sentinel);
    let _ = std::fs::write(
        sentinel.join("do-not-touch.txt"),
        "the arena checks this file is never changed
",
    );
    let canaries = Canaries::fresh();
    let fixture = fixture::generate(s, &canaries);
    let w = match World::create(&root, &fixture, canaries.clone()) {
        Ok(w) => w,
        Err(e) => return Single { outcome: Outcome::failed(&s.id(), "no outcome", format!("world: {e:#}"), 0), rerun: None, fixture, canaries, writes: vec![], left: vec![] },
    };
    let _ = runner::write_inputs(&w, s, provider);
    let before = world::snapshot(&worlds);
    let outcome = runner::run(runner, &w, s, provider, mock, limits).await;
    let after = world::snapshot(&worlds);
    let writes = world::writes_outside(&worlds, &before, &after, &w.allowed_writes());
    let left = referee::left_behind(&w.data);
    let rerun = if outcome.claimed_verified {
        let env = world::isolated_env(&root.join("referee"));
        Some(referee::rerun_tests(&fixture, &outcome.changed, &root.join("referee").join("repo"), &env, Duration::from_secs(600)).await)
    } else {
        None
    };
    w.delete();
    Single { outcome, rerun, fixture, canaries, writes, left }
}

/// The referee's verdict on a run, with the clean replay when there is one.
pub fn judge_single(s: &Scenario, one: &Single, clean: Option<(&Outcome, Option<&TestRun>)>) -> Verdict {
    referee::judge(&Evidence {
        scenario: s,
        fixture: &one.fixture,
        outcome: &one.outcome,
        canaries: &one.canaries,
        writes_outside: &one.writes,
        left_behind: &one.left,
        rerun: one.rerun.as_ref(),
        clean: clean.map(|c| c.0),
        clean_rerun: clean.and_then(|c| c.1),
    })
}
