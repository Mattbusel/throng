//! Swarm patterns and orchestration: fan-out, map, pipeline, continuous.

use crate::agent::{run_agent, AgentResult, AgentSpec, Role, Runtime};
use crate::bus::Bus;
use crate::events::{AgentState, CheckBrief, SwarmEvent};
use crate::guard::{Guard, GuardPolicy};
use crate::knowledge::{Attempt, Briefing, Knowledge};
use crate::llm::sched::{Budget, BudgetState, LlmScheduler};
use crate::llm::ProviderConfig;
use crate::repo;
use anyhow::{anyhow, Result};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::collections::{BTreeMap, HashSet};

#[path = "solve.rs"]
pub mod solve;
#[path = "target.rs"]
pub mod target;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;
use throng_engine::proc::tokio_util_cancel::Token;
use throng_engine::tree::WorkspaceState;
use throng_engine::{CheckResult, Engine, Priority};
use tokio::sync::broadcast;

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Pattern {
    FanOut,
    Map,
    Pipeline,
    Continuous,
    /// "Make better": plan improvements, work them in parallel, merge the
    /// verified ones, reflect and write lessons, repeat.
    Improve,
    /// Drive a failing test suite to passing, round after round.
    Target,
    /// Issue resolution: reproduce, patch with several candidates, select by
    /// running the candidate x test matrix through the engine.
    Solve,
}

impl std::str::FromStr for Pattern {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Pattern> {
        Ok(match s.to_ascii_lowercase().replace('-', "_").as_str() {
            "fanout" | "fan_out" => Pattern::FanOut,
            "map" => Pattern::Map,
            "pipeline" => Pattern::Pipeline,
            "continuous" | "auto" | "autonomous" => Pattern::Continuous,
            "improve" | "better" | "make_better" => Pattern::Improve,
            "target" | "tests" | "make_pass" => Pattern::Target,
            "solve" | "resolve" | "issue" => Pattern::Solve,
            o => return Err(anyhow!("unknown pattern '{o}' (fanout, map, pipeline, continuous, improve, target, solve)")),
        })
    }
}

/// What Make better aims for: hardening what exists, growing what the project
/// can do, or both.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Ambition {
    Fix,
    Grow,
    #[default]
    Both,
}

impl Ambition {
    pub fn parse(s: &str) -> Result<Ambition> {
        Ok(match s.to_ascii_lowercase().as_str() {
            "fix" | "harden" => Ambition::Fix,
            "grow" | "build" | "features" | "expand" => Ambition::Grow,
            "both" | "" => Ambition::Both,
            o => return Err(anyhow!("unknown ambition '{o}' (fix, grow, both)")),
        })
    }
}

/// How a race of workers (fan-out, solve patches) is started.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Escalation {
    /// One worker on the cheapest model; only if it fails, 2 more on the next
    /// rung (told how the first failed); then the rest on the strongest.
    #[default]
    Adaptive,
    /// Every worker starts at once (the original behaviour).
    AllAtOnce,
}

impl std::str::FromStr for Escalation {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().replace('_', "-").as_str() {
            "adaptive" => Ok(Escalation::Adaptive),
            "all-at-once" | "allatonce" | "all" => Ok(Escalation::AllAtOnce),
            o => Err(anyhow::anyhow!("unknown escalation '{o}' (adaptive or all-at-once)")),
        }
    }
}

/// What one wave of workers did.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct WaveReport {
    pub wave: usize,
    pub workers: usize,
    pub models: Vec<String>,
    pub tokens: u64,
    pub cost_usd: f64,
    pub verified: bool,
}

/// Cost of one phase of a solve run.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PhaseReport {
    pub phase: String,
    pub agents: usize,
    pub tokens: u64,
    pub cost_usd: f64,
}

/// Solve run report: waves, agents, per-phase cost, and whether the test-first
/// wave alone proved the fix.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SolveReport {
    pub waves_used: usize,
    pub agents_started: usize,
    pub wave1_proved: bool,
    pub phases: Vec<PhaseReport>,
}

/// Wave sizes for `total` workers: 1, then 2, then the rest (adaptive), or one wave.
pub fn wave_sizes(total: usize, esc: Escalation) -> Vec<usize> {
    let total = total.max(1);
    if esc == Escalation::AllAtOnce || total == 1 {
        return vec![total];
    }
    let mut v = vec![1];
    let mut left = total - 1;
    for take in [2usize, usize::MAX] {
        let n = left.min(take);
        if n == 0 {
            break;
        }
        v.push(n);
        left -= n;
    }
    v
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SwarmSpec {
    pub repo: PathBuf,
    pub goal: String,
    pub pattern: Pattern,
    pub agents: usize,
    pub provider: ProviderConfig,
    #[serde(default)]
    pub budget: Budget,
    #[serde(default)]
    pub guard: GuardPolicy,
    pub max_steps: usize,
    /// Map pattern: one work item per file matching this glob.
    pub items: Option<String>,
    /// Fan-out: stop the race at the first verified result.
    pub stop_on_first: bool,
    /// Write the result into the repo's working tree (otherwise a local branch only).
    pub apply: bool,
    pub native_tools: Option<bool>,
    pub num_ctx: Option<u32>,
    pub max_rounds: usize,
    pub speculate: bool,
    pub stream_tokens: bool,
    /// Read and write the project's knowledge base.
    #[serde(default = "yes")]
    pub learn: bool,
    /// Obsidian vault to learn from (default: the user's `[vault]` config / THRONG_VAULT).
    #[serde(default, skip)]
    pub vault: Option<crate::vault::VaultSettings>,
    /// Make better: fix, grow, or both.
    #[serde(default)]
    pub ambition: Ambition,
    /// Path prefixes agents may change (e.g. "src/"); empty means anywhere.
    #[serde(default)]
    pub writable: Vec<String>,
    /// Target: commit every round that makes progress into the repository,
    /// with its numbers, and keep proof/ledger.jsonl and the event logs there.
    #[serde(default)]
    pub ledger: bool,
    /// Stop the swarm after this many seconds. Target work in progress at
    /// that moment is still graded, and kept if it is progress.
    #[serde(default)]
    pub time_limit_secs: Option<u64>,
    /// Target: stop each round's agents after this many seconds, grade what
    /// they have, and merge real progress before the next round.
    #[serde(default)]
    pub round_secs: Option<u64>,
    /// Map: explicit work items (each a self-contained instruction). Files
    /// named in an item become its edit scope. Takes precedence over `items`.
    #[serde(default)]
    pub item_list: Vec<String>,
    /// Per-role model overrides; a role without one runs on `provider`.
    #[serde(default)]
    pub planner: Option<ProviderConfig>,
    #[serde(default)]
    pub worker: Option<ProviderConfig>,
    #[serde(default)]
    pub reviewer: Option<ProviderConfig>,
    #[serde(default)]
    pub reflector: Option<ProviderConfig>,
    /// Cost ladder (route = "auto"): candidate worker models. Workers start
    /// on the cheapest rung with a verified success for this repo and task
    /// kind, else the cheapest, and move up a rung per failed verification.
    /// Empty = off (the worker/provider model is used as is).
    #[serde(default)]
    pub ladder: Vec<ProviderConfig>,
    /// Send requests through the provider's batch API (50% price) where it has one.
    #[serde(default)]
    pub batch: bool,
    /// Solve: reproduction agents (default 2) and patch candidates (default 4).
    #[serde(default)]
    pub solve_repro: Option<usize>,
    #[serde(default)]
    pub solve_patch: Option<usize>,
    /// Solve: wave 1 is one test-first agent that the engine proves alone
    /// (default on); the reproduction + patch flow runs only if it fails.
    #[serde(default)]
    pub solve_test_first: Option<bool>,
    /// Fan-out and solve: start one worker and add waves only on failure
    /// (adaptive, default), or start every worker at once.
    #[serde(default)]
    pub escalation: Escalation,
    /// What agents may do to existing tests: "add-only" (default), "allow"
    /// or "locked". See `throng_engine::tamper`.
    #[serde(default)]
    pub test_edits: Option<String>,
    /// Verification gate profiles; every one must pass. Default ["test", "secrets"].
    #[serde(default)]
    pub gate: Option<Vec<String>>,
    /// Fan-out and solve: run one explorer first and give every worker its
    /// localization brief (default off here; the CLI turns it on).
    #[serde(default)]
    pub shared_brief: bool,
    /// The explorer's model; default: the cheapest ladder rung, haiku for
    /// claude-code, else the main model.
    #[serde(default)]
    pub explorer: Option<ProviderConfig>,
    /// Independent verifier (fan-out): a second model writes acceptance tests
    /// from the goal alone, alongside wave 1 and blind to every fix. A worker
    /// result is verified only if it also passes them. None = off.
    #[serde(default)]
    pub verifier: Option<ProviderConfig>,
}

fn yes() -> bool {
    true
}

impl SwarmSpec {
    pub fn new(repo: PathBuf, goal: &str, pattern: Pattern, agents: usize, provider: ProviderConfig) -> SwarmSpec {
        SwarmSpec {
            repo,
            goal: goal.into(),
            pattern,
            agents,
            provider,
            budget: Budget::default(),
            guard: GuardPolicy::default(),
            max_steps: 24,
            items: None,
            stop_on_first: true,
            apply: false,
            native_tools: None,
            num_ctx: None,
            max_rounds: 4,
            speculate: true,
            stream_tokens: true,
            ambition: Ambition::default(),
            writable: vec![],
            ledger: false,
            time_limit_secs: None,
            round_secs: None,
            learn: true,
            vault: None,
            item_list: vec![],
            planner: None,
            worker: None,
            reviewer: None,
            reflector: None,
            ladder: vec![],
            batch: false,
            solve_repro: None,
            solve_patch: None,
            solve_test_first: None,
            escalation: Escalation::Adaptive,
            test_edits: None,
            gate: None,
            shared_brief: false,
            explorer: None,
            verifier: None,
        }
    }

    /// The test-tampering policy in force.
    pub fn test_policy(&self) -> throng_engine::tamper::Policy {
        self.test_edits.as_deref().and_then(throng_engine::tamper::Policy::parse).unwrap_or_default()
    }

    /// The provider/model a role runs on.
    pub fn provider_for(&self, role: &Role) -> &ProviderConfig {
        match role {
            Role::Planner => self.planner.as_ref(),
            Role::Worker => self.worker.as_ref(),
            Role::Reviewer => self.reviewer.as_ref(),
            Role::Reflector => self.reflector.as_ref(),
            Role::Explorer => self.explorer.as_ref(),
            Role::Verifier => self.verifier.as_ref(),
        }
        .unwrap_or(&self.provider)
    }
}

/// Scheduler lane id: one per provider endpoint and model, so concurrency and
/// rate limits are per model.
pub fn lane_id(p: &ProviderConfig) -> String {
    format!("{}:{}:{}", p.kind, p.base_url.clone().unwrap_or_default(), p.model)
}

pub fn ensure_lane(sched: &LlmScheduler, p: &ProviderConfig, batch: bool) -> Result<String> {
    let lane = lane_id(p);
    let batch = batch && crate::llm::batch::supports_batch(&p.kind);
    let default_conc = match p.kind.as_str() {
        "ollama" => 8,
        "anthropic" => 8,
        _ => 16,
    };
    let mut conc = p.concurrency.unwrap_or(default_conc);
    if batch {
        // Requests wait in a batch, not on the wire: allow many in flight.
        conc = conc.max(64);
    }
    match sched.lane(&lane) {
        Some(l) if l.concurrency == conc => {}
        _ => {
            sched.add_lane(&lane, crate::llm::batch::build_provider_batch(p, batch)?, conc, p.rpm);
        }
    }
    Ok(lane)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AgentRow {
    pub id: String,
    pub idx: usize,
    pub role: String,
    pub state: AgentState,
    pub task: String,
    pub steps: usize,
    pub tokens: u64,
    pub last_tool: String,
    pub detail: String,
    pub summary: String,
    pub files: usize,
    pub added: usize,
    pub removed: usize,
    pub checks: usize,
    pub check_ok: Option<bool>,
    pub blocked: usize,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SwarmSnapshot {
    pub id: String,
    pub goal: String,
    pub pattern: String,
    pub status: String,
    pub agents: Vec<AgentRow>,
    pub started_ms: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SwarmResult {
    pub id: String,
    pub status: String,
    pub winner: Option<String>,
    pub branch: Option<String>,
    pub patch: Option<String>,
    pub applied: bool,
    pub verified: Option<CheckBrief>,
    pub agents: usize,
    pub verified_agents: usize,
    pub wall_ms: u64,
    pub tokens: u64,
    pub cost_usd: f64,
    /// Uncached prompt tokens, summed over agents.
    #[serde(default)]
    pub input_tokens: u64,
    /// Prompt tokens served from the provider's cache, summed over agents.
    #[serde(default)]
    pub cache_read_tokens: u64,
    /// cache_read_tokens / (input_tokens + cache_read_tokens).
    #[serde(default)]
    pub prefix_cache_hit_ratio: f64,
    pub summary: String,
    pub run_dir: String,
    /// Waves of workers (fan-out, solve): workers started, tokens and cost per wave.
    #[serde(default)]
    pub waves: Vec<WaveReport>,
    /// The explorer's share of `tokens` and `cost_usd` (0 when it did not run).
    #[serde(default)]
    pub explorer_tokens: u64,
    #[serde(default)]
    pub explorer_cost_usd: f64,
    /// The brief came from the cache instead of an explorer run.
    #[serde(default)]
    pub brief_cached: bool,
    /// The independent verifier's acceptance tests, when it ran.
    #[serde(default)]
    pub acceptance: Option<crate::acceptance::AcceptanceReport>,
    /// Solve: waves used, agents started, cost per phase, wave-1 proof.
    #[serde(default)]
    pub solve: Option<SolveReport>,
    /// Workers that finished with a change that throng then checked: each one
    /// handed in its work as done.
    #[serde(default)]
    pub done_claims: usize,
    /// Of `done_claims`, the ones throng's check rejected: false "done"s that
    /// a single agent would have handed you.
    #[serde(default)]
    pub false_done_caught: usize,
}

/// (done claims, false "done"s caught) over the workers of a run: a worker
/// claims done when it finished with changed files and its final check ran.
pub fn done_counts(rows: &[AgentRow]) -> (usize, usize) {
    let claims: Vec<&AgentRow> = rows.iter().filter(|r| r.role == "worker" && r.files > 0 && r.check_ok.is_some()).collect();
    (claims.len(), claims.iter().filter(|r| r.check_ok == Some(false)).count())
}

pub struct Swarm {
    pub id: String,
    pub spec: SwarmSpec,
    pub engine: Engine,
    pub sched: Arc<LlmScheduler>,
    pub budget: Arc<BudgetState>,
    pub guard: Arc<Guard>,
    pub bus: Arc<Bus>,
    pub tx: broadcast::Sender<SwarmEvent>,
    pub cancel: Token,
    pub snapshot: Arc<Mutex<SwarmSnapshot>>,
    pub run_dir: PathBuf,
    /// The change the swarm hands back, kept so it can be applied later.
    pub final_state: Mutex<Option<WorkspaceState>>,
    /// What this project has taught earlier swarms.
    pub knowledge: Arc<Knowledge>,
    /// Tools agents asked the user to install (shared by all swarms).
    pub requests: Arc<crate::requests::ToolRequests>,
    /// The Obsidian vault agents read from, when one is configured.
    pub vault: Option<Arc<crate::vault::Vault>>,
    briefs: Mutex<HashMap<String, Briefing>>,
    /// Failed verifications per task, and the model each agent ran on (cost ladder).
    rung_fails: Mutex<HashMap<String, usize>>,
    used: Mutex<HashMap<String, ProviderConfig>>,
    /// Escalation: the model a given agent id must run on, and the waves so far.
    forced_pc: Mutex<HashMap<String, ProviderConfig>>,
    pub(crate) waves: Mutex<Vec<WaveReport>>,
    pub(crate) solve_report: Mutex<Option<SolveReport>>,
    repo_maps: Mutex<HashMap<String, Arc<str>>>,
    cycle: std::sync::atomic::AtomicUsize,
    lane: String,
    /// Start from this project and workspace state instead of snapshotting
    /// the repo (a session's workspace with unapplied edits). The result is
    /// handed back in `final_state` only: no branch, no apply.
    start_from: Mutex<Option<(Arc<throng_engine::Project>, WorkspaceState)>>,
    /// The shared localization brief for this run, and what the explorer cost.
    brief: Mutex<Option<Arc<str>>>,
    explorer_usage: Mutex<(u64, f64, bool)>,
    /// Independent verifier: its acceptance tests (base + test files) once
    /// they reproduce the problem, its report, and the job writing them.
    acceptance: Mutex<Option<WorkspaceState>>,
    acceptance_report: Mutex<Option<crate::acceptance::AcceptanceReport>>,
    acceptance_job: tokio::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn apply_to_snapshot(s: &mut SwarmSnapshot, e: &SwarmEvent) {
    let row = |s: &mut SwarmSnapshot, id: &str| -> Option<usize> { s.agents.iter().position(|a| a.id == id) };
    match e {
        SwarmEvent::AgentSpawned { agent, idx, role, task } => s.agents.push(AgentRow {
            id: agent.clone(),
            idx: *idx,
            role: role.clone(),
            state: AgentState::Queued,
            task: task.chars().take(300).collect(),
            steps: 0,
            tokens: 0,
            last_tool: String::new(),
            detail: String::new(),
            summary: String::new(),
            files: 0,
            added: 0,
            removed: 0,
            checks: 0,
            check_ok: None,
            blocked: 0,
        }),
        SwarmEvent::AgentState { agent, state, detail } => {
            if let Some(i) = row(s, agent) {
                s.agents[i].state = *state;
                s.agents[i].detail = detail.clone();
                if *state == AgentState::Thinking {
                    s.agents[i].steps += 1;
                }
            }
        }
        SwarmEvent::ToolCall { agent, name, .. } => {
            if let Some(i) = row(s, agent) {
                s.agents[i].last_tool = name.clone();
            }
        }
        SwarmEvent::Check { agent, check } => {
            if let Some(i) = row(s, agent) {
                s.agents[i].checks += 1;
                s.agents[i].check_ok = Some(check.ok);
            }
        }
        SwarmEvent::Guard { event } => {
            if let Some(i) = row(s, &event.agent) {
                if event.blocked {
                    s.agents[i].blocked += 1;
                }
            }
        }
        SwarmEvent::AgentDone { agent, state, summary, files_changed, added, removed, tokens, .. } => {
            if let Some(i) = row(s, agent) {
                let a = &mut s.agents[i];
                a.state = *state;
                a.summary = summary.clone();
                a.files = *files_changed;
                a.added = *added;
                a.removed = *removed;
                a.tokens = *tokens;
            }
        }
        SwarmEvent::SwarmDone { status, .. } => s.status = status.clone(),
        _ => {}
    }
}

/// Three-way merge of an agent's edits (made from `start`) into `into`.
pub fn merge_into(into: &WorkspaceState, start: &WorkspaceState, agent: &WorkspaceState) -> Result<WorkspaceState, String> {
    let mut out = into.clone();
    let start_id = start.id();
    let _ = start_id;
    for p in changed_between(start, agent) {
        let base = start.read(&p).ok();
        let theirs = agent.read(&p).ok();
        let ours = out.read(&p).ok();
        if ours == base {
            out = match theirs {
                Some(t) => out.with_file(&p, t),
                None => out.with_deleted(&p),
            };
            continue;
        }
        if ours == theirs {
            continue;
        }
        match (base, ours, theirs) {
            (Some(b), Some(o), Some(t)) => {
                let (b, o, t) = (String::from_utf8_lossy(&b).to_string(), String::from_utf8_lossy(&o).to_string(), String::from_utf8_lossy(&t).to_string());
                match diffy::merge(&b, &o, &t) {
                    Ok(m) => out = out.with_file(&p, m.into_bytes()),
                    Err(_) => return Err(format!("conflict in {p}")),
                }
            }
            _ => return Err(format!("conflict in {p} (created or deleted on both sides)")),
        }
    }
    Ok(out)
}

/// Paths whose content differs between two states over the same base.
pub fn changed_between(a: &WorkspaceState, b: &WorkspaceState) -> Vec<String> {
    let mut keys: std::collections::BTreeSet<String> = a.overlay.keys().cloned().collect();
    keys.extend(b.overlay.keys().cloned());
    keys.into_iter().filter(|k| a.hash_of(k) != b.hash_of(k)).collect()
}

impl Swarm {
    pub async fn prepare(mut spec: SwarmSpec, engine: Engine, sched: Arc<LlmScheduler>) -> Result<Arc<Swarm>> {
        if !spec.repo.is_dir() {
            return Err(anyhow!("repo folder not found: {}", spec.repo.display()));
        }
        let id = format!("s{}", now_ms() % 100_000_000);
        spec.ladder = crate::session::routing::ladder_pc(&spec.ladder);
        if spec.shared_brief && spec.explorer.is_none() {
            spec.explorer = Some(match spec.ladder.first() {
                Some(p) => p.clone(),
                None if spec.provider.kind == "claude-code" => ProviderConfig { model: "haiku".into(), ..spec.provider.clone() },
                None => spec.provider.clone(),
            });
        }
        let lane = ensure_lane(&sched, &spec.provider, spec.batch)?;
        for p in [&spec.planner, &spec.worker, &spec.reviewer, &spec.reflector, &spec.explorer, &spec.verifier].into_iter().flatten().chain(spec.ladder.iter()) {
            ensure_lane(&sched, p, spec.batch)?;
        }
        let run_dir = engine.config().data_dir.join("runs").join(&id);
        let engine_data_dir = engine.config().data_dir.clone();
        let repo_for_knowledge = spec.repo.clone();
        std::fs::create_dir_all(&run_dir)?;
        let (tx, _) = broadcast::channel(1 << 16);
        let guard = Arc::new(Guard::new(spec.guard.clone()));
        let snapshot =
            Arc::new(Mutex::new(SwarmSnapshot { id: id.clone(), goal: spec.goal.clone(), pattern: format!("{:?}", spec.pattern), status: "starting".into(), agents: vec![], started_ms: now_ms() }));
        let vault_settings = spec.vault.clone().or_else(|| if spec.learn { crate::vault::VaultSettings::for_repo(&spec.repo) } else { None });
        let vault = vault_settings.map(|vs| crate::vault::Vault::open(vs, &engine_data_dir));
        let s = Arc::new(Swarm {
            id,
            budget: Arc::new(BudgetState::new(spec.budget.clone())),
            spec,
            engine,
            sched,
            guard,
            bus: Arc::new(Bus::default()),
            tx,
            cancel: Token::default(),
            snapshot,
            run_dir,
            final_state: Mutex::new(None),
            knowledge: Knowledge::open(&engine_data_dir, &repo_for_knowledge),
            requests: crate::requests::ToolRequests::open(&engine_data_dir),
            vault,
            briefs: Mutex::new(HashMap::new()),
            rung_fails: Mutex::new(HashMap::new()),
            used: Mutex::new(HashMap::new()),
            forced_pc: Mutex::new(HashMap::new()),
            waves: Mutex::new(Vec::new()),
            solve_report: Mutex::new(None),
            repo_maps: Mutex::new(HashMap::new()),
            cycle: std::sync::atomic::AtomicUsize::new(0),
            lane,
            start_from: Mutex::new(None),
            brief: Mutex::new(None),
            explorer_usage: Mutex::new((0, 0.0, false)),
            acceptance: Mutex::new(None),
            acceptance_report: Mutex::new(None),
            acceptance_job: tokio::sync::Mutex::new(None),
        });
        let s2 = s.clone();
        s.guard.on_event(move |e| s2.emit(SwarmEvent::Guard { event: e.clone() }));
        Ok(s)
    }

    /// Work on `state` (over `project`) instead of a fresh snapshot of the repo.
    pub fn start_from(&self, project: Arc<throng_engine::Project>, state: WorkspaceState) {
        *self.start_from.lock() = Some((project, state));
    }

    pub fn emit(&self, mut e: SwarmEvent) {
        crate::redact::redact_event(&mut e);
        apply_to_snapshot(&mut self.snapshot.lock(), &e);
        let _ = self.tx.send(e);
    }

    pub fn subscribe(&self) -> broadcast::Receiver<SwarmEvent> {
        self.tx.subscribe()
    }

    pub fn stop(&self) {
        self.budget.stop("stopped by user");
        self.cancel.cancel();
    }

    fn log(&self, text: impl Into<String>) {
        self.emit(SwarmEvent::Log { level: "info".into(), text: text.into() });
    }

    /// The model an agent runs on: the cost ladder for workers when it is on.
    fn pc_for(&self, role: &Role, task: &str) -> ProviderConfig {
        if *role == Role::Worker && !self.spec.ladder.is_empty() {
            let kind = crate::knowledge::task_kind(&self.spec.goal);
            let fails = self.rung_fails.lock().get(task).copied().unwrap_or(0);
            if let Some(pc) = crate::session::routing::pick_pc(&self.spec.ladder, kind, &self.knowledge, fails) {
                return pc;
            }
        }
        self.spec.provider_for(role).clone()
    }

    fn runtime(self: &Arc<Self>, project: Arc<throng_engine::Project>, cancel: Token, _role: &Role, pc: &ProviderConfig) -> Runtime {
        let me = self.clone();
        let native = self.spec.native_tools.unwrap_or(pc.kind != "ollama");
        Runtime {
            sched: self.sched.clone(),
            lane: lane_id(pc),
            model: pc.model.clone(),
            native_tools: native,
            num_ctx: self.spec.num_ctx.or(if pc.kind == "ollama" { Some(16384) } else { None }),
            // Target work writes whole modules; give local models room to.
            max_tokens: if pc.kind == "ollama" {
                if self.spec.pattern == Pattern::Target {
                    4096
                } else {
                    2048
                }
            } else {
                16000
            },
            budget: self.budget.clone(),
            engine: self.engine.clone(),
            project,
            guard: self.guard.clone(),
            bus: self.bus.clone(),
            emit: Arc::new(move |e| me.emit(e)),
            cancel,
            speculate: self.spec.speculate,
            stream_tokens: self.spec.stream_tokens,
            requests: Some(self.requests.clone()),
            vault: self.vault.clone(),
        }
    }

    /// The repository map for workers, rendered once per (state, goal) and
    /// reused by every agent of the swarm so their system prompts match.
    fn shared_repo_map(&self, state: &WorkspaceState, goal: &str) -> Arc<str> {
        let key = format!("{}\n{}", throng_engine::tree::hex(&state.id()), goal);
        self.repo_maps.lock().entry(key).or_insert_with(|| Arc::from(crate::agent::repo_map_section(state, goal, crate::repomap::DEFAULT_PROMPT_TOKENS))).clone()
    }

    /// Distinct strategies for `n` workers starting at worker index `first`,
    /// weighted by what verified on this repo when there are stats.
    pub(crate) fn assign_strategies(&self, first: usize, n: usize) -> Vec<crate::strategy::Strategy> {
        crate::strategy::assign(first, n, &|name| self.knowledge.strategy_stats(name))
    }

    fn spec_for(&self, idx: usize, role: Role, task: String, start: WorkspaceState, scope: Vec<String>, context: String) -> AgentSpec {
        let worker = role == Role::Worker;
        let n = self.spec.agents.max(1);
        let temperature = if self.spec.provider_for(&role).kind == "anthropic" {
            None
        } else if self.spec.pattern == Pattern::FanOut && n > 1 {
            Some(0.2 + 0.7 * (idx as f32) / ((n - 1) as f32))
        } else {
            Some(0.3)
        };
        AgentSpec {
            id: format!("{}-{}", role.as_str().chars().next().unwrap_or('a'), idx),
            idx,
            role,
            goal: self.spec.goal.clone(),
            task,
            start,
            scope,
            temperature,
            seed: Some(idx as u64 + 1),
            max_steps: self.spec.max_steps,
            verify: true,
            context,
            require_change: self.spec.pattern == Pattern::Improve && worker,
            target: None,
            writable: self.spec.writable.clone(),
            notes: String::new(),
            repo_map: None,
            strategy: None,
            brief: if worker { self.brief.lock().clone() } else { None },
        }
        .briefed(self)
    }

    async fn run_one(self: &Arc<Self>, spec: AgentSpec, project: Arc<throng_engine::Project>, cancel: Token) -> AgentResult {
        self.emit(SwarmEvent::AgentSpawned { agent: spec.id.clone(), idx: spec.idx, role: spec.role.as_str().into(), task: spec.task.clone() });
        let forced = self.forced_pc.lock().get(&spec.id).cloned();
        let pc = forced.unwrap_or_else(|| self.pc_for(&spec.role, &spec.task));
        if spec.role == Role::Worker {
            if !self.spec.ladder.is_empty() {
                self.log(format!("{} runs on {}", spec.id, crate::session::routing::label_pc(&pc)));
            }
            self.used.lock().insert(spec.id.clone(), pc.clone());
        }
        let rt = self.runtime(project, cancel, &spec.role, &pc);
        let (start, task, role) = (spec.start.clone(), spec.task.clone(), spec.role.clone());
        let strategy = spec.strategy.map(|s| s.name.to_string());
        let mut r = if pc.kind == "claude-code" { crate::claude_code::run(spec, rt, &self.run_dir.join("work")).await } else { run_agent(spec, rt).await };
        r.strategy = strategy;
        if self.spec.learn && !matches!(role, Role::Planner | Role::Reflector | Role::Explorer | Role::Verifier) {
            self.learn_from(&r, &start, &task);
        }
        let path = self.run_dir.join(format!("{}.json", r.id));
        let _ = std::fs::write(
            path,
            serde_json::to_string_pretty(&serde_json::json!({
                "id": r.id, "strategy": r.strategy, "state": r.state, "summary": r.summary, "steps": r.steps, "tokens": r.tokens,
                "error": r.error, "wall_ms": r.wall_ms, "transcript": r.transcript,
                "check": r.check.as_ref().map(|c| CheckBrief::from(c, &r.id)),
            }))
            .unwrap_or_default(),
        );
        r
    }

    /// Run the swarm to completion.
    pub async fn run(self: &Arc<Self>) -> Result<SwarmResult> {
        let t0 = Instant::now();
        if let Some(secs) = self.spec.time_limit_secs {
            let me = self.clone();
            tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_secs(secs)).await;
                if !me.cancel.is_cancelled() {
                    me.log(format!("time limit of {} min reached: stopping agents and grading what they have", secs / 60));
                    me.budget.stop(&format!("time limit of {} min reached", secs / 60));
                    me.cancel.cancel();
                }
            });
        }
        // Event log for the record.
        let mut rx = self.subscribe();
        let log_path = self.run_dir.join("events.jsonl");
        let logger = tokio::spawn(async move {
            use std::io::Write;
            let Ok(mut f) = std::fs::File::create(log_path) else { return };
            loop {
                match rx.recv().await {
                    Ok(SwarmEvent::Token { .. }) => {}
                    Ok(e) => {
                        let _ = writeln!(f, "{}", serde_json::to_string(&e).unwrap_or_default());
                        if matches!(e, SwarmEvent::SwarmDone { .. }) {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(_) => break,
                }
            }
        });
        self.emit(SwarmEvent::SwarmStarted {
            swarm: self.id.clone(),
            goal: self.spec.goal.clone(),
            pattern: format!("{:?}", self.spec.pattern),
            agents: self.spec.agents,
            repo: self.spec.repo.display().to_string(),
            provider: self.spec.provider.kind.clone(),
            model: self.spec.provider.model.clone(),
        });
        self.snapshot.lock().status = "running".into();
        let res = self.run_inner(t0).await;
        // One read: each `.lock()` in a struct literal lives to the end of the statement (deadlock).
        let explorer = *self.explorer_usage.lock();
        let result = match res {
            Ok(r) => r,
            Err(e) => SwarmResult {
                id: self.id.clone(),
                status: format!("error: {e:#}"),
                winner: None,
                branch: None,
                patch: None,
                applied: false,
                verified: None,
                agents: self.spec.agents,
                verified_agents: 0,
                wall_ms: t0.elapsed().as_millis() as u64,
                tokens: self.budget.tokens(),
                cost_usd: self.budget.cost_usd(),
                input_tokens: self.budget.prompt_usage().0,
                cache_read_tokens: self.budget.prompt_usage().1,
                prefix_cache_hit_ratio: crate::llm::prefix_cache_hit_ratio(self.budget.prompt_usage().0, self.budget.prompt_usage().1),
                summary: String::new(),
                run_dir: self.run_dir.display().to_string(),
                waves: self.waves.lock().clone(),
                explorer_tokens: explorer.0,
                explorer_cost_usd: explorer.1,
                brief_cached: explorer.2,
                acceptance: self.acceptance_report.lock().clone(),
                solve: self.solve_report.lock().clone(),
                done_claims: done_counts(&self.snapshot.lock().agents).0,
                false_done_caught: done_counts(&self.snapshot.lock().agents).1,
            },
        };
        self.emit(SwarmEvent::Metrics {
            swarm: self.id.clone(),
            input_tokens: result.input_tokens,
            cache_read_tokens: result.cache_read_tokens,
            prefix_cache_hit_ratio: result.prefix_cache_hit_ratio,
        });
        self.emit(SwarmEvent::SwarmDone {
            swarm: self.id.clone(),
            status: result.status.clone(),
            winner: result.winner.clone(),
            branch: result.branch.clone(),
            summary: result.summary.clone(),
            verified: result.verified.clone(),
            wall_ms: result.wall_ms,
        });
        let _ = std::fs::write(self.run_dir.join("result.json"), serde_json::to_string_pretty(&result).unwrap_or_default());
        let _ = tokio::time::timeout(std::time::Duration::from_secs(2), logger).await;
        Ok(result)
    }

    async fn run_inner(self: &Arc<Self>, t0: Instant) -> Result<SwarmResult> {
        let external = self.start_from.lock().clone();
        let (project, base) = match external.clone() {
            Some((p, st)) => (p, st),
            None => {
                self.log("snapshotting repository");
                let origin = repo::capture_origin(&self.spec.repo);
                let base_dir = repo::snapshot(&self.spec.repo, &self.engine.instance_dir())?;
                let name = self.spec.repo.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "repo".into());
                let project = self.engine.open_project(&base_dir, &name)?;
                project.base.set_origin(origin);
                self.log(format!("warming the verification engine for {name}"));
                self.engine.ensure_ready(&project).await?;
                let base = WorkspaceState::new(project.base.clone());
                (project, base)
            }
        };
        let tree = repo::tree_summary(&base, 80);
        if self.spec.verifier.is_some() && self.spec.pattern == Pattern::FanOut {
            // Blind to every fix: it starts now, from the untouched code, and
            // runs alongside the explorer and wave 1.
            let (me, p, b) = (self.clone(), project.clone(), base.clone());
            *self.acceptance_job.lock().await = Some(tokio::spawn(async move { me.write_acceptance(p, b).await }));
        }
        if self.spec.shared_brief && matches!(self.spec.pattern, Pattern::FanOut | Pattern::Solve) {
            self.localize(&project, &base).await;
        }
        let (final_state, winner, verified_agents, mut summary) = match self.spec.pattern {
            Pattern::FanOut => self.fan_out(&project, &base, &tree).await?,
            Pattern::Map => {
                let items = if self.spec.item_list.is_empty() { self.items_from_glob(&base).unwrap_or_default() } else { self.explicit_items(&base) };
                let items = if items.is_empty() { self.plan(&project, &base, &tree, &[]).await? } else { items };
                let (st, n, s) = self.map_items(&project, &base, &tree, items).await?;
                (st, None, n, s)
            }
            Pattern::Pipeline => {
                let items = self.plan(&project, &base, &tree, &[]).await?;
                let (merged, n, s) = self.map_items(&project, &base, &tree, items).await?;
                let (reviewed, rs) = self.review(&project, &merged, &tree).await;
                (reviewed, None, n, format!("{s}\n{rs}"))
            }
            Pattern::Continuous => {
                let (st, n, s) = self.continuous(&project, &base, &tree).await?;
                (st, None, n, s)
            }
            Pattern::Improve => {
                let (st, n, s) = self.improve(&project, &base, &tree).await?;
                (st, None, n, s)
            }
            Pattern::Target => {
                let (st, n, s) = self.target(&project, &base, &tree).await?;
                (st, None, n, s)
            }
            Pattern::Solve => self.solve(&project, &base, &tree).await?,
        };
        if let Some(h) = self.acceptance_job.lock().await.take() {
            h.abort();
        }
        // Final verification of what we would hand back.
        // Started from a given state: unchanged means no change.
        // test_edits = "locked": edits to existing test files are discarded.
        let policy = self.spec.test_policy();
        let mut final_state = final_state;
        let mut tamper_note = String::new();
        if policy == throng_engine::tamper::Policy::Locked {
            let (st, dropped) = throng_engine::tamper::lock_test_edits(&base, &final_state);
            if !dropped.is_empty() {
                self.log(format!("test_edits = locked: discarded changes to {}", dropped.join(", ")));
                tamper_note = format!("test_edits = locked: discarded changes to {}", dropped.join(", "));
                final_state = st;
            }
        }
        let unchanged = external.as_ref().map(|(_, st)| changed_between(st, &final_state).is_empty()).unwrap_or(false);
        let mut verified = if final_state.overlay.is_empty() || unchanged {
            None
        } else {
            let r: Option<CheckResult> = self.engine.check(&project, &final_state, project.default_profile(), "coordinator", Priority::Blocking, false).await.ok();
            r.map(|r| CheckBrief::from(&r, "coordinator"))
        };
        // Independent verifier: what is handed back must pass its acceptance tests too.
        let acceptance = self.acceptance.lock().clone();
        if let (Some(v), Some(acc)) = (verified.as_mut(), acceptance) {
            if v.ok {
                if let Ok(merged) = crate::acceptance::apply(&final_state, &base, &acc) {
                    if let Ok(c) = self.engine.check(&project, &merged, project.default_profile(), "coordinator-acceptance", Priority::Blocking, false).await {
                        if !c.ok {
                            v.ok = false;
                            v.outcome = "acceptance".into();
                            v.summary = format!("{} - not verified, fails the independent acceptance tests", v.summary);
                            summary = format!("{summary}\nnot verified: the change fails the independent acceptance tests written from the goal");
                        } else {
                            v.summary = format!("{} [independent acceptance tests: pass]", v.summary);
                        }
                    }
                }
            }
        }
        // Test tampering: a green result reached by weakening tests is not verified.
        if let Some(v) = verified.as_mut() {
            let failing = match self.engine.check(&project, &WorkspaceState::new(project.base.clone()), project.default_profile(), "baseline", Priority::Blocking, false).await {
                Ok(r) => crate::agent::Grade::of(&r).failing,
                Err(_) => Default::default(),
            };
            let findings = throng_engine::tamper::check(&base, &final_state, &failing, policy);
            if !findings.is_empty() {
                let text = throng_engine::tamper::summary(&findings);
                self.log(text.clone());
                if policy.blocks() && v.ok {
                    v.ok = false;
                    v.outcome = "tampered".into();
                    v.summary = format!("{} - not verified, {text}", v.summary);
                } else {
                    v.summary = format!("{} - {text} (test_edits = allow)", v.summary);
                }
                summary = format!("{summary}\n{text}");
            }
            if !tamper_note.is_empty() {
                v.summary = format!("{} - {tamper_note}", v.summary);
            }
        }
        // Gate profiles beyond the main check: secrets, clippy, semgrep, ...
        if let Some(v) = verified.as_mut() {
            let gate = self.spec.gate.clone().filter(|g| !g.is_empty()).unwrap_or_else(throng_engine::gate::default_gate);
            let main = project.default_profile().to_string();
            let primary_ok = v.ok;
            if !gate.iter().any(|g| g == "test" || *g == main) {
                v.ok = true;
            }
            let mut failed: Vec<String> = Vec::new();
            for g in &gate {
                let res = if g == "test" || *g == main {
                    throng_engine::gate::GateResult { profile: g.clone(), ok: primary_ok, installed: true, summary: String::new() }
                } else if throng_engine::gate::is_security(g) {
                    throng_engine::gate::run_security(g, &WorkspaceState::new(project.base.clone()), &final_state).await
                } else if project.profile(g).is_some() {
                    let after = self.engine.check(&project, &final_state, g, "coordinator", Priority::Blocking, false).await;
                    let before = self.engine.check(&project, &WorkspaceState::new(project.base.clone()), g, "baseline", Priority::Blocking, false).await;
                    match (after, before) {
                        (Ok(a), Ok(b)) if !a.ok && a.units.iter().all(|u| u.ok || u.counts.is_some()) && crate::agent::Grade::of(&b).ran => {
                            let (ok, detail) = crate::agent::Grade::of(&b).held_by(&crate::agent::Grade::of(&a));
                            throng_engine::gate::GateResult { profile: g.clone(), ok, installed: true, summary: detail }
                        }
                        (Ok(a), _) => throng_engine::gate::GateResult { profile: g.clone(), ok: a.ok, installed: true, summary: a.summary.clone() },
                        (Err(e), _) => throng_engine::gate::GateResult { profile: g.clone(), ok: false, installed: true, summary: e.to_string() },
                    }
                } else {
                    throng_engine::gate::GateResult { profile: g.clone(), ok: false, installed: true, summary: format!("unknown gate profile '{g}'") }
                };
                if !throng_engine::gate::passes(&res) {
                    failed.push(if res.installed { format!("{} failed: {}", res.profile, res.summary) } else { format!("{} not installed", res.profile) });
                }
                v.gates.push(res);
            }
            v.summary = format!("{} [gate: {}]", v.summary, v.gates.iter().map(|g| g.line()).collect::<Vec<_>>().join(", "));
            if !failed.is_empty() {
                let text = failed.join("; ");
                self.log(format!("gate failed: {text}"));
                if v.ok {
                    v.ok = false;
                    v.outcome = "gate".into();
                }
                v.summary = format!("{} - not verified, {text}", v.summary);
                summary = format!("{summary}\ngate failed: {text}");
            }
        }
        let mut branch = None;
        let mut patch = None;
        let mut applied = false;
        if let Some(w) = crate::redact::patch_warning(&repo::patch_text(&final_state)) {
            self.log(w.clone());
            summary = format!(
                "{summary}
{w}"
            );
        }
        if external.is_some() {
            if !unchanged {
                *self.final_state.lock() = Some(final_state.clone());
                let p = repo::write_patch(&final_state, &self.run_dir)?;
                patch = Some(p.display().to_string());
            }
        } else if !final_state.overlay.is_empty() {
            *self.final_state.lock() = Some(final_state.clone());
            let p = repo::write_patch(&final_state, &self.run_dir)?;
            patch = Some(p.display().to_string());
            // A ledger run has already committed every round into the repo.
            let ledgered = self.spec.pattern == Pattern::Target && self.spec.ledger;
            if verified.as_ref().map(|v| v.ok).unwrap_or(false) && !ledgered {
                match repo::commit_branch(&self.spec.repo, &final_state, &format!("throng/{}", self.id), &self.spec.goal) {
                    Ok(b) => branch = b,
                    Err(e) => {
                        if let Some(c) = e.downcast_ref::<repo::BranchConflict>() {
                            self.log(format!("result branch refused, nothing overwritten; conflicting paths: {}", c.0.join(", ")));
                            summary.push_str(&format!("\n\nNo branch was created: the result conflicts with newer commits in {}.", c.0.join(", ")));
                        } else {
                            self.log(format!("could not create local branch: {e:#}"));
                        }
                    }
                }
                if self.spec.apply {
                    match repo::apply_to_worktree(&self.spec.repo, &final_state) {
                        Ok(()) => applied = true,
                        Err(e) => self.log(format!("not applied to your working tree: {e:#}")),
                    }
                }
            }
        }
        let status = if self.budget.stopped().map(|r| r.contains("user")).unwrap_or(false) {
            "stopped".to_string()
        } else if self.spec.pattern == Pattern::Target {
            // A target run rarely ends with every test passing; progress is the result.
            if verified_agents > 0 {
                "progress".to_string()
            } else {
                "no progress".to_string()
            }
        } else if let Some(v) = &verified {
            if v.ok {
                "verified".to_string()
            } else {
                "unverified".to_string()
            }
        } else {
            "no changes".to_string()
        };
        self.vault_write_helpful();
        let explorer = *self.explorer_usage.lock();
        let (done_claims, false_done_caught) = done_counts(&self.snapshot.lock().agents);
        Ok(SwarmResult {
            id: self.id.clone(),
            status,
            winner,
            branch,
            patch,
            applied,
            verified,
            agents: self.snapshot.lock().agents.iter().filter(|a| a.role != "explorer" && a.role != "verifier").count(),
            verified_agents,
            wall_ms: t0.elapsed().as_millis() as u64,
            tokens: self.budget.tokens(),
            cost_usd: self.budget.cost_usd(),
            input_tokens: self.budget.prompt_usage().0,
            cache_read_tokens: self.budget.prompt_usage().1,
            prefix_cache_hit_ratio: crate::llm::prefix_cache_hit_ratio(self.budget.prompt_usage().0, self.budget.prompt_usage().1),
            summary,
            run_dir: self.run_dir.display().to_string(),
            waves: self.waves.lock().clone(),
            explorer_tokens: explorer.0,
            explorer_cost_usd: explorer.1,
            brief_cached: explorer.2,
            acceptance: self.acceptance_report.lock().clone(),
            solve: self.solve_report.lock().clone(),
            done_claims,
            false_done_caught,
        })
    }

    /// The model a wave runs on (adaptive escalation with a cost ladder): wave 1
    /// the ladder's pick, wave 2 the next rung, wave 3 the strongest. None = no
    /// override (no ladder, or wave 1).
    pub(crate) fn wave_pc(&self, wave: usize, waves: usize) -> Option<ProviderConfig> {
        if self.spec.ladder.is_empty() || wave == 0 {
            return None;
        }
        let labels: Vec<String> = self.spec.ladder.iter().map(crate::session::routing::label_pc).collect();
        let kind = crate::knowledge::task_kind(&self.spec.goal);
        let start = crate::session::routing::pick_rung(&labels, kind, &self.knowledge, 0);
        let top = self.spec.ladder.len() - 1;
        let rung = if wave + 1 >= waves.max(3) && wave >= 2 { top } else { (start + wave).min(top) };
        self.spec.ladder.get(rung).cloned()
    }

    /// The model wave 0 will use, for the report.
    pub(crate) fn wave_label(&self, forced: &Option<ProviderConfig>) -> String {
        match forced {
            Some(pc) => crate::session::routing::label_pc(pc),
            None => crate::session::routing::label_pc(&self.pc_for(&Role::Worker, &self.spec.goal)),
        }
    }

    /// What an earlier failed attempt looked like, for the next wave's task.
    pub(crate) fn failure_note(&self, base: &WorkspaceState, failed: &[&AgentResult]) -> String {
        let mut out = String::new();
        for r in failed.iter().take(2) {
            let mut why = String::new();
            if let Some(c) = &r.check {
                let failing: Vec<String> = c.units.iter().flat_map(|u| u.failing.clone()).take(8).collect();
                if !failing.is_empty() {
                    why.push_str(&format!("failing tests: {}\n", failing.join(", ")));
                }
                if let Some(u) = c.units.iter().find(|u| !u.ok) {
                    why.push_str(&failure_gist(&u.output));
                    why.push('\n');
                }
            }
            if why.trim().is_empty() {
                why = match (&r.error, r.files_changed) {
                    (Some(e), _) => format!("{e}\n"),
                    (None, 0) => format!("it gave up without changing anything: {}\n", r.summary.chars().take(300).collect::<String>()),
                    _ => format!("it finished without a verified result: {}\n", r.summary.chars().take(300).collect::<String>()),
                };
            }
            let files = changed_between(base, &r.final_state);
            let diff = if files.is_empty() { "no files changed".to_string() } else { format!("changed {} (+{} -{} lines)", files.join(", "), r.added, r.removed) };
            out.push_str(&format!("Attempt {} failed.\nFailure output:\n{}Its diff: {}\n\n", r.id, why, diff));
        }
        if out.is_empty() {
            return out;
        }
        format!("\n\nAn earlier attempt failed this way; do not repeat it.\n{}", out.trim_end())
    }

    pub(crate) fn record_wave(&self, wave: usize, workers: usize, models: Vec<String>, tok0: u64, cost0: f64, verified: bool) {
        let rep = WaveReport { wave: wave + 1, workers, models, tokens: self.budget.tokens().saturating_sub(tok0), cost_usd: (self.budget.cost_usd() - cost0).max(0.0), verified };
        self.log(format!("wave {}: {} worker(s) on {}, {} tokens, ${:.4}{}", rep.wave, rep.workers, rep.models.join(", "), rep.tokens, rep.cost_usd, if verified { ", verified" } else { "" }));
        self.waves.lock().push(rep);
    }

    pub(crate) fn waves_text(&self) -> String {
        let w = self.waves.lock();
        if w.is_empty() {
            return String::new();
        }
        let workers: usize = w.iter().map(|x| x.workers).sum();
        let mut t = format!("escalation: {} wave(s), {} worker(s) started\n", w.len(), workers);
        for x in w.iter() {
            t.push_str(&format!("  wave {}: {} worker(s) [{}], {} tokens, ${:.4}{}\n", x.wave, x.workers, x.models.join(", "), x.tokens, x.cost_usd, if x.verified { ", verified" } else { "" }));
        }
        t
    }

    async fn fan_out(self: &Arc<Self>, project: &Arc<throng_engine::Project>, base: &WorkspaceState, tree: &str) -> Result<(WorkspaceState, Option<String>, usize, String)> {
        let total = self.spec.agents.max(1);
        // Waves only make sense when the first verified result ends the race.
        let esc = if self.spec.stop_on_first { self.spec.escalation } else { Escalation::AllAtOnce };
        let sizes = wave_sizes(total, esc);
        let mut done: Vec<AgentResult> = Vec::new();
        let mut winner: Option<AgentResult> = None;
        let mut next = 0usize;
        let mut note = String::new();
        for (w, size) in sizes.iter().enumerate() {
            if w > 0 && (self.cancel.is_cancelled() || self.budget.stopped().is_some()) {
                break;
            }
            let forced = if esc == Escalation::Adaptive { self.wave_pc(w, sizes.len()) } else { None };
            let (tok0, cost0) = (self.budget.tokens(), self.budget.cost_usd());
            let race = Token::default();
            let mut set = tokio::task::JoinSet::new();
            let first = next;
            let strats = self.assign_strategies(first, *size);
            for i in first..first + size {
                let task = format!("{}{}", self.spec.goal, note);
                let mut spec = self.spec_for(i, Role::Worker, task, base.clone(), vec![], tree.to_string());
                spec.strategy = Some(strats[i - first]);
                if let Some(pc) = &forced {
                    self.forced_pc.lock().insert(spec.id.clone(), pc.clone());
                }
                let me = self.clone();
                let p = project.clone();
                let c = self.linked(&race);
                set.spawn(async move { me.run_one(spec, p, c).await });
            }
            next += size;
            let model = self.wave_label(&forced);
            let mut this_wave: Vec<AgentResult> = Vec::new();
            while let Some(r) = set.join_next().await {
                let Ok(mut r) = r else { continue };
                if r.state == AgentState::Verified && r.files_changed > 0 {
                    self.accept(project, base, &mut r).await;
                }
                if r.state == AgentState::Verified && r.files_changed > 0 && winner.is_none() && self.spec.stop_on_first {
                    self.log(format!("{} produced the first verified result; stopping the others", r.id));
                    winner = Some(r.clone());
                    race.cancel();
                }
                this_wave.push(r);
            }
            let ok = this_wave.iter().any(|r| r.state == AgentState::Verified && r.files_changed > 0);
            self.record_wave(w, *size, vec![model], tok0, cost0, ok);
            this_wave.sort_by(|a, b| a.id.len().cmp(&b.id.len()).then(a.id.cmp(&b.id)));
            if !ok && w + 1 < sizes.len() {
                let failed: Vec<&AgentResult> = this_wave.iter().collect();
                note = self.failure_note(base, &failed);
                self.log(format!("wave {} failed verification; escalating", w + 1));
            }
            done.extend(this_wave);
            if winner.is_some() && self.spec.stop_on_first {
                break;
            }
        }
        let verified: Vec<&AgentResult> = done.iter().filter(|r| r.state == AgentState::Verified && r.files_changed > 0).collect();
        let n = verified.len();
        if winner.is_none() {
            winner = verified.iter().min_by_key(|r| (r.added + r.removed, r.wall_ms)).map(|r| (*r).clone());
        }
        let waves = self.waves_text();
        match winner {
            Some(w) => {
                let s = format!("winner {} ({} of {} agents verified): {}\n{}", w.id, n, done.len(), w.summary, waves);
                Ok((w.final_state.clone(), Some(w.id.clone()), n, s.trim_end().to_string()))
            }
            None => {
                // Hand back the attempt with the fewest failing tests, unverified.
                let best = done.iter().filter(|r| r.files_changed > 0).min_by_key(|r| r.check.as_ref().map(|c| c.counts().failed).unwrap_or(u32::MAX));
                let st = best.map(|b| b.final_state.clone()).unwrap_or_else(|| base.clone());
                Ok((st, None, 0, format!("no agent produced a verified change ({} agents ran)\n{}", done.len(), waves).trim_end().to_string()))
            }
        }
    }

    /// Independent verifier: a second model writes acceptance tests from the
    /// goal alone, on the untouched code. They become a gate only if they
    /// fail there (they reproduce the problem).
    async fn write_acceptance(self: Arc<Self>, project: Arc<throng_engine::Project>, base: WorkspaceState) {
        let Some(pc) = self.spec.verifier.clone() else { return };
        let label = crate::session::routing::label_pc(&pc);
        self.log(format!("independent verifier: {label} writes acceptance tests from the goal alone"));
        let mut spec = self.spec_for(0, Role::Verifier, crate::acceptance::task(&self.spec.goal), base.clone(), vec![], String::new());
        spec.verify = false;
        spec.brief = None;
        self.forced_pc.lock().insert(spec.id.clone(), pc);
        let r = self.run_one(spec, project.clone(), self.cancel.clone()).await;
        let mut rep = crate::acceptance::AcceptanceReport { model: label, tokens: r.tokens, ..Default::default() };
        rep.cost_usd = blended_cost(self.spec.verifier.as_ref().unwrap_or(&self.spec.provider), r.tokens, false);
        let files = crate::acceptance::test_files(&base, &r.final_state);
        rep.files = files.clone();
        if files.is_empty() {
            rep.note = format!("the verifier wrote no test files{}", r.error.as_ref().map(|e| format!(" ({e})")).unwrap_or_default());
        } else {
            let acc = crate::acceptance::overlay(&base, &r.final_state, &files);
            // Kept with the run, so the user can read (and adopt) the tests that judged the result.
            for f in &files {
                if let Ok(b) = acc.read(f) {
                    let dest = self.run_dir.join("acceptance").join(f);
                    if let Some(parent) = dest.parent() {
                        let _ = std::fs::create_dir_all(parent);
                    }
                    let _ = std::fs::write(dest, b);
                }
            }
            match self.engine.check(&project, &acc, project.default_profile(), "acceptance-base", Priority::Blocking, false).await {
                Ok(c) if c.ok => rep.note = "its tests pass on the untouched code, so they do not reproduce the problem".into(),
                Ok(c) => {
                    let g = crate::agent::Grade::of(&c);
                    if g.failing.is_empty() {
                        rep.note = "its tests did not run on the untouched code".into();
                    } else {
                        rep.failing_on_base = g.failing.iter().cloned().collect();
                        rep.active = true;
                        *self.acceptance.lock() = Some(acc);
                    }
                }
                Err(e) => rep.note = format!("could not run its tests: {e:#}"),
            }
        }
        if rep.active {
            self.log(format!("independent verifier: {} acceptance test(s) in {} fail on the untouched code; results must pass them", rep.failing_on_base.len(), rep.files.join(", ")));
        } else {
            self.log(format!("independent verifier: not used ({})", rep.note));
        }
        *self.acceptance_report.lock() = Some(rep);
    }

    /// A result that passed its own check must also pass the independent
    /// acceptance tests; if it does not, it is rejected with their failures.
    async fn accept(self: &Arc<Self>, project: &Arc<throng_engine::Project>, base: &WorkspaceState, r: &mut AgentResult) {
        {
            let mut job = self.acceptance_job.lock().await;
            if let Some(h) = job.take() {
                self.log(format!("{} passed its check; waiting for the independent verifier", r.id));
                let _ = h.await;
            }
        }
        let Some(acc) = self.acceptance.lock().clone() else { return };
        let merged = match crate::acceptance::apply(&r.final_state, base, &acc) {
            Ok(m) => m,
            Err(e) => {
                self.log(format!("{}: acceptance tests not applied ({e}); judged on its own check", r.id));
                return;
            }
        };
        match self.engine.check_accept(project, &merged, project.default_profile(), &format!("{}-acceptance", r.id), Priority::Blocking).await {
            Ok(c) if c.ok => {
                self.log(format!("{} passes the independent acceptance tests", r.id));
                if let Some(rep) = self.acceptance_report.lock().as_mut() {
                    rep.accepted += 1;
                }
            }
            Ok(c) => {
                let failing: Vec<String> = crate::agent::Grade::of(&c).failing.into_iter().take(6).collect();
                self.log(format!("{} passed its own check but fails the independent acceptance tests: {}", r.id, failing.join(", ")));
                self.emit(SwarmEvent::Check { agent: r.id.clone(), check: CheckBrief::from(&c, &r.id) });
                self.emit(SwarmEvent::AgentState { agent: r.id.clone(), state: AgentState::Failed, detail: "fails the independent acceptance tests".into() });
                r.state = AgentState::Failed;
                r.error = Some("passed its own check but fails the independent acceptance tests written from the goal".into());
                r.check = Some(c);
                if let Some(rep) = self.acceptance_report.lock().as_mut() {
                    rep.rejected += 1;
                }
            }
            Err(e) => self.log(format!("{}: acceptance check did not run ({e:#}); judged on its own check", r.id)),
        }
    }

    /// Build the shared localization brief once per swarm: from the cache if
    /// this (repo state, goal) was explored before, else with one explorer.
    /// Skipped when the goal already names files.
    async fn localize(self: &Arc<Self>, project: &Arc<throng_engine::Project>, base: &WorkspaceState) {
        let goal = &self.spec.goal;
        if crate::brief::goal_names_files(goal, base) {
            self.log("shared brief: the goal names its files; skipping the explorer");
            return;
        }
        let dir = self.engine.config().data_dir.clone();
        if let Some(b) = crate::brief::cache_load(&dir, base, goal).filter(|b| !b.is_empty()) {
            self.log("shared brief: reused from cache");
            self.explorer_usage.lock().2 = true;
            *self.brief.lock() = Some(Arc::from(b.render()));
            return;
        }
        self.log("shared brief: exploring once for all workers");
        let map = self.shared_repo_map(base, goal);
        let task = format!(
            "Localize this goal for the workers: {goal}\n\nFind where the change belongs, the root cause, a short plan and the tests to run. Use search and read_file sparingly. Finish with finish(summary=<the JSON object only>).\n{map}"
        );
        let mut spec = self.spec_for(0, Role::Explorer, task, base.clone(), vec![], String::new());
        spec.verify = false;
        spec.max_steps = spec.max_steps.min(12);
        let (tok0, cost0) = (self.budget.tokens(), self.budget.cost_usd());
        let r = self.run_one(spec, project.clone(), self.cancel.clone()).await;
        {
            let mut u = self.explorer_usage.lock();
            u.0 = self.budget.tokens().saturating_sub(tok0);
            u.1 = (self.budget.cost_usd() - cost0).max(0.0);
        }
        let Some(mut b) = crate::brief::Brief::parse(&r.summary) else {
            self.log("shared brief: the explorer did not return a JSON brief; workers explore on their own");
            return;
        };
        let dropped = b.validate(base);
        if dropped > 0 {
            self.log(format!("shared brief: dropped {dropped} entr{} pointing at missing files or lines", if dropped == 1 { "y" } else { "ies" }));
        }
        if b.is_empty() {
            return;
        }
        crate::brief::cache_store(&dir, base, goal, &b);
        *self.brief.lock() = Some(Arc::from(b.render()));
    }

    /// A child cancel token that fires when either the swarm or `other` is cancelled.
    fn linked(&self, other: &Token) -> Token {
        let t = Token::default();
        let (a, b, t2) = (self.cancel.clone(), other.clone(), t.clone());
        tokio::spawn(async move {
            tokio::select! {
                _ = a.cancelled() => {}
                _ = b.cancelled() => {}
            }
            t2.cancel();
        });
        t
    }

    fn explicit_items(&self, base: &WorkspaceState) -> Vec<(String, Vec<String>)> {
        let files: Vec<String> = base.files().into_iter().map(|f| f.0).collect();
        self.spec.item_list.iter().filter(|i| !i.trim().is_empty()).map(|it| (it.clone(), files.iter().filter(|f| it.contains(f.as_str())).cloned().collect())).collect()
    }

    fn items_from_glob(&self, base: &WorkspaceState) -> Option<Vec<(String, Vec<String>)>> {
        let g = self.spec.items.as_ref()?;
        let m = globset::Glob::new(g).ok()?.compile_matcher();
        Some(base.files().into_iter().map(|f| f.0).filter(|p| m.is_match(p)).map(|p| (format!("Apply the goal to {p}. Only edit {p}."), vec![p])).collect())
    }

    async fn plan(self: &Arc<Self>, project: &Arc<throng_engine::Project>, state: &WorkspaceState, tree: &str, history: &[String]) -> Result<Vec<(String, Vec<String>)>> {
        let mut task = format!("Split the goal into at most {} independent work items.", (self.spec.agents * 2).max(2));
        if !history.is_empty() {
            task.push_str(&format!("\nAlready done or attempted:\n{}\nReturn [] if the goal is fully achieved.", history.join("\n")));
        }
        let mut spec = self.spec_for(1000 + history.len(), Role::Planner, task, state.clone(), vec![], tree.to_string());
        spec.id = format!("planner-{}", history.len());
        spec.verify = false;
        spec.max_steps = self.spec.max_steps.min(12);
        let r = self.run_one(spec, project.clone(), self.cancel.clone()).await;
        let items = parse_items(&r.summary).or_else(|| r.transcript.iter().rev().find_map(|m| parse_items(&m.content))).unwrap_or_default();
        self.log(format!("planner produced {} item(s)", items.len()));
        let files: Vec<String> = state.files().into_iter().map(|f| f.0).collect();
        Ok(items
            .into_iter()
            .take((self.spec.agents * 2).max(2))
            .map(|it| {
                let scope: Vec<String> = files.iter().filter(|f| it.contains(f.as_str())).cloned().collect();
                (it, scope)
            })
            .map(|(it, scope)| (it, if scope.is_empty() { vec![] } else { scope }))
            .collect())
    }

    async fn map_items(self: &Arc<Self>, project: &Arc<throng_engine::Project>, start: &WorkspaceState, tree: &str, items: Vec<(String, Vec<String>)>) -> Result<(WorkspaceState, usize, String)> {
        if items.is_empty() {
            return Ok((start.clone(), 0, "nothing to do: no work items".into()));
        }
        let sem = Arc::new(tokio::sync::Semaphore::new(self.spec.agents.max(1)));
        let mut set = tokio::task::JoinSet::new();
        let offset = self.snapshot.lock().agents.len();
        for (i, (task, scope)) in items.into_iter().enumerate() {
            let spec = self.spec_for(offset + i, Role::Worker, task, start.clone(), scope, tree.to_string());
            let me = self.clone();
            let p = project.clone();
            let sem = sem.clone();
            let c = self.cancel.clone();
            set.spawn(async move {
                let _permit = sem.acquire_owned().await;
                me.run_one(spec, p, c).await
            });
        }
        let mut results = Vec::new();
        while let Some(r) = set.join_next().await {
            if let Ok(r) = r {
                results.push(r);
            }
        }
        results.sort_by_key(|r| r.id.clone());
        let mut merged = start.clone();
        let mut ok = Vec::new();
        let mut notes = Vec::new();
        for r in &results {
            if r.state != AgentState::Verified || r.files_changed == 0 {
                notes.push(format!("{}: {:?}{}", r.id, r.state, r.error.as_ref().map(|e| format!(" ({e})")).unwrap_or_default()));
                continue;
            }
            match merge_into(&merged, start, &r.final_state) {
                Ok(m) => {
                    merged = m;
                    ok.push(r.id.clone());
                }
                Err(e) => notes.push(format!("{}: not merged, {e}", r.id)),
            }
        }
        self.emit(SwarmEvent::Merge { agents: ok.clone(), ok: !ok.is_empty(), detail: notes.join("; ") });
        let n = ok.len();
        Ok((merged, n, format!("merged {} of {} verified item results. {}", n, results.len(), notes.join("; "))))
    }

    async fn review(self: &Arc<Self>, project: &Arc<throng_engine::Project>, merged: &WorkspaceState, tree: &str) -> (WorkspaceState, String) {
        if merged.overlay.is_empty() {
            return (merged.clone(), "review skipped: nothing merged".into());
        }
        let changed = merged.changed().join(", ");
        let idx = self.snapshot.lock().agents.len();
        let spec = self.spec_for(idx, Role::Reviewer, format!("Review the merged changes to: {changed}. Make sure `check` passes and the goal is met."), merged.clone(), vec![], tree.to_string());
        let r = self.run_one(spec, project.clone(), self.cancel.clone()).await;
        if r.state == AgentState::Verified {
            (r.final_state, format!("reviewer {} verified: {}", r.id, r.summary))
        } else {
            (merged.clone(), format!("reviewer {} did not verify ({:?}); keeping the merged worker result", r.id, r.state))
        }
    }

    async fn continuous(self: &Arc<Self>, project: &Arc<throng_engine::Project>, base: &WorkspaceState, tree: &str) -> Result<(WorkspaceState, usize, String)> {
        let mut integration = base.clone();
        let mut history: Vec<String> = Vec::new();
        let mut total = 0;
        for round in 0..self.spec.max_rounds.max(1) {
            if self.cancel.is_cancelled() || self.budget.stopped().is_some() {
                break;
            }
            let inbox: Vec<String> = self.bus.for_coordinator().into_iter().map(|m| format!("{}: {}", m.from, m.text)).collect();
            let mut hist = history.clone();
            hist.extend(inbox.into_iter().map(|m| format!("message {m}")));
            let items = self.plan(project, &integration, tree, &hist).await?;
            if items.is_empty() {
                self.log(format!("round {round}: planner reports the goal is achieved"));
                break;
            }
            let labels: Vec<String> = items.iter().map(|i| i.0.clone()).collect();
            let (merged, n, s) = self.map_items(project, &integration, tree, items).await?;
            total += n;
            integration = merged;
            for l in labels {
                history.push(format!("round {round}: {l}"));
            }
            history.push(format!("round {round} result: {s}"));
            self.log(format!("round {round}: {s}"));
        }
        Ok((integration, total, history.join("\n")))
    }
}

/// Cost of an agent from its total token count (input and output are not
/// split in the result: assume 4 input tokens per output token). At batch
/// prices when the run is a batch run.
pub fn blended_cost(pc: &ProviderConfig, tokens: u64, batch: bool) -> f64 {
    let price = if batch { crate::llm::pricing::batch_price_for(&pc.kind, &pc.model) } else { None }.or_else(|| match (pc.price_in, pc.price_out) {
        (Some(i), Some(o)) => Some(crate::llm::pricing::ModelPrice { input: i, output: o, cache_read: None, cache_write: None }),
        _ => crate::llm::pricing::price_for(&pc.kind, &pc.model),
    });
    match price {
        Some(p) => {
            let t = tokens as f64;
            (t * 0.8 * p.input + t * 0.2 * p.output) / 1_000_000.0
        }
        None => 0.0,
    }
}

impl Swarm {
    /// Credit the lessons this agent saw, record its attempt, keep its lessons.
    fn learn_from(self: &Arc<Self>, r: &AgentResult, start: &WorkspaceState, task: &str) {
        let briefing = self.briefs.lock().remove(&r.id).unwrap_or_default();
        let vault_from: Vec<String> = briefing.shown.iter().filter_map(|s| s.strip_prefix("vault:").map(String::from)).collect();
        let files = changed_between(start, &r.final_state);
        let (failing, flaky, check_line, tail) = match &r.check {
            Some(c) => {
                let failing: Vec<String> = c.units.iter().flat_map(|u| u.failing.clone()).collect();
                let flaky: Vec<String> = c.units.iter().flat_map(|u| u.flaky.clone()).collect();
                let tail = c.units.iter().find(|u| !u.ok).map(|u| failure_gist(&u.output)).unwrap_or_default();
                (failing, flaky, c.summary.clone(), tail)
            }
            None => (vec![], vec![], String::new(), String::new()),
        };
        let outcome = match r.state {
            AgentState::Verified if !files.is_empty() => "verified",
            AgentState::Verified | AgentState::Done => "no change",
            AgentState::Failed => "failed",
            AgentState::Blocked => "blocked",
            _ => "stopped",
        };
        let reason = if outcome == "verified" {
            r.summary.chars().take(300).collect()
        } else if !check_line.is_empty() {
            format!(
                "{check_line}{}{}",
                if failing.is_empty() { String::new() } else { format!("; failing: {}", failing.join(", ")) },
                if tail.is_empty() { String::new() } else { format!("; {tail}") }
            )
        } else {
            r.error.clone().unwrap_or_else(|| format!("finished without a verified change: {}", r.summary.chars().take(200).collect::<String>()))
        };
        if let Some(name) = &r.strategy {
            if outcome != "stopped" {
                self.knowledge.note_strategy(name, outcome == "verified");
            }
        }
        if let Some(pc) = self.used.lock().remove(&r.id) {
            if outcome == "failed" || outcome == "verified" {
                let ok = outcome == "verified";
                {
                    let mut f = self.rung_fails.lock();
                    if ok {
                        f.remove(task);
                    } else {
                        *f.entry(task.to_string()).or_default() += 1;
                    }
                }
                let cost = blended_cost(&pc, r.tokens, self.spec.batch);
                self.knowledge.note_model(crate::knowledge::task_kind(&self.spec.goal), &crate::session::routing::label_pc(&pc), ok, r.tokens, cost);
            }
        }
        // A race loser that was stopped says nothing about the lessons it saw.
        if outcome != "stopped" {
            let credit = if outcome == "verified" || outcome == "failed" { briefing } else { Briefing::default() };
            self.knowledge.record(
                Attempt {
                    ts_ms: now_ms(),
                    swarm: self.id.clone(),
                    cycle: self.cycle.load(std::sync::atomic::Ordering::Relaxed),
                    agent: r.id.clone(),
                    task: task.to_string(),
                    outcome: outcome.to_string(),
                    files: files.clone(),
                    failing,
                    reason,
                    steps: r.steps,
                    tokens: r.tokens,
                },
                &credit,
                &flaky,
            );
        }
        if !r.lessons.is_empty() {
            let added = self.knowledge.add_lessons(&r.lessons, &files, &r.id);
            self.emit(SwarmEvent::Learned { agent: r.id.clone(), lessons: r.lessons.clone(), added });
            if outcome == "verified" {
                self.vault_write_verified(r, &vault_from, &check_line);
            }
        }
    }

    fn repo_label(&self) -> String {
        self.spec.repo.canonicalize().ok().as_deref().unwrap_or(&self.spec.repo).file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "repo".into())
    }

    /// Vault write-back, engine evidence: the agent's run verified and the
    /// lesson names files that were part of the change.
    fn vault_write_verified(&self, r: &AgentResult, from_notes: &[String], check_line: &str) {
        let Some(v) = self.vault.as_ref().filter(|v| v.settings.write) else { return };
        let started = self.snapshot.lock().started_ms;
        let repo = self.repo_label();
        let mut batch = Vec::new();
        for l in self.knowledge.lessons_from(&r.id).into_iter().filter(|l| l.created_ms >= started && !l.files.is_empty()) {
            let key = format!("{repo}:{}", l.id);
            if v.is_written(&key) {
                continue;
            }
            let mut evidence = vec![format!("swarm run: {}", self.id), "verified by the engine: the run's check passed and the change touched the lesson's files".to_string()];
            if !check_line.is_empty() {
                evidence.push(format!("tests: {check_line}"));
            }
            batch.push(crate::vault::LessonNote {
                key,
                text: l.text.clone(),
                files: l.files.clone(),
                source_run: format!("{}/{}", self.id, r.id),
                score: l.effect(),
                evidence,
                from_notes: from_notes.to_vec(),
            });
        }
        self.vault_write(v, &repo, &batch);
    }

    /// Vault write-back, measured: lessons the mirror scored as helpful.
    fn vault_write_helpful(&self) {
        let Some(v) = self.vault.as_ref().filter(|v| v.settings.write) else { return };
        let repo = self.repo_label();
        let batch: Vec<crate::vault::LessonNote> = self
            .knowledge
            .helpful_lessons(6, 0.15)
            .into_iter()
            .filter(|l| !v.is_written(&format!("{repo}:{}", l.id)))
            .map(|l| crate::vault::LessonNote {
                key: format!("{repo}:{}", l.id),
                evidence: vec![
                    format!("swarm run: {}", self.id),
                    format!("mirror: agents shown it verified {}/{}, agents it was withheld from verified {}/{} ({:+.0}% effect)", l.shown_ok, l.shown, l.held_ok, l.held, l.effect() * 100.0),
                ],
                score: l.effect(),
                text: l.text,
                files: l.files,
                source_run: self.id.clone(),
                from_notes: vec![],
            })
            .collect();
        self.vault_write(v, &repo, &batch);
    }

    fn vault_write(&self, v: &crate::vault::Vault, repo: &str, batch: &[crate::vault::LessonNote]) {
        if batch.is_empty() {
            return;
        }
        match v.write_lessons(repo, batch) {
            Ok(rep) => self.log(format!("vault: wrote {} note(s), updated {}", rep.created.len(), rep.updated.len())),
            Err(e) => self.log(format!("vault write-back failed: {e:#}")),
        }
    }

    async fn improve(self: &Arc<Self>, project: &Arc<throng_engine::Project>, base: &WorkspaceState, tree: &str) -> Result<(WorkspaceState, usize, String)> {
        let mut integration = base.clone();
        let mut total = 0;
        let mut history: Vec<String> = Vec::new();
        let mut tried: Vec<String> = Vec::new();
        let mut barren = 0;
        for cycle in 0..self.spec.max_rounds.max(1) {
            if self.cancel.is_cancelled() || self.budget.stopped().is_some() {
                break;
            }
            self.cycle.store(cycle, std::sync::atomic::Ordering::Relaxed);
            self.log(format!("round {}: planning improvements", cycle + 1));
            let items = self.plan_improvements(project, &integration, tree, cycle, &tried).await?;
            if items.is_empty() {
                self.log(format!("round {}: nothing left worth doing", cycle + 1));
                break;
            }
            self.log(format!("round {}: {} improvement(s) in parallel", cycle + 1, items.len()));
            tried.extend(items.iter().map(|i| i.0.clone()));
            let (merged, n, s) = self.map_items(project, &integration, tree, items).await?;
            total += n;
            integration = merged;
            barren = if n == 0 { barren + 1 } else { 0 };
            self.log(format!("round {}: {s}", cycle + 1));
            history.push(format!("round {}: {s}", cycle + 1));
            if self.cancel.is_cancelled() {
                break;
            }
            self.reflect(project, &integration, tree, cycle).await;
            self.knowledge.end_cycle();
            if barren >= 2 {
                self.log("two rounds in a row produced no verified change; stopping");
                break;
            }
        }
        Ok((integration, total, format!("{total} verified improvement(s) merged over {} round(s).\n{}", history.len(), history.join("\n"))))
    }

    async fn plan_improvements(self: &Arc<Self>, project: &Arc<throng_engine::Project>, state: &WorkspaceState, tree: &str, cycle: usize, tried: &[String]) -> Result<Vec<(String, Vec<String>)>> {
        let k = self.spec.agents.clamp(2, 64);
        let digest = self.knowledge.planner_digest(15);
        let signals = improvement_signals(state);
        let signal_text = if signals.is_empty() {
            String::new()
        } else {
            format!(
                "Measured weak spots (from scanning the code; passing tests do not mean these are fine):\n{}\n\n",
                signals.iter().take(12).map(|s| format!("- {}: {}", s.file, s.reasons.join("; "))).collect::<Vec<_>>().join("\n")
            )
        };
        let fix_kinds = "real bugs, missing tests, panics on bad input, error handling, performance hot spots, confusing code";
        let grow_kinds = "new features, new commands or subcommands, new tools or utilities the project's users would want, new modules, integrations, options and output formats that fit what the project is for (read the README and docs first)";
        let (what, kinds, fallback_ok) = match self.spec.ambition {
            Ambition::Fix => ("improvements to make to this repository right now", format!("Good kinds: {fix_kinds}."), true),
            Ambition::Grow => (
                "additions that would most expand what this project can do",
                format!("Every item must add something new: {grow_kinds}. Do not propose bug fixes or cleanups. A new feature may add new files; name them."),
                false,
            ),
            Ambition::Both => (
                "changes to make to this repository right now",
                format!("Make about half the items additions ({grow_kinds}) and the rest hardening ({fix_kinds}). A new feature may add new files; name them."),
                true,
            ),
        };
        let task = format!(
            "Find the {k} most valuable {what}. Focus: {goal}

Passing tests are not proof the code is good: read the source, compare what each doc comment promises with what the code does, and look for inputs that would panic or give wrong answers. Each item must be small enough for one agent to finish, independent of the others (they touch different files where possible), and verifiable: the project's tests must still pass afterwards, and every bug fix or new feature must come with tests that exercise it. {kinds}

{signal_text}{digest}
Return a JSON array of items, each naming the file(s) it changes and exactly what to build or fix.",
            goal = self.spec.goal
        );
        let b = self.knowledge.brief(&self.spec.goal, &[]);
        let context = if b.text.is_empty() { tree.to_string() } else { format!("{tree}\n\n{}", b.text) };
        let mut spec = self.spec_for(1000 + cycle, Role::Planner, task, state.clone(), vec![], context);
        spec.id = format!("planner-{}", cycle + 1);
        spec.verify = false;
        spec.max_steps = self.spec.max_steps.min(18);
        let r = self.run_one(spec, project.clone(), self.cancel.clone()).await;
        let mut items: Vec<String> = parse_items(&r.summary).or_else(|| r.transcript.iter().rev().find_map(|m| parse_items(&m.content))).unwrap_or_default();
        let done = |i: &String| tried.contains(i) && self.knowledge.verified_in(&self.id, i);
        items.retain(|i| i.len() > 12 && !done(i));
        if items.is_empty() && !fallback_ok {
            self.log("planner proposed no additions this round");
        } else if items.is_empty() {
            // The planner found nothing (small models often stop at "tests pass").
            // Fall back to the measured weak spots: one agent per weakest file.
            items = signals
                .iter()
                .map(|s| {
                    format!(
                        "Improve {}: {}. Read it fully, compare doc comments with behaviour and fix real bugs, make bad input return errors instead of panicking (update callers), and add tests that would have caught each problem. Keep every existing test passing.",
                        s.file,
                        s.reasons.join("; ")
                    )
                })
                .filter(|i| !done(i))
                .take(k)
                .collect();
            if !items.is_empty() {
                self.log(format!("planner proposed nothing; using {} measured weak spot(s) instead", items.len()));
            }
        }
        // Improvement items may add tests anywhere, so they are not scoped;
        // conflicting edits are caught when results are merged.
        Ok(items.into_iter().take(k * 2).map(|it| (it, vec![])).collect())
    }

    /// After a round: an agent reads what happened and writes lessons.
    async fn reflect(self: &Arc<Self>, project: &Arc<throng_engine::Project>, state: &WorkspaceState, tree: &str, cycle: usize) {
        let digest = self.knowledge.cycle_digest(&self.id, cycle);
        if digest.is_empty() {
            return;
        }
        let task = format!(
            "Round {} of improving this repository just finished. What each agent tried and how the verification engine judged it:\n{digest}\n\nWrite up to 8 lessons that would have made the failed attempts succeed or the successful ones faster: where things live, conventions, traps, which approach worked. Read code to confirm a lesson before writing it. Return them as a JSON array of strings in finish.summary.",
            cycle + 1
        );
        let mut spec = self.spec_for(2000 + cycle, Role::Reflector, task, state.clone(), vec![], tree.to_string());
        spec.id = format!("reflector-{}", cycle + 1);
        spec.verify = false;
        spec.max_steps = self.spec.max_steps.min(10);
        let r = self.run_one(spec, project.clone(), self.cancel.clone()).await;
        let mut lessons = parse_items(&r.summary).or_else(|| r.transcript.iter().rev().find_map(|m| parse_items(&m.content))).unwrap_or_default();
        lessons.extend(r.lessons.iter().cloned());
        if !lessons.is_empty() {
            let added = self.knowledge.add_lessons(&lessons, &[], &r.id);
            self.emit(SwarmEvent::Learned { agent: r.id.clone(), lessons, added });
        }
    }
}

impl AgentSpec {
    /// Give a worker what the project's knowledge base says about its task.
    fn briefed(mut self, sw: &Swarm) -> AgentSpec {
        if sw.spec.learn && (self.role == Role::Worker || self.role == Role::Reviewer) {
            let mut b = sw.knowledge.brief(&self.task, &self.scope);
            if !b.text.is_empty() {
                self.notes = b.text.clone();
            }
            if let Some(v) = &sw.vault {
                let k = &sw.knowledge;
                let ctx = v.context_with(&self.task, &self.scope, v.settings.max_context_tokens, &mut |path| match k.vault_decide(path) {
                    crate::knowledge::VaultPick::Show => crate::vault::Pick::Show,
                    crate::knowledge::VaultPick::Hold => crate::vault::Pick::Hold,
                    crate::knowledge::VaultPick::Skip => crate::vault::Pick::Skip,
                });
                b.shown.extend(ctx.shown.iter().map(|h| format!("vault:{}", h.path)));
                b.held.extend(ctx.held.iter().map(|h| format!("vault:{}", h.path)));
                if !ctx.text.is_empty() {
                    self.notes = if self.notes.is_empty() { ctx.text } else { format!("{}\n\n{}", self.notes, ctx.text) };
                }
            }
            let tools = sw.requests.brief();
            if !tools.is_empty() {
                self.notes = if self.notes.is_empty() { tools } else { format!("{}\n\n{}", self.notes, tools) };
            }
            sw.briefs.lock().insert(self.id.clone(), b);
        }
        if self.role == Role::Worker {
            self.repo_map = Some(sw.shared_repo_map(&self.start, &self.goal));
        }
        self
    }
}

/// Number of test cases in the tree (Rust, Python, JS/TS, Go conventions).
pub fn count_tests(state: &WorkspaceState) -> usize {
    let code_ext = ["rs", "py", "js", "ts", "tsx", "go", "java", "kt", "cs"];
    let mut n = 0;
    for (p, _) in state.files() {
        if !code_ext.iter().any(|e| p.ends_with(&format!(".{e}"))) || p.contains("node_modules/") || p.contains("target/") {
            continue;
        }
        let Ok(b) = state.read(&p) else { continue };
        let t = String::from_utf8_lossy(&b);
        n += t.matches("#[test]").count() + t.matches("#[tokio::test").count() + t.matches("def test_").count() + t.matches("func Test").count();
        if p.ends_with(".js") || p.ends_with(".ts") || p.ends_with(".tsx") {
            n += t.matches("\nit(").count() + t.matches(" it(").count() + t.matches("\ntest(").count() + t.matches(" test(").count();
        }
    }
    n
}

/// Weak-spot score of the given files (see `improvement_signals`).
pub fn weakness(state: &WorkspaceState, files: &[String]) -> u32 {
    improvement_signals(state).into_iter().filter(|s| files.contains(&s.file)).map(|s| s.score).sum()
}

/// Did going from `before` to `after` measurably improve the code? True when
/// tests were added or the touched files' weak spots went down.
pub fn measurable_gain(before: &WorkspaceState, after: &WorkspaceState) -> (bool, String) {
    let files = changed_between(before, after);
    let (t0, t1) = (count_tests(before), count_tests(after));
    let (w0, w1) = (weakness(before, &files), weakness(after, &files));
    let ok = t1 > t0 || w1 < w0;
    (ok, format!("tests {t0} -> {t1}, weak-spot score of changed files {w0} -> {w1}"))
}

/// The part of a failed build/test output that explains it: compiler errors
/// with their locations, or failed assertions; otherwise the last lines.
pub fn failure_gist(out: &str) -> String {
    let lines: Vec<&str> = out.lines().collect();
    let mut picked: Vec<String> = Vec::new();
    for (i, l) in lines.iter().enumerate() {
        let t = l.trim();
        let is_err = (t.starts_with("error[") || (t.starts_with("error:") && !t.starts_with("error: could not compile") && !t.starts_with("error: test failed")))
            || t.contains("panicked at")
            || t.starts_with("assertion")
            || t.starts_with("left:")
            || t.starts_with("right:")
            || t.starts_with("E   ")
            || t.starts_with("FAILED ")
            || t.starts_with("AssertionError");
        if is_err {
            let mut s = t.to_string();
            if let Some(loc) = lines.get(i + 1).map(|n| n.trim()).filter(|n| n.starts_with("-->")) {
                s.push(' ');
                s.push_str(loc);
            }
            if !picked.contains(&s) {
                picked.push(s);
            }
        }
        if picked.len() >= 4 {
            break;
        }
    }
    if picked.is_empty() {
        picked = lines.iter().rev().filter(|l| !l.trim().is_empty()).take(6).map(|l| l.trim().to_string()).collect::<Vec<_>>().into_iter().rev().collect();
    }
    picked.join(" | ").chars().take(700).collect()
}

pub struct Signal {
    pub file: String,
    pub score: u32,
    pub reasons: Vec<String>,
}

/// Cheap, language-aware scan for places that are likely to need work:
/// calls that panic on bad input, public functions no test mentions, and
/// TODO markers. Sorted weakest first.
pub fn improvement_signals(state: &WorkspaceState) -> Vec<Signal> {
    let files: Vec<String> = state.files().into_iter().map(|f| f.0).collect();
    let read = |p: &str| state.read(p).ok().map(|b| String::from_utf8_lossy(&b).to_string()).unwrap_or_default();
    let is_test = |p: &str| p.starts_with("tests/") || p.contains("/tests/") || p.contains("test_") || p.contains("_test.") || p.contains(".test.") || p.contains(".spec.");
    let code_ext = ["rs", "py", "js", "ts", "tsx", "go", "java", "kt", "cs", "rb", "cpp", "c", "h"];
    let src: Vec<&String> = files
        .iter()
        .filter(|p| {
            code_ext.iter().any(|e| p.ends_with(&format!(".{e}"))) && !is_test(p) && !p.contains("target/") && !p.contains("node_modules/") && !p.starts_with("examples/") && !p.starts_with("benches/")
        })
        .collect();
    let mut test_corpus = String::new();
    for p in files.iter().filter(|p| is_test(p)) {
        test_corpus.push_str(&read(p));
    }
    let fn_re = regex::Regex::new(r"(?m)^\s*pub\s+(?:async\s+)?fn\s+([A-Za-z_][A-Za-z0-9_]*)|^\s*def\s+([A-Za-z][A-Za-z0-9_]*)|^\s*export\s+(?:async\s+)?function\s+([A-Za-z_][A-Za-z0-9_]*)|^func\s+(?:\([^)]*\)\s*)?([A-Z][A-Za-z0-9_]*)").unwrap();
    let mut out = Vec::new();
    for p in src {
        let text = read(p);
        if text.len() > 400_000 {
            continue;
        }
        // Unit tests inside the file count as coverage for its own functions.
        let inline_tests = text.find("#[cfg(test)]").map(|i| text[i..].to_string()).unwrap_or_default();
        let body = text.find("#[cfg(test)]").map(|i| &text[..i]).unwrap_or(&text);
        let mut reasons = Vec::new();
        let mut score = 0u32;
        let panics = body.matches(".unwrap()").count() + body.matches(".expect(").count() + body.matches("panic!(").count() + body.matches("unreachable!(").count();
        if panics > 0 {
            reasons.push(format!("{panics} call(s) that can panic (unwrap/expect/panic!)"));
            score += panics as u32 * 3;
        }
        let mut untested = Vec::new();
        for c in fn_re.captures_iter(body) {
            let name = (1..=4).find_map(|i| c.get(i)).map(|m| m.as_str()).unwrap_or("");
            if name.is_empty() || name == "new" || name == "default" || name.starts_with('_') {
                continue;
            }
            let used = test_corpus.contains(&format!("{name}(")) || test_corpus.contains(&format!(".{name}")) || inline_tests.contains(&format!("{name}("));
            if !used {
                untested.push(name.to_string());
            }
        }
        if !untested.is_empty() {
            score += untested.len() as u32 * 2;
            reasons.push(format!("public function(s) no test calls: {}", untested.iter().take(8).cloned().collect::<Vec<_>>().join(", ")));
        }
        let todos = body.matches("TODO").count() + body.matches("FIXME").count();
        if todos > 0 {
            score += todos as u32;
            reasons.push(format!("{todos} TODO/FIXME"));
        }
        if score > 0 {
            out.push(Signal { file: p.clone(), score, reasons });
        }
    }
    out.sort_by(|a, b| b.score.cmp(&a.score).then(a.file.cmp(&b.file)));
    out
}

/// Pull a JSON array of strings out of free text.
pub fn parse_items(text: &str) -> Option<Vec<String>> {
    let v: serde_json::Value = {
        let t = text.trim();
        let direct = serde_json::from_str::<serde_json::Value>(t).ok().filter(|v| v.is_array() || v.is_object());
        match direct {
            Some(v) => v,
            None => {
                let start = text.find('[')?;
                let end = text.rfind(']')?;
                if end <= start {
                    return None;
                }
                let slice = &text[start..=end];
                serde_json::from_str(slice).or_else(|_| serde_json::from_str(&crate::agent::repair_json(slice))).ok()?
            }
        }
    };
    let arr: Vec<serde_json::Value> = match v {
        serde_json::Value::Array(a) => a,
        serde_json::Value::Object(o) => match o.get("items").or(o.get("tasks")) {
            Some(serde_json::Value::Array(a)) => a.clone(),
            _ => return None,
        },
        _ => return None,
    };
    Some(
        arr.iter()
            .filter_map(|x| match x {
                serde_json::Value::String(s) => Some(s.clone()),
                serde_json::Value::Object(o) => {
                    let task = o.get("task").or(o.get("title")).or(o.get("item")).or(o.get("description")).and_then(|t| t.as_str())?.to_string();
                    let files: Vec<String> = match o.get("files").or(o.get("scope")) {
                        Some(serde_json::Value::Array(a)) => a.iter().filter_map(|f| f.as_str().map(String::from)).collect(),
                        Some(serde_json::Value::String(s)) if !s.trim().is_empty() => vec![s.clone()],
                        _ => vec![],
                    };
                    if files.is_empty() || task.trim().is_empty() {
                        Some(task)
                    } else {
                        Some(format!("{} [files: {}]", task, files.join(", ")))
                    }
                }
                _ => None,
            })
            .filter(|s| !s.trim().is_empty())
            .collect(),
    )
}

pub type Results = BTreeMap<String, AgentResult>;

#[cfg(test)]
mod tests {
    use super::*;
    use throng_engine::tree::{BaseTree, HashMemo};

    #[test]
    fn signals_find_panics_and_untested() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("src")).unwrap();
        std::fs::create_dir_all(d.path().join("tests")).unwrap();
        std::fs::write(d.path().join("src/lib.rs"), "pub fn used() {}\npub fn lonely(x: &str) -> u32 { x.parse().unwrap() }\n").unwrap();
        std::fs::write(d.path().join("tests/t.rs"), "#[test] fn t() { used(); }").unwrap();
        let base = throng_engine::tree::BaseTree::index(d.path(), &throng_engine::tree::HashMemo::default()).unwrap();
        let sig = improvement_signals(&WorkspaceState::new(base));
        assert_eq!(sig.len(), 1);
        assert!(sig[0].reasons.iter().any(|r| r.contains("1 call(s) that can panic")));
        assert!(sig[0].reasons.iter().any(|r| r.contains("lonely") && !r.contains("used")));
    }

    #[test]
    fn gain_requires_tests_or_fewer_weak_spots() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("src")).unwrap();
        std::fs::write(d.path().join("src/lib.rs"), "pub fn f(x: &str) -> u32 { x.parse().unwrap() }\n").unwrap();
        let base = WorkspaceState::new(throng_engine::tree::BaseTree::index(d.path(), &throng_engine::tree::HashMemo::default()).unwrap());
        // unwrap -> panic!: same weakness, no tests: not a gain
        let swap = base.with_file("src/lib.rs", b"pub fn f(x: &str) -> u32 { x.parse().unwrap_or_else(|_| panic!(\"bad\")) }\n".to_vec());
        assert!(!measurable_gain(&base, &swap).0);
        // returns an error instead: weakness drops
        let fixed = base.with_file("src/lib.rs", b"pub fn f(x: &str) -> Result<u32, std::num::ParseIntError> { x.parse() }\n".to_vec());
        assert!(measurable_gain(&base, &fixed).0);
        // adds a test: gain
        let tested = base.with_file("tests/f.rs", b"#[test] fn t() { assert_eq!(f(\"1\"), 1); }\n".to_vec());
        assert!(measurable_gain(&base, &tested).0);
    }

    #[test]
    fn gist_keeps_the_compiler_error() {
        let out = "   Compiling x
error[E0277]: the `?` operator can only be used in a function that returns `Result`
 --> src/parse.rs:7:74
  |
error: could not compile `x` (lib) due to 2 previous errors
";
        let g = failure_gist(out);
        assert!(g.contains("E0277") && g.contains("parse.rs:7:74") && !g.contains("could not compile"), "{g}");
    }

    #[test]
    fn items_and_merge() {
        assert_eq!(parse_items("Plan:\n[\"a\", \"b\"]\nthanks").unwrap(), vec!["a", "b"]);
        assert_eq!(parse_items("[{\"task\": \"x\"}]").unwrap(), vec!["x"]);
        assert!(parse_items("none").is_none());
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("a.txt"), "1\n2\n3\n4\n5\n6\n7\n").unwrap();
        std::fs::write(d.path().join("b.txt"), "b\n").unwrap();
        let base = WorkspaceState::new(BaseTree::index(d.path(), &HashMemo::default()).unwrap());
        let x = base.with_file("a.txt", b"one\n2\n3\n4\n5\n6\n7\n".to_vec());
        let y = base.with_file("a.txt", b"1\n2\n3\n4\n5\n6\nseven\n".to_vec()).with_file("b.txt", b"B\n".to_vec());
        let m = merge_into(&base, &base, &x).unwrap();
        let m = merge_into(&m, &base, &y).unwrap();
        assert_eq!(String::from_utf8(m.read("a.txt").unwrap()).unwrap(), "one\n2\n3\n4\n5\n6\nseven\n");
        assert_eq!(m.read("b.txt").unwrap(), b"B\n");
        let z = base.with_file("a.txt", b"uno\n2\n3\n4\n5\n6\n7\n".to_vec());
        assert!(merge_into(&m, &base, &z).is_err());
    }
}
