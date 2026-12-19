//! A session: one conversation with a lead agent on one repository.
//!
//! The lead reads, edits and checks code in a session workspace (an overlay
//! of the repo snapshot, like every swarm agent's), can start swarms whose
//! verified result merges back into that workspace, keeps a todo list, asks
//! the user questions and uses git. Its edits reach the user's files by the
//! apply mode: `ask` (the user applies), `verified` (written when the turn
//! ends: a verified change, or under apply policy `best`, the default, the
//! turn's best attempt, which the verdict marks not verified) or `plan`
//! (read-only). Sessions persist as JSON lines and resume. Every front end (terminal, `throng -p`, the bridge for the VS Code
//! extension and desktop app) drives the same `Session` and renders the same
//! [`SessionEvent`] stream.

pub mod compact;
pub mod config;
pub mod context;
pub mod cost;
pub mod markup;
pub mod mock;
pub mod permission;
pub mod replay;
pub mod routing;
pub mod store;
pub mod tools;
pub mod verdict;

use crate::agent::parse_text_calls;
use crate::events::{AgentState, CheckBrief, SwarmEvent};
use crate::guard::{Guard, GuardPolicy};
use crate::llm::sched::{Budget, BudgetState, LlmError, LlmScheduler};
use crate::llm::{build_provider, ChatRequest, ChatResponse, Message, Role, ToolCall, ToolSpec};
use crate::swarm::{Pattern, Swarm, SwarmSpec};
use crate::tools::{unified_diff, ToolCtx};
use anyhow::{anyhow, Result};
use config::{Config, ModelSpec};
use cost::Ledger;
use parking_lot::Mutex;
use regex::Regex;
use routing::{RouteStats, Router};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Instant;
use store::{Entry, Store};
use throng_engine::proc::tokio_util_cancel::Token;
use throng_engine::tree::WorkspaceState;
use throng_engine::{Engine, Priority, Project};
use tokio::sync::{broadcast, oneshot};

// ---------- public types ----------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Hash)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Ask,
    Verified,
    Plan,
}

impl Mode {
    pub fn parse(s: &str) -> Option<Mode> {
        Some(match s.trim().to_ascii_lowercase().as_str() {
            "ask" | "default" => Mode::Ask,
            "verified" | "verify" | "auto" => Mode::Verified,
            "plan" | "read-only" | "readonly" => Mode::Plan,
            _ => return None,
        })
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Ask => "ask",
            Mode::Verified => "verified",
            Mode::Plan => "plan",
        }
    }
    /// Shift+Tab order.
    pub fn next(self) -> Mode {
        match self {
            Mode::Ask => Mode::Verified,
            Mode::Verified => Mode::Plan,
            Mode::Plan => Mode::Ask,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Todo {
    pub text: String,
    /// pending | in_progress | done
    pub status: String,
}

impl Todo {
    pub fn mark(&self) -> &'static str {
        match self.status.as_str() {
            "done" => "x",
            "in_progress" => "~",
            _ => " ",
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct StatusInfo {
    pub session: String,
    pub model: String,
    pub mode: String,
    pub context_tokens: u64,
    pub context_window: u64,
    pub context_pct: f64,
    pub cost_usd: f64,
    pub budget_usd: Option<f64>,
    pub agents_running: usize,
    pub cache_hit_pct: f64,
    pub pending_files: usize,
    pub turn_running: bool,
    /// Tokens of every call so far (in, out, cache read and write).
    #[serde(default)]
    pub tokens: u64,
    /// Who pays for the calls: claude-plan | chatgpt-plan | api | local.
    #[serde(default)]
    pub billed_to: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct TurnOutcome {
    /// The lead's last answer.
    pub text: String,
    /// Files changed in the session workspace during the turn.
    pub changed: Vec<String>,
    /// Files with unapplied edits after the turn.
    pub pending: Vec<String>,
    /// Files written to the user's repo at the end of the turn.
    pub applied: Vec<String>,
    /// Is the turn a verified change: `verdict.outcome == verified_change`
    /// (since 0.6.0; before, a check that only kept earlier failures from
    /// growing also counted). None when nothing changed.
    pub verified: Option<bool>,
    pub check: Option<CheckBrief>,
    /// How the verdict was reached: "verified (N pre-existing failures unchanged)",
    /// or the newly failing tests when not verified.
    pub verify_note: Option<String>,
    /// Why the turn stopped early: interrupted, budget, max steps, error.
    pub stopped: Option<String>,
    pub steps: usize,
    pub cost_usd: f64,
    /// The turn's verdict (outcome, exit code, checks, files, cost). Front
    /// ends read it from the `session.turn` end event's `verdict` field.
    #[serde(skip)]
    pub verdict: Option<Box<verdict::Verdict>>,
    /// The proof gate on the final change, when it was on for the turn.
    #[serde(skip)]
    pub proof: Option<(crate::proof::Status, crate::proof::ProofReport)>,
}

/// Everything a front end renders. Serialized with a `type` tag.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum SessionEvent {
    #[serde(rename = "session.started")]
    Started { session: String, repo: String, model: String, mode: Mode, resumed: bool, messages: usize },
    /// phase: start or end. The end event carries the turn's verdict
    /// (schema `throng.verdict/1`), an error verdict when the turn failed.
    #[serde(rename = "session.turn")]
    Turn {
        phase: String,
        text: String,
        outcome: Option<TurnOutcome>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        verdict: Option<Box<verdict::Verdict>>,
    },
    /// phase: delta (streamed text) or final (the whole message).
    #[serde(rename = "session.message")]
    Message { phase: String, role: String, text: String },
    /// phase: start or end.
    #[serde(rename = "session.tool")]
    Tool { phase: String, call_id: String, name: String, label: String, ok: Option<bool>, output: String, ms: u64 },
    #[serde(rename = "session.diff")]
    Diff { path: String, diff: String, added: usize, removed: usize, source: String },
    #[serde(rename = "session.check")]
    Check { check: CheckBrief, source: String },
    #[serde(rename = "session.todo")]
    Todo { items: Vec<Todo> },
    #[serde(rename = "session.cost")]
    Cost { usd: f64, budget_usd: Option<f64>, tokens: u64, last_call_usd: f64, model: String },
    /// The lead wants to do something risky; answer with `Session::answer(id, "y" | "a" | "n")`.
    #[serde(rename = "session.permission")]
    Permission { id: String, kind: String, detail: String },
    /// The lead asks the user; answer with `Session::answer(id, text)`.
    #[serde(rename = "session.question")]
    Question { id: String, question: String, options: Vec<String> },
    #[serde(rename = "session.status")]
    Status { status: StatusInfo },
    /// A swarm the lead started: the swarm's own events.
    #[serde(rename = "session.swarm")]
    Swarm { swarm: String, event: SwarmEvent },
    #[serde(rename = "session.applied")]
    Applied { files: Vec<String> },
    #[serde(rename = "session.notice")]
    Notice { level: String, text: String },
}

pub struct SessionOptions {
    pub repo: PathBuf,
    /// The engine's data dir; sessions live in `<data_dir>/sessions`.
    pub data_dir: PathBuf,
    pub config: Config,
    pub mode: Option<Mode>,
    /// Lead model override.
    pub model: Option<ModelSpec>,
    /// Resume this session id; empty string: the latest session on this repo.
    pub resume: Option<String>,
    /// A person can answer permission prompts and questions.
    pub interactive: bool,
    /// Without a person: allow commands that would ask.
    pub auto_approve: bool,
    pub budget_usd: Option<f64>,
}

impl SessionOptions {
    pub fn new(repo: PathBuf, data_dir: PathBuf) -> SessionOptions {
        let config = Config::load(&repo);
        SessionOptions { repo, data_dir, config, mode: None, model: None, resume: None, interactive: true, auto_approve: false, budget_usd: None }
    }
}

// ---------- internals ----------

struct Applied {
    /// (path, content before, content written)
    files: Vec<(String, Option<Vec<u8>>, Option<Vec<u8>>)>,
}

struct TurnMark {
    msg_index: usize,
    ws: WorkspaceState,
}

/// The proof gate's state for one turn: the examiner's tests (written and
/// sorted by the keep rule once, on the base) and the gate's latest run.
#[derive(Clone)]
struct ProofTurn {
    /// None until a check the proof gate has a template for is known: taken
    /// from the project's main check when the turn starts, else from the
    /// check the hand-back ran (for a replay, the first replayed command
    /// with a template).
    runner: Option<crate::proof::Runner>,
    /// The runner came from the agent's replayed test commands.
    from_replay: bool,
    /// Why there is no runner when the hand-back check was a replay none of
    /// whose commands has a proof template (`npm test`, `go test`): the
    /// verdict's proof gate then reads `not_run` with this reason.
    no_template: Option<String>,
    examiner: ModelSpec,
    /// What the examiner tests, taken when the turn starts: a compaction
    /// later in the turn may fold the request into a summary.
    goal: String,
    exam: Option<crate::proof::Exam>,
    /// The latest gate run and the workspace state (hex id) it ran on.
    last: Option<(String, crate::proof::GateRun)>,
    /// On the latest hand-back.
    status: crate::proof::Status,
}

impl ProofTurn {
    /// The status and report for the verdict. None when the turn changed
    /// nothing and the examiner never ran.
    fn finish(self, changed: bool) -> Option<(crate::proof::Status, crate::proof::ProofReport)> {
        if let (None, Some(why), true) = (&self.runner, &self.no_template, changed) {
            let discarded = vec![crate::proof::Discarded { name: "examiner".into(), reason: why.clone() }];
            return Some((crate::proof::Status::NotRun, crate::proof::ProofReport { examiner_model: self.examiner.label(), discarded, ..Default::default() }));
        }
        if self.runner.is_none() || (self.exam.is_none() && !changed) {
            return None;
        }
        let failures = match (self.status, &self.last) {
            (crate::proof::Status::Fail, Some((_, r))) => r.failures.clone(),
            _ => vec![],
        };
        let report = match &self.exam {
            Some(e) => e.report(failures),
            None => crate::proof::ProofReport { examiner_model: self.examiner.label(), ..Default::default() },
        };
        Some((self.status, report))
    }
}

struct State {
    messages: Vec<Message>,
    todos: Vec<Todo>,
    mode: Mode,
    router: Router,
    ledger: Ledger,
    budget: Option<f64>,
    project: Arc<Project>,
    ws: WorkspaceState,
    undo: Vec<Applied>,
    turns: Vec<TurnMark>,
    allow_always: HashSet<String>,
    native_off: HashSet<String>,
    /// Models that made well-formed native tool calls in this session.
    native_ok: HashSet<String>,
    last_prompt_tokens: u64,
    turn_running: bool,
    title: String,
    /// The last check the lead ran itself in the current turn.
    lead_check: Option<CheckBrief>,
    /// Test commands the lead ran through `run` in the current turn, for
    /// replay when the repository's check cannot run.
    agent_runs: Vec<replay::AgentRun>,
}

/// Where a hand-back check came from, and what stood in for it.
#[derive(Clone, Debug, Default)]
struct CheckMeta {
    /// configured | detected | agent_replay (`verdict::SOURCE_*`).
    source: &'static str,
    /// The check's command line; for a replay, the replayed commands.
    command: String,
    /// The tool the detected check's runner needed and did not find.
    unavailable: Option<String>,
    /// Why nothing could run on the change, when nothing did.
    note: Option<String>,
    /// The replayed commands and their results.
    replay: Vec<verdict::ReplayRun>,
    /// The agent's test runs that were not replayed, and why
    /// (`replay::plan`), as one sentence for the verdict note.
    not_replayed: Option<String>,
}

/// The start of the message a lead gets when no check could run on its
/// change and it has run no test command to replay.
pub const NO_CHECK_ROUND: &str = "[throng] No test has run on your change";

/// How strong the evidence for a graded state is, weakest first (apply
/// policy `best` writes the strongest). A state whose checks show a test
/// failing that passes on the untouched code is never a candidate.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Tier {
    /// No check could run on it, or its check failed no worse than the
    /// untouched repository does.
    Unchecked,
    /// The repository's existing check finds no new failure.
    CheckHeld,
    /// Every replayed test command of the agent's passes on it.
    ReplayPass,
    /// Its kept independent proof tests pass.
    ProofPass,
}

impl Tier {
    /// Why it was the best attempt, for the verdict's note.
    pub fn words(self) -> &'static str {
        match self {
            Tier::Unchecked => "no check could vouch for it",
            Tier::CheckHeld => "the existing check finds no new failure",
            Tier::ReplayPass => "your agent's replayed test run passes on it",
            Tier::ProofPass => "its independent proof tests pass",
        }
    }
}

/// A state the hand-back graded during the turn, with what it was told.
#[derive(Clone)]
struct Candidate {
    ws: WorkspaceState,
    tier: Tier,
    check: Option<CheckBrief>,
    meta: Option<CheckMeta>,
    verify_note: Option<String>,
    proof: Option<(crate::proof::Status, Option<(String, crate::proof::GateRun)>)>,
}

/// The best of the turn's graded states: the strongest tier, the earliest on
/// a tie (a later attempt has to earn its place). Each state counts with its
/// latest grade; a state graded as worse than the untouched code is `None`.
fn best_candidate(graded: &[(throng_engine::tree::Hash, Option<Candidate>)]) -> Option<Candidate> {
    let mut best: Option<&Candidate> = None;
    for c in graded.iter().filter_map(|(_, c)| c.as_ref()) {
        if best.is_none_or(|b| c.tier > b.tier) {
            best = Some(c);
        }
    }
    best.cloned()
}

/// Did a replayed command do worse on the change than on the untouched
/// repository: it passed there and not here, or more of its tests fail? A
/// command whose base run counted no test ran only tests new in the change,
/// and no existing test of it can get worse.
fn replay_regressed(runs: &[verdict::ReplayRun]) -> bool {
    runs.iter().any(|r| match &r.base {
        Some(b) if b.counted => (b.passes() && !r.candidate.passes()) || r.candidate.failed > b.failed,
        _ => false,
    })
}

/// The message a lead gets when its change ends a turn and no test ran on
/// it: it can run commands, which tests to run, and (when throng detected
/// one) the runner's command line to start from, as a call it can write.
fn no_test_round(why: &str, runner: Option<&str>, native: bool) -> String {
    let example = match runner {
        Some(r) => {
            let cmd = format!("{} <the test files, modules or labels that cover your change>", r.trim());
            if native {
                format!(" Call run with the command `{cmd}`.")
            } else {
                format!(" For example:\n<tool name=\"run\">{}</tool>", json!({ "command": cmd }))
            }
        }
        None => String::new(),
    };
    format!(
        "{NO_CHECK_ROUND} ({why}). You can run commands: run the project's existing tests that cover your change now, with the run tool, not the whole suite.{example}\nA test you add only counts beside existing ones; throng re-runs your test commands on the final change to verify it. Then end your turn."
    )
}

/// Fill the turn's files, check, note, proof and legacy flag from its final
/// state `ws`. Returns whether the last check belongs to an earlier state of
/// a turn that stopped (stale).
fn settle(out: &mut TurnOutcome, ws0: &WorkspaceState, ws: &WorkspaceState, last_check: Option<&CheckBrief>, verify_note: &Option<String>, proof_turn: Option<&ProofTurn>) -> bool {
    out.changed = crate::swarm::changed_between(ws0, ws);
    out.pending = ws.changed();
    out.check = last_check.cloned();
    out.verify_note = verify_note.clone();
    out.proof = proof_turn.cloned().and_then(|pt| pt.finish(!out.changed.is_empty() || !out.pending.is_empty()));
    out.verified = if out.pending.is_empty() && out.changed.is_empty() { None } else { last_check.map(|c| c.ok).or(Some(false)) };
    let stale = matches!((last_check, out.stopped.is_some()), (Some(c), true) if !throng_engine::tree::hex(&ws.id()).starts_with(&c.state_id));
    // A stopped turn's last check may be stale.
    if stale && !ws.overlay.is_empty() {
        out.verified = Some(false);
    }
    stale
}

/// A profile's command line ("" when the project has no such profile).
fn profile_command(project: &Project, profile: &str) -> String {
    project.profile(profile).map(|p| std::iter::once(p.program.as_str()).chain(p.args.iter().map(|a| a.as_str())).collect::<Vec<_>>().join(" ")).unwrap_or_default()
}

struct Inner {
    id: String,
    repo: PathBuf,
    data_dir: PathBuf,
    cfg: Config,
    engine: Engine,
    sched: Arc<LlmScheduler>,
    tx: broadcast::Sender<SessionEvent>,
    st: Mutex<State>,
    turn_lock: tokio::sync::Mutex<()>,
    cancel: Mutex<Token>,
    answers: Mutex<HashMap<String, oneshot::Sender<String>>>,
    budget_state: Arc<BudgetState>,
    store: Store,
    guard: Arc<Guard>,
    bus: Arc<crate::bus::Bus>,
    mcp: crate::mcp_client::McpHub,
    requests: Arc<crate::requests::ToolRequests>,
    knowledge: Arc<crate::knowledge::Knowledge>,
    stats: Mutex<RouteStats>,
    active_swarm: Mutex<Option<Arc<Swarm>>>,
    last_swarm: Mutex<Option<Arc<Swarm>>>,
    interactive: bool,
    auto_approve: bool,
    seq: std::sync::atomic::AtomicU64,
}

/// A conversation with the lead agent. Cheap to clone; all clones share it.
#[derive(Clone)]
pub struct Session {
    inner: Arc<Inner>,
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn new_id() -> String {
    let t = now_ms();
    let r = fastrand::u32(..) & 0xffff;
    format!("{}-{r:04x}", t / 1000)
}

fn clip(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        format!("{}…", s.chars().take(n.saturating_sub(1)).collect::<String>())
    }
}

/// The visible part of an assistant reply: tool-call markup removed (throng's
/// `<tool>` blocks and the `<invoke>`, `<function_calls>`, `<function=...>`
/// and `<parameter>` shapes; see [`markup`]).
pub fn visible_text(text: &str) -> String {
    markup::strip(text)
}

/// A reply that announces work instead of doing it ("Let me read the file:").
fn looks_unfinished(text: &str) -> bool {
    let t = visible_text(text);
    let last = t.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").trim().to_lowercase();
    if last.is_empty() {
        return true;
    }
    last.ends_with(':') || ["let me ", "i'll ", "i will ", "now i ", "next, i", "next i ", "i'm going to", "let's "].iter().any(|p| last.starts_with(p) || last.contains(&format!(". {p}")))
}

fn gutter_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"^\s*\d+ \| ?").unwrap())
}

/// Every non-empty line starts with a read_file gutter ("   12 | ").
fn has_gutter(s: &str) -> bool {
    let lines: Vec<&str> = s.lines().filter(|l| !l.trim().is_empty()).collect();
    !lines.is_empty() && lines.iter().all(|l| gutter_re().is_match(l))
}

fn strip_gutter(s: &str) -> String {
    s.lines().map(|l| gutter_re().replace(l, "").to_string()).collect::<Vec<_>>().join("\n")
}

fn status_of(r: &throng_engine::CheckResult) -> String {
    let c = r.counts();
    format!("{} {} ({} passed, {} failed)", r.profile, if r.ok { "PASS" } else { "FAIL" }, c.passed, c.failed)
}

impl Session {
    // ----- lifecycle -----

    /// Open a new session on `opts.repo`, or resume one.
    pub async fn open(opts: SessionOptions, engine: Engine, sched: Arc<LlmScheduler>) -> Result<Session> {
        let repo = opts.repo.canonicalize().map(|p| throng_engine::tree::strip_verbatim(&p)).map_err(|e| anyhow!("open {}: {e}", opts.repo.display()))?;
        if !repo.is_dir() {
            return Err(anyhow!("not a folder: {}", repo.display()));
        }
        let cfg = opts.config.clone();
        // Resume: find the session file and replay it.
        let (id, replay) = match &opts.resume {
            Some(want) => {
                let id = if want.is_empty() {
                    store::list(&opts.data_dir, Some(&repo)).first().map(|m| m.id.clone()).ok_or_else(|| anyhow!("no earlier session on {}", repo.display()))?
                } else {
                    want.clone()
                };
                let r = Store::new(&opts.data_dir, &id).replay().map_err(|e| anyhow!("cannot resume session {id}: {e}"))?;
                (id, Some(r))
            }
            None => (new_id(), None),
        };
        let name = repo.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "repo".into());
        let origin = crate::repo::capture_origin(&repo);
        let base_dir = crate::repo::snapshot(&repo, &engine.instance_dir())?;
        let project = engine.open_project(&base_dir, &name)?;
        project.base.set_origin(origin);
        // Warm the engine (first build) in the background: the user can type
        // meanwhile, and the first check waits for it.
        let (e2, p2) = (engine.clone(), project.clone());
        tokio::spawn(async move {
            let _ = e2.ensure_ready(&p2).await;
        });
        let mut ws = WorkspaceState::new(project.base.clone());

        // Detection probes the machine (signed-in CLIs, Ollama; finding and
        // asking Codex starts processes), so it runs only when no lead is
        // configured or passed in: otherwise its answer is never used.
        let default_lead =
            if cfg.role("lead").is_some() || opts.model.is_some() { ModelSpec::new("ollama", config::default_model("ollama")) } else { config::detect_default(&|k| std::env::var(k).ok()) };
        let mut router = Router::new(&cfg, default_lead);
        let mut mode = opts.mode.or_else(|| cfg.session.mode.as_deref().and_then(Mode::parse)).unwrap_or(Mode::Ask);
        let mut budget = opts.budget_usd.or(cfg.session.budget_usd);
        let (mut messages, mut todos, mut ledger, mut title) = (Vec::new(), Vec::new(), Ledger::default(), String::new());
        let resumed = replay.is_some();
        if let Some(r) = replay {
            messages = r.messages;
            todos = r.todos;
            ledger = r.ledger;
            title = r.title;
            if opts.mode.is_none() {
                if let Some(m) = r.mode.as_deref().and_then(Mode::parse) {
                    mode = m;
                }
            }
            if opts.budget_usd.is_none() {
                if let Some(b) = r.budget {
                    budget = b;
                }
            }
            for (role, spec) in &r.models {
                if let Some(m) = ModelSpec::parse(spec) {
                    router.set(role, m);
                }
            }
            for (p, content) in &r.pending {
                ws = match content {
                    Some(c) => ws.with_file(p, c.clone().into_bytes()),
                    None => ws.with_deleted(p),
                };
            }
        }
        if let Some(m) = &opts.model {
            router.set("lead", m.clone());
        }
        let policy = GuardPolicy { allow_network: cfg.session.allow_network.unwrap_or(false), ..GuardPolicy::default() };
        let (tx, _) = broadcast::channel(8192);
        let store = Store::new(&opts.data_dir, &id);
        let inner = Inner {
            id: id.clone(),
            repo: repo.clone(),
            data_dir: opts.data_dir.clone(),
            engine: engine.clone(),
            sched,
            tx,
            st: Mutex::new(State {
                messages,
                todos,
                mode,
                router,
                ledger,
                budget,
                project,
                ws,
                undo: vec![],
                turns: vec![],
                allow_always: HashSet::new(),
                native_off: HashSet::new(),
                native_ok: HashSet::new(),
                last_prompt_tokens: 0,
                turn_running: false,
                title,
                lead_check: None,
                agent_runs: vec![],
            }),
            turn_lock: tokio::sync::Mutex::new(()),
            cancel: Mutex::new(Token::default()),
            answers: Mutex::new(HashMap::new()),
            budget_state: Arc::new(BudgetState::new(Budget::default())),
            store,
            guard: Arc::new(Guard::new(policy)),
            bus: Arc::new(crate::bus::Bus::default()),
            mcp: crate::mcp_client::McpHub::load(&repo),
            requests: crate::requests::ToolRequests::open(&opts.data_dir),
            knowledge: crate::knowledge::Knowledge::open(&opts.data_dir, &repo),
            stats: Mutex::new(RouteStats::open(&opts.data_dir, &repo)),
            active_swarm: Mutex::new(None),
            last_swarm: Mutex::new(None),
            interactive: opts.interactive,
            auto_approve: opts.auto_approve,
            seq: std::sync::atomic::AtomicU64::new(0),
            cfg,
        };
        let s = Session { inner: Arc::new(inner) };
        if !s.strict_verify() {
            // Grade the untouched workspace in the background; the engine caches it.
            let me = s.clone();
            tokio::spawn(async move {
                let _ = me.baseline(Priority::Speculative).await;
            });
        }
        if !resumed {
            let st = s.inner.st.lock();
            s.inner.store.append(&Entry::Meta { id: id.clone(), repo: store::canonical(&repo), created_ms: now_ms(), model: st.router.lead().label(), mode: st.mode.as_str().into() });
            s.inner.store.append(&Entry::Mode { mode: st.mode.as_str().into() });
            if let Some(b) = st.budget {
                s.inner.store.append(&Entry::Budget { usd: Some(b) });
            }
        }
        let (model, mode, n) = {
            let st = s.inner.st.lock();
            (st.router.lead().label(), st.mode, st.messages.len())
        };
        s.emit(SessionEvent::Started { session: id, repo: repo.display().to_string(), model, mode, resumed, messages: n });
        Ok(s)
    }

    /// MCP servers configured for this session and their state.
    pub fn mcp_servers(&self) -> Vec<crate::mcp_client::ServerInfo> {
        self.inner.mcp.list()
    }

    /// Stop all started MCP servers.
    pub async fn close_mcp(&self) {
        self.inner.mcp.shutdown().await;
    }

    pub fn id(&self) -> &str {
        &self.inner.id
    }
    pub fn repo(&self) -> &Path {
        &self.inner.repo
    }
    /// The data dir this session is stored under.
    pub fn data_dir(&self) -> &Path {
        &self.inner.data_dir
    }
    pub fn engine(&self) -> &Engine {
        &self.inner.engine
    }
    pub fn config(&self) -> &Config {
        &self.inner.cfg
    }
    pub fn subscribe(&self) -> broadcast::Receiver<SessionEvent> {
        self.inner.tx.subscribe()
    }
    fn emit(&self, e: SessionEvent) {
        let _ = self.inner.tx.send(e);
    }
    fn notice(&self, level: &str, text: impl Into<String>) {
        self.emit(SessionEvent::Notice { level: level.into(), text: text.into() });
    }

    // ----- state accessors -----

    pub fn mode(&self) -> Mode {
        self.inner.st.lock().mode
    }
    pub fn set_mode(&self, m: Mode) {
        self.inner.st.lock().mode = m;
        self.inner.store.append(&Entry::Mode { mode: m.as_str().into() });
        self.emit_status();
    }
    pub fn model(&self, role: &str) -> ModelSpec {
        let st = self.inner.st.lock();
        let stats = self.inner.stats.lock();
        st.router.role(role, &stats)
    }
    pub fn set_model(&self, role: &str, m: ModelSpec) {
        self.inner.st.lock().router.set(role, m.clone());
        self.inner.store.append(&Entry::Model { role: role.into(), spec: m.label() });
        self.emit_status();
    }
    pub fn routing(&self) -> String {
        let st = self.inner.st.lock();
        let stats = self.inner.stats.lock();
        st.router.describe(&stats)
    }
    pub fn budget(&self) -> Option<f64> {
        self.inner.st.lock().budget
    }
    pub fn set_budget(&self, usd: Option<f64>) {
        self.inner.st.lock().budget = usd.filter(|b| *b > 0.0);
        self.inner.store.append(&Entry::Budget { usd });
        self.emit_status();
    }
    pub fn ledger(&self) -> Ledger {
        self.inner.st.lock().ledger.clone()
    }
    pub fn cost_report(&self) -> String {
        let st = self.inner.st.lock();
        st.ledger.report(st.budget)
    }
    pub fn todos(&self) -> Vec<Todo> {
        self.inner.st.lock().todos.clone()
    }
    pub fn messages(&self) -> Vec<Message> {
        self.inner.st.lock().messages.clone()
    }
    pub fn workspace(&self) -> WorkspaceState {
        self.inner.st.lock().ws.clone()
    }
    pub fn project(&self) -> Arc<Project> {
        self.inner.st.lock().project.clone()
    }
    /// Files with unapplied edits.
    pub fn pending(&self) -> Vec<String> {
        self.inner.st.lock().ws.changed()
    }
    /// Unified diff of the unapplied edits.
    pub fn pending_diff(&self) -> String {
        crate::repo::patch_text(&self.workspace())
    }
    /// The user turns so far: (index, first line).
    pub fn turns(&self) -> Vec<(usize, String)> {
        let st = self.inner.st.lock();
        st.messages
            .iter()
            .enumerate()
            .filter(|(_, m)| m.role == Role::User && !m.content.starts_with("[throng") && !m.content.starts_with("[tool result"))
            .map(|(i, m)| (i, m.content.lines().next().unwrap_or("").chars().take(100).collect()))
            .collect()
    }
    pub fn is_running(&self) -> bool {
        self.inner.st.lock().turn_running
    }

    pub fn status(&self) -> StatusInfo {
        let st = self.inner.st.lock();
        let stats = self.inner.stats.lock();
        let lead = st.router.role("lead", &stats);
        drop(stats);
        let p = self.inner.cfg.provider(&lead.provider);
        let window = cost::context_window(&lead.provider, &lead.model, p.num_ctx.or(if lead.provider == "ollama" { Some(16384) } else { None }));
        let used = if st.last_prompt_tokens > 0 { st.last_prompt_tokens } else { compact::approx_tokens(&st.messages) + 3000 };
        let es = self.inner.engine.stats();
        let served = es.hits + es.coalesced;
        let agents_running = self.inner.active_swarm.lock().as_ref().map(|s| s.snapshot.lock().agents.iter().filter(|a| !a.state.is_terminal()).count()).unwrap_or(0);
        StatusInfo {
            session: self.inner.id.clone(),
            model: lead.label(),
            mode: st.mode.as_str().into(),
            context_tokens: used,
            context_window: window,
            context_pct: (used as f64 / window.max(1) as f64 * 100.0).min(100.0),
            cost_usd: st.ledger.usd(),
            budget_usd: st.budget,
            agents_running,
            cache_hit_pct: if es.requests > 0 { served as f64 / es.requests as f64 * 100.0 } else { 0.0 },
            pending_files: st.ws.overlay.len(),
            turn_running: st.turn_running,
            tokens: st.ledger.total.tokens(),
            billed_to: cost::billed_to(&lead.provider).to_string(),
        }
    }

    fn emit_status(&self) {
        self.emit(SessionEvent::Status { status: self.status() });
    }

    // ----- interaction -----

    /// Stop the running turn (Esc). Pending questions are answered "no".
    pub fn interrupt(&self) {
        self.inner.cancel.lock().cancel();
        if let Some(sw) = self.inner.active_swarm.lock().as_ref() {
            sw.stop();
        }
        let pending: Vec<oneshot::Sender<String>> = self.inner.answers.lock().drain().map(|(_, v)| v).collect();
        for p in pending {
            let _ = p.send("n".into());
        }
    }

    /// Answer a permission prompt or question by id. False if nothing waits on it.
    pub fn answer(&self, id: &str, text: &str) -> bool {
        match self.inner.answers.lock().remove(id) {
            Some(tx) => tx.send(text.to_string()).is_ok(),
            None => false,
        }
    }

    async fn wait_answer(&self, id: String, event: SessionEvent, cancel: &Token) -> Option<String> {
        let (tx, rx) = oneshot::channel();
        self.inner.answers.lock().insert(id.clone(), tx);
        self.emit(event);
        tokio::select! {
            r = rx => r.ok(),
            _ = cancel.cancelled() => {
                self.inner.answers.lock().remove(&id);
                None
            }
        }
    }

    fn next_id(&self, prefix: &str) -> String {
        format!("{prefix}{}", self.inner.seq.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1)
    }

    /// Ask the user to allow something risky. Remembers "always" answers.
    async fn permit(&self, kind: &str, detail: &str, key: &str, cancel: &Token) -> bool {
        if self.inner.st.lock().allow_always.contains(key) {
            return true;
        }
        if !self.inner.interactive {
            return self.inner.auto_approve;
        }
        let id = self.next_id("p");
        let ev = SessionEvent::Permission { id: id.clone(), kind: kind.into(), detail: detail.into() };
        match self.wait_answer(id, ev, cancel).await.as_deref().map(|s| s.trim().to_ascii_lowercase()) {
            Some(a) if a == "a" || a == "always" => {
                self.inner.st.lock().allow_always.insert(key.to_string());
                true
            }
            Some(a) => a == "y" || a == "yes" || a == "once",
            None => false,
        }
    }

    // ----- models -----

    fn lane_for(&self, spec: &ModelSpec) -> Result<String> {
        let pc = self.inner.cfg.provider_config(spec);
        let lane = format!("session:{}:{}", spec.provider, pc.base_url.clone().unwrap_or_default());
        if self.inner.sched.lane(&lane).is_none() {
            let p = build_provider(&pc)?;
            self.inner.sched.add_lane(&lane, p, pc.concurrency.unwrap_or(4), pc.rpm);
        }
        Ok(lane)
    }

    /// Native tool calls for this model? A text-protocol lane (claude-code)
    /// never, even with `native_tools = true`, so its prompt always carries
    /// the tool list and the call format. Otherwise a `native_tools` setting
    /// decides, and other models are native until they turn out not to
    /// support tools.
    fn native_for(&self, spec: &ModelSpec) -> bool {
        let setting = self.inner.cfg.provider(&spec.provider).native_tools;
        let default = !self.inner.st.lock().native_off.contains(&spec.label());
        crate::llm::native_tools_for(&spec.provider, setting, default)
    }

    fn num_ctx_for(&self, spec: &ModelSpec) -> Option<u32> {
        let p = self.inner.cfg.provider(&spec.provider);
        p.num_ctx.or(if spec.provider == "ollama" { Some(16384) } else { None })
    }

    fn window_for(&self, spec: &ModelSpec) -> u64 {
        cost::context_window(&spec.provider, &spec.model, self.num_ctx_for(spec))
    }

    fn record_cost(&self, agent: &str, spec: &ModelSpec, resp: &ChatResponse) -> f64 {
        let p = self.inner.cfg.provider(&spec.provider);
        let over = p.price_in.zip(p.price_out);
        let (usd, total, budget) = {
            let mut st = self.inner.st.lock();
            // Plan lanes report what the call cost at list price (`total_cost_usd`).
            let reported = cost::plan_lane_model(&spec.provider, &spec.model).and_then(|_| resp.raw.as_ref()?.get("total_cost_usd")?.as_f64());
            let usd = st.ledger.record_reported(agent, &spec.provider, &spec.model, &resp.usage, over, reported);
            if agent == "lead" && resp.usage.prompt_tokens() > 0 {
                st.last_prompt_tokens = resp.usage.prompt_tokens() + resp.usage.output_tokens;
            }
            (usd, st.ledger.clone(), st.budget)
        };
        self.emit(SessionEvent::Cost { usd: total.usd(), budget_usd: budget, tokens: total.total.tokens(), last_call_usd: usd, model: spec.label() });
        usd
    }

    fn over_budget(&self) -> Option<String> {
        let st = self.inner.st.lock();
        match st.budget {
            Some(b) if st.ledger.usd() >= b => Some(format!("budget of ${b:.2} reached (spent ${:.4})", st.ledger.usd())),
            _ => None,
        }
    }

    /// One model call, streamed, cancellable.
    async fn chat(&self, spec: &ModelSpec, messages: Vec<Message>, tools: Vec<ToolSpec>, native: bool, max_tokens: u32, cancel: &Token, stream: bool) -> std::result::Result<ChatResponse, LlmError> {
        let lane = self.lane_for(spec).map_err(|e| LlmError::Provider(format!("{e:#}")))?;
        let req = ChatRequest {
            model: spec.model.clone(),
            messages,
            tools: if native { tools } else { vec![] },
            native_tools: native,
            temperature: if spec.provider == "anthropic" { None } else { Some(0.2) },
            seed: None,
            max_tokens,
            num_ctx: self.num_ctx_for(spec),
        };
        // A text-protocol lane writes its calls into the text even when the
        // session was told to use native calls: filter those deltas too.
        let text_calls = !native || crate::llm::text_tools_kind(&spec.provider);
        let filter = Mutex::new(markup::MarkupFilter::default());
        let me = self.clone();
        let on_delta = move |s: &str| {
            if !stream {
                return;
            }
            let vis = if text_calls { filter.lock().push(s) } else { s.to_string() };
            if !vis.is_empty() {
                me.emit(SessionEvent::Message { phase: "delta".into(), role: "assistant".into(), text: vis });
            }
        };
        tokio::select! {
            r = self.inner.sched.chat(&lane, &req, "lead", &self.inner.budget_state, &on_delta) => r,
            _ = cancel.cancelled() => Err(LlmError::Cancelled),
        }
    }

    fn max_tokens_for(&self, spec: &ModelSpec) -> u32 {
        if spec.is_local() {
            4096
        } else {
            16000
        }
    }

    // ----- workspace -----

    /// Re-read the repo from disk; unapplied edits are carried over by a
    /// three-way merge against what the user changed meanwhile.
    async fn refresh_base(&self) -> Result<Vec<String>> {
        let (old_project, old_ws) = {
            let st = self.inner.st.lock();
            (st.project.clone(), st.ws.clone())
        };
        // Capture what the edits were made against before the snapshot dir changes.
        let carried: Vec<(String, Option<Vec<u8>>, Option<Vec<u8>>)> =
            old_ws.changed().into_iter().map(|p| (p.clone(), old_ws.base.files.get(&p).and_then(|_| old_ws.base.read(&p).ok()), old_ws.read(&p).ok())).collect();
        let name = self.inner.repo.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "repo".into());
        let origin = crate::repo::capture_origin(&self.inner.repo);
        let base_dir = crate::repo::snapshot(&self.inner.repo, &self.inner.engine.instance_dir())?;
        let project = self.inner.engine.open_project(&base_dir, &name)?;
        project.base.set_origin(origin);
        if project.base.id == old_project.base.id {
            return Ok(vec![]);
        }
        let (e2, p2) = (self.inner.engine.clone(), project.clone());
        tokio::spawn(async move {
            let _ = e2.ensure_ready(&p2).await;
        });
        let mut ws = WorkspaceState::new(project.base.clone());
        let mut conflicts = Vec::new();
        for (p, base, theirs) in carried {
            let ours = ws.read(&p).ok();
            if ours == base {
                ws = match theirs {
                    Some(t) => ws.with_file(&p, t),
                    None => ws.with_deleted(&p),
                };
            } else if ours == theirs {
                continue;
            } else if let (Some(b), Some(o), Some(t)) = (&base, &ours, &theirs) {
                match diffy::merge(&String::from_utf8_lossy(b), &String::from_utf8_lossy(o), &String::from_utf8_lossy(t)) {
                    Ok(m) => ws = ws.with_file(&p, m.into_bytes()),
                    Err(_) => conflicts.push(p),
                }
            } else {
                conflicts.push(p);
            }
        }
        {
            let mut st = self.inner.st.lock();
            st.project = project;
            st.ws = ws;
        }
        if !conflicts.is_empty() {
            self.notice("warn", format!("your edits on disk conflict with unapplied session edits in {}; the session now has your version of those files", conflicts.join(", ")));
        }
        Ok(conflicts)
    }

    fn persist_pending(&self) {
        let ws = self.workspace();
        let mut files = BTreeMap::new();
        for p in ws.changed() {
            files.insert(p.clone(), ws.read(&p).ok().map(|b| String::from_utf8_lossy(&b).to_string()));
        }
        self.inner.store.append(&Entry::Pending { files });
    }

    /// Write the unapplied edits into the user's files. Refuses if a file
    /// changed on disk since the session read it.
    pub async fn apply(&self) -> Result<Vec<String>> {
        let _g = self.inner.turn_lock.try_lock().map_err(|_| anyhow!("a turn is running; apply when it ends"))?;
        self.apply_inner().await
    }

    async fn apply_inner(&self) -> Result<Vec<String>> {
        let ws = self.workspace();
        if ws.overlay.is_empty() {
            return Ok(vec![]);
        }
        let before: Vec<(String, Option<Vec<u8>>)> = ws.changed().into_iter().map(|p| (p.clone(), std::fs::read(self.inner.repo.join(&p)).ok())).collect();
        let files = crate::repo::apply_checked(&self.inner.repo, &ws)?;
        let record = Applied { files: before.into_iter().map(|(p, b)| (p.clone(), b, ws.read(&p).ok())).collect() };
        self.inner.st.lock().undo.push(record);
        self.refresh_base().await?;
        self.persist_pending();
        self.emit(SessionEvent::Applied { files: files.clone() });
        self.emit_status();
        Ok(files)
    }

    /// Undo the last apply, if the files are still as it left them.
    pub async fn undo(&self) -> Result<Vec<String>> {
        let _g = self.inner.turn_lock.try_lock().map_err(|_| anyhow!("a turn is running"))?;
        let rec = self.inner.st.lock().undo.pop().ok_or_else(|| anyhow!("nothing to undo"))?;
        let changed: Vec<&String> = rec.files.iter().filter(|(p, _, after)| std::fs::read(self.inner.repo.join(p)).ok() != *after).map(|(p, _, _)| p).collect();
        if !changed.is_empty() {
            let names = changed.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ");
            self.inner.st.lock().undo.push(rec);
            return Err(anyhow!("not undone: these files changed after the apply: {names}"));
        }
        let mut out = Vec::new();
        for (p, before, _) in &rec.files {
            let path = self.inner.repo.join(p);
            match before {
                Some(b) => std::fs::write(&path, b)?,
                None => {
                    let _ = std::fs::remove_file(&path);
                }
            }
            out.push(p.clone());
        }
        self.refresh_base().await?;
        self.emit_status();
        Ok(out)
    }

    /// Drop the unapplied edits.
    pub fn discard(&self) -> Vec<String> {
        let mut st = self.inner.st.lock();
        let files = st.ws.changed();
        st.ws = WorkspaceState::new(st.project.base.clone());
        drop(st);
        self.persist_pending();
        files
    }

    /// Run a check on the session workspace through the engine.
    pub async fn verify(&self, profile: Option<&str>) -> Result<CheckBrief> {
        let (project, ws) = {
            let st = self.inner.st.lock();
            (st.project.clone(), st.ws.clone())
        };
        let prof = profile.filter(|p| !p.is_empty()).unwrap_or(project.default_profile()).to_string();
        let r = self.inner.engine.check(&project, &ws, &prof, "session", Priority::Blocking, false).await?;
        let b = CheckBrief::from(&r, "session");
        self.emit(SessionEvent::Check { check: b.clone(), source: "user".into() });
        Ok(b)
    }

    // ----- conversation management -----

    /// Start over: empty conversation and todos; the workspace stays.
    pub fn clear(&self) {
        let mut st = self.inner.st.lock();
        st.messages.clear();
        st.todos.clear();
        st.turns.clear();
        st.last_prompt_tokens = 0;
        drop(st);
        self.inner.store.append(&Entry::Clear);
        self.emit(SessionEvent::Todo { items: vec![] });
        self.emit_status();
    }

    /// Go back to before user turn `msg_index` (from `turns()`): the
    /// conversation is cut there and unapplied edits return to that point.
    /// Edits already applied stay (use undo).
    pub fn rewind(&self, msg_index: usize) -> Result<String> {
        let mut st = self.inner.st.lock();
        if msg_index >= st.messages.len() {
            return Err(anyhow!("no such turn"));
        }
        let text = st.messages[msg_index].content.clone();
        st.messages.truncate(msg_index);
        if let Some(pos) = st.turns.iter().position(|t| t.msg_index == msg_index) {
            let mark = &st.turns[pos];
            if Arc::ptr_eq(&mark.ws.base, &st.ws.base) || mark.ws.base.id == st.ws.base.id {
                st.ws = mark.ws.clone();
            }
            st.turns.truncate(pos);
        }
        st.last_prompt_tokens = 0;
        drop(st);
        self.inner.store.append(&Entry::Rewind { to: msg_index });
        self.persist_pending();
        self.emit_status();
        Ok(text)
    }

    /// Summarize older turns into a digest now (also automatic near the window).
    pub async fn compact(&self, focus: Option<&str>) -> Result<(u64, u64)> {
        let _g = self.inner.turn_lock.try_lock().map_err(|_| anyhow!("a turn is running"))?;
        let spec = self.model("lead");
        self.compact_inner(&spec, focus, &Token::default()).await
    }

    async fn compact_inner(&self, spec: &ModelSpec, focus: Option<&str>, cancel: &Token) -> Result<(u64, u64)> {
        let (msgs, todos, pending) = {
            let st = self.inner.st.lock();
            (st.messages.clone(), st.todos.clone(), st.ws.changed())
        };
        let before = compact::approx_tokens(&msgs);
        let keep = 6;
        let cut = compact::cut_point(&msgs, keep);
        if cut == 0 {
            return Ok((before, before));
        }
        let mut old = msgs[..cut].to_vec();
        compact::shrink_tool_outputs(&mut old, 1500);
        let transcript = compact::render_transcript(&old, 4000);
        let mut ask = format!("Transcript to compress:\n\n{}", compact::head_tail(&transcript, 120_000));
        if let Some(f) = focus.filter(|f| !f.trim().is_empty()) {
            ask.push_str(&format!("\n\nThe user asks the summary to focus on: {f}"));
        }
        let req = vec![Message::system(compact::SUMMARY_PROMPT), Message::user(ask)];
        let digest = match self.chat(spec, req, vec![], true, 2000, cancel, false).await {
            Ok(r) if !r.text.trim().is_empty() => {
                self.record_cost("compactor", spec, &r);
                r.text.trim().to_string()
            }
            Ok(_) | Err(_) => compact::fallback_digest(&old),
        };
        let digest = format!("{digest}\n{}", compact::session_facts(&todos, &pending));
        let mut tail = msgs[cut..].to_vec();
        compact::shrink_tool_outputs(&mut tail, 8000);
        let new_msgs = compact::with_digest(&digest, tail.clone());
        let after = compact::approx_tokens(&new_msgs);
        {
            let mut st = self.inner.st.lock();
            // Messages added meanwhile (none: turns are serialized) stay after the tail.
            st.messages = new_msgs;
            st.last_prompt_tokens = 0;
            for t in st.turns.iter_mut() {
                t.msg_index = t.msg_index.saturating_sub(cut);
            }
        }
        self.inner.store.append(&Entry::Compact { kept: tail.len(), digest });
        self.notice("info", format!("compacted the conversation: ~{before} -> ~{after} tokens"));
        self.emit_status();
        Ok((before, after))
    }

    async fn maybe_compact(&self, spec: &ModelSpec, cancel: &Token) {
        let window = self.window_for(spec);
        let (used, n) = {
            let st = self.inner.st.lock();
            let est = compact::approx_tokens(&st.messages) + 3000;
            (st.last_prompt_tokens.max(est), st.messages.len())
        };
        if n > 8 && used as f64 > window as f64 * 0.8 {
            let _ = self.compact_inner(spec, None, cancel).await;
        }
    }

    fn knowledge_brief(&self, task: &str) -> String {
        self.inner.knowledge.brief(task, &[]).text
    }

    // ----- the turn -----

    /// Send a user message and run the lead until it answers. Events stream
    /// on `subscribe()` while it runs.
    pub async fn send(&self, text: &str) -> Result<TurnOutcome> {
        let _g = self.inner.turn_lock.lock().await;
        let cancel = Token::default();
        *self.inner.cancel.lock() = cancel.clone();
        self.inner.st.lock().turn_running = true;
        self.emit(SessionEvent::Turn { phase: "start".into(), text: text.to_string(), outcome: None, verdict: None });
        let r = self.turn(text, &cancel).await;
        self.inner.st.lock().turn_running = false;
        match &r {
            Ok(o) => {
                self.emit(SessionEvent::Turn { phase: "end".into(), text: o.text.clone(), outcome: Some(o.clone()), verdict: o.verdict.clone() });
                let ledger = self.inner.st.lock().ledger.clone();
                self.inner.store.append(&Entry::Cost { ledger });
            }
            Err(e) => {
                self.notice("error", format!("{e:#}"));
                let mut v = verdict::Verdict::error(format!("{e:#}"), verdict::EXIT_ERROR);
                v.model = self.model("lead").label();
                self.emit(SessionEvent::Turn { phase: "end".into(), text: String::new(), outcome: None, verdict: Some(Box::new(v)) });
            }
        }
        self.emit_status();
        r
    }

    fn push_msg(&self, m: Message) {
        self.inner.store.append(&Entry::Msg { m: m.clone() });
        self.inner.st.lock().messages.push(m);
    }

    async fn turn(&self, text: &str, cancel: &Token) -> Result<TurnOutcome> {
        if let Err(e) = self.refresh_base().await {
            self.notice("warn", format!("could not re-read the repo: {e:#}"));
        }
        let t_start = Instant::now();
        let (cost0, tally0) = {
            let mut st = self.inner.st.lock();
            st.lead_check = None;
            st.agent_runs.clear();
            (st.ledger.usd(), st.ledger.total.clone())
        };
        let (ws0, title_empty) = {
            let st = self.inner.st.lock();
            (st.ws.clone(), st.title.is_empty())
        };
        if title_empty {
            let t: String = text.lines().next().unwrap_or("").chars().take(80).collect();
            self.inner.st.lock().title = t.clone();
            self.inner.store.append(&Entry::Title { title: t });
        }
        let (content, attached) = context::expand_mentions(&ws0, text, 60_000);
        if !attached.is_empty() {
            self.notice("info", format!("attached {}", attached.join(", ")));
        }
        {
            let mut st = self.inner.st.lock();
            let idx = st.messages.len();
            st.turns.push(TurnMark { msg_index: idx, ws: ws0.clone() });
        }
        self.push_msg(Message::user(content));

        let max_steps = self.inner.cfg.session.max_steps.unwrap_or(60);
        let mut fixes_left = self.inner.cfg.session.fix_rounds.unwrap_or(2);
        let mut out = TurnOutcome::default();
        let mut nudges = 0;
        let mut steps = 0;
        let mut last_check: Option<CheckBrief> = None;
        let mut check_meta: Option<CheckMeta> = None;
        // At most one "no test has run: run your tests" round per turn. It
        // happens when fix rounds are on, and does not use one up.
        let mut asked_for_tests = false;
        let rounds_on = self.inner.cfg.session.fix_rounds.unwrap_or(2) > 0;
        // Every state the hand-back graded, for apply policy `best`.
        let mut graded: Vec<(throng_engine::tree::Hash, Option<Candidate>)> = Vec::new();
        let mut verify_note: Option<String> = None;
        let mut proof_turn = self.proof_turn();
        loop {
            if cancel.is_cancelled() {
                out.stopped = Some("interrupted".into());
                break;
            }
            if let Some(why) = self.over_budget() {
                self.notice("warn", format!("stopped: {why}. Raise it with /budget."));
                out.stopped = Some("budget".into());
                break;
            }
            if steps >= max_steps {
                self.notice("warn", format!("stopped after {max_steps} steps; say \"continue\" to go on"));
                out.stopped = Some("max steps".into());
                break;
            }
            steps += 1;
            let lead = self.model("lead");
            self.maybe_compact(&lead, cancel).await;
            let mode = self.mode();
            let native = self.native_for(&lead);
            let mcp_specs = self.inner.mcp.specs().await;
            let specs = tools::lead_specs_with(mode, mcp_specs);
            let system = {
                let st = self.inner.st.lock();
                let knowledge = self.knowledge_brief(text);
                let small = lead.is_local();
                context::system_prompt(&context::PromptInputs {
                    mode,
                    project: &st.project,
                    ws: &st.ws,
                    native_tools: native,
                    tools: &specs,
                    knowledge: &knowledge,
                    focus: text,
                    map_tokens: if small { 600 } else { 1500 },
                    small_model: small,
                })
            };
            let mut req_msgs = vec![Message::system(system)];
            req_msgs.extend(self.inner.st.lock().messages.iter().cloned());
            let resp = self.chat(&lead, req_msgs, specs.clone(), native, self.max_tokens_for(&lead), cancel, true).await;
            let resp = match resp {
                Ok(r) => r,
                Err(LlmError::Cancelled) => {
                    out.stopped = Some("interrupted".into());
                    break;
                }
                Err(e) => {
                    let msg = e.to_string();
                    let low = msg.to_ascii_lowercase();
                    if native && (low.contains("does not support tools") || low.contains("tool use is not supported") || low.contains("tools is not supported")) {
                        self.inner.st.lock().native_off.insert(lead.label());
                        self.notice("info", format!("{} has no native tool calling; using the text protocol", lead.label()));
                        steps -= 1;
                        continue;
                    }
                    self.notice("error", format!("model call failed: {msg}"));
                    out.stopped = Some(format!("error: {}", clip(&msg, 200)));
                    break;
                }
            };
            self.record_cost("lead", &lead, &resp);
            if native && !resp.tool_calls.is_empty() {
                self.inner.st.lock().native_ok.insert(lead.label());
            }
            let mut calls = if resp.tool_calls.is_empty() { parse_text_calls(&resp.text, steps * 10) } else { resp.tool_calls.clone() };
            calls.truncate(if native { 16 } else { 4 });
            // Calls written as text (a text-protocol lane, or a native model
            // that fell back to text) are not part of the message people read.
            let text_calls = !native || crate::llm::text_tools_kind(&lead.provider) || (resp.tool_calls.is_empty() && !calls.is_empty());
            let shown = if text_calls { visible_text(&resp.text) } else { resp.text.trim().to_string() };
            self.push_msg(Message::assistant(resp.text.clone(), if native { calls.clone() } else { vec![] }, resp.raw.clone()));
            if !shown.is_empty() {
                out.text = shown.clone();
                self.emit(SessionEvent::Message { phase: "final".into(), role: "assistant".into(), text: shown.clone() });
            }
            if calls.is_empty() {
                if nudges < 2 && looks_unfinished(&resp.text) && mode != Mode::Plan || (nudges < 2 && shown.is_empty()) {
                    nudges += 1;
                    let hint = if native {
                        "Continue: call the tool you need now, or give your final answer."
                    } else {
                        "Continue: write the <tool name=\"...\">{...}</tool> block for the tool you need now, or give your final answer."
                    };
                    self.push_msg(Message::user(format!("[throng] {hint}")));
                    continue;
                }
                // test_edits = "locked": edits to existing test files are discarded, like a non-writable path.
                let locked_out = if mode != Mode::Plan { self.discard_locked_tests() } else { vec![] };
                // Hand-back gate: unapplied edits must pass the engine check.
                if mode != Mode::Plan && !self.workspace().overlay.is_empty() {
                    let (project, ws) = {
                        let st = self.inner.st.lock();
                        (st.project.clone(), st.ws.clone())
                    };
                    match self.final_check(&project, &ws).await {
                        Ok((None, meta)) => {
                            // The check could not run and nothing stood in for it:
                            // the change is unchecked, never "failing".
                            if let Some(n) = &meta.note {
                                self.notice("warn", n.clone());
                            }
                            verify_note = meta.note.clone();
                            last_check = None;
                            graded.retain(|(id, _)| *id != ws.id());
                            graded.push((ws.id(), Some(Candidate { ws: ws.clone(), tier: Tier::Unchecked, check: None, meta: Some(meta.clone()), verify_note: meta.note.clone(), proof: None })));
                            // The repository has tests that could not run (the detected
                            // check's tool is missing, or the suite is too large): ask the
                            // lead once to run the tests that cover its change, which the
                            // next hand-back replays. The message names the runner to use.
                            // A repository with no check at all (`note` is None) keeps the
                            // old behavior.
                            if let (Some(why), false, true) = (meta.note.clone(), asked_for_tests, rounds_on && !cancel.is_cancelled() && self.over_budget().is_none()) {
                                asked_for_tests = true;
                                let why = why.split(". Set your test command").next().unwrap_or(&why).to_string();
                                let runner = self.test_runner_hint(&project);
                                self.push_msg(Message::user(no_test_round(&why, runner.as_deref(), native)));
                                check_meta = Some(meta);
                                continue;
                            }
                            check_meta = Some(meta);
                        }
                        Ok((Some(r), meta)) => {
                            check_meta = Some(meta.clone());
                            let replayed = meta.source == verdict::SOURCE_REPLAY;
                            let mut b = CheckBrief::from(&r, "session");
                            // A replay has no allowance for failures the untouched
                            // repository has too: every replayed command must pass.
                            let (mut good, mut note, mut detail) = if replayed { (r.ok, None, if r.ok { String::new() } else { r.summary.clone() }) } else { self.judge(&r).await };
                            let gate = self.inner.cfg.gate();
                            let primary_ok = good;
                            if !gate.iter().any(|g| g == "test" || g == project.default_profile()) {
                                // The main check is not part of the gate: it informs, it does not decide.
                                good = true;
                                detail.clear();
                            }
                            if good {
                                b.ok = true;
                            }
                            // Optional mutation gate: the tests must catch bugs in the changed lines.
                            let mut mutation_fail = false;
                            if let (true, true, Some(gate)) = (good, r.ok, self.inner.cfg.mutation_gate()) {
                                if let Ok(mr) = throng_engine::mutate::run(&self.inner.engine, &project, &ws, throng_engine::mutate::DEFAULT_MAX_MUTANTS, "session").await {
                                    if mr.killed + mr.survived > 0 {
                                        b.summary = format!("{} - {}", b.summary, mr.headline());
                                        if !mr.passes(gate) {
                                            good = false;
                                            b.ok = false;
                                            mutation_fail = true;
                                            detail = format!("{} is below mutation_gate {gate}; the tests do not catch these changes:\n{}", mr.headline(), mr.survivors_text(3));
                                        }
                                    }
                                }
                            }
                            // Test tampering: weakening tests is not a way to get to green.
                            let mut tamper_fail = false;
                            if good {
                                let policy = self.inner.cfg.test_edits();
                                let findings = self.tamper_findings(&project, &ws, policy).await;
                                if !findings.is_empty() {
                                    let text = throng_engine::tamper::summary(&findings);
                                    if policy.blocks() {
                                        good = false;
                                        b.ok = false;
                                        tamper_fail = true;
                                        detail = text;
                                    } else {
                                        note = Some(format!("{}; {text} (test_edits = allow)", note.take().unwrap_or_else(|| "verified".into())));
                                    }
                                }
                            }
                            // Gate profiles beyond the main check (secrets, clippy, semgrep, ...).
                            let mut gate_fail = false;
                            if good {
                                let (gok, gdetail) = self.run_gate_profiles(&project, &ws, &gate, primary_ok, &mut b).await;
                                if !gok {
                                    good = false;
                                    b.ok = false;
                                    gate_fail = true;
                                    detail = gdetail;
                                }
                            }
                            // The independent proof gate: the examiner's tests that
                            // failed on the untouched code must pass on the change.
                            let mut proof_fb: Option<String> = None;
                            if let Some(pt) = proof_turn.as_mut() {
                                pt.status = crate::proof::Status::NotRun;
                                if replayed {
                                    // The check is the agent's own test run: the proof tests run
                                    // under the first replayed command's runner with a template,
                                    // with their own narrow selection, never the agent's labels.
                                    // It stands in for a detected runner that could not start.
                                    // Fixed once the examiner has written tests for a runner.
                                    if pt.exam.is_none() && (pt.runner.is_none() || pt.from_replay || meta.unavailable.is_some()) {
                                        let base_state = WorkspaceState::new(project.base.clone());
                                        match crate::proof::runner_for_replay(self.repo(), &base_state, meta.replay.iter().map(|x| x.command.as_str())) {
                                            Some(rr) => {
                                                if pt.runner.as_ref() != Some(&rr) {
                                                    self.notice(
                                                        "info",
                                                        format!(
                                                            "proof: tests run under your agent's replayed test runner ({}: `{}`) with {} (never the replayed command's own interpreter), one proof file at a time",
                                                            rr.kind.as_str(),
                                                            rr.command,
                                                            rr.python.join(" ")
                                                        ),
                                                    );
                                                }
                                                pt.runner = Some(rr);
                                                pt.from_replay = true;
                                                pt.no_template = None;
                                            }
                                            None if pt.runner.is_none() => {
                                                let n = meta.replay.len();
                                                pt.no_template = Some(match meta.replay.iter().find(|x| crate::proof::replay_in_subfolder(&x.command)) {
                                                    Some(x) => format!("not run: proof tests run from the repository root, and the replayed command `{}` runs its tests from a subfolder", x.command),
                                                    None => format!("not run: the proof gate has no test template for the replayed command{} `{}`", if n == 1 { "" } else { "s" }, meta.command),
                                                });
                                            }
                                            None => {}
                                        }
                                    }
                                } else if pt.runner.is_none() {
                                    pt.runner = crate::proof::runner_for_profile(&project, &r.profile);
                                }
                                if good && self.mode() == Mode::Verified && pt.runner.is_some() {
                                    let goal = pt.goal.clone();
                                    if let (Some(tool), None, false) = (&meta.unavailable, &pt.exam, pt.from_replay) {
                                        // The proof tests need the runner the check is missing.
                                        let why = format!("not run: {tool} is not installed, so proof tests cannot run");
                                        pt.exam = Some(crate::proof::Exam {
                                            examiner_model: pt.examiner.label(),
                                            discarded: vec![crate::proof::Discarded { name: "examiner".into(), reason: why }],
                                            ..Default::default()
                                        });
                                    }
                                    self.proof_examine(pt, &goal, &project, cancel).await;
                                    if let Some(run) = self.proof_gate(pt, &project, &ws).await {
                                        let n = pt.exam.as_ref().map(|e| e.kept.len()).unwrap_or(0);
                                        if run.passed() {
                                            b.gates.push(throng_engine::gate::GateResult { profile: "proof".into(), ok: true, installed: true, summary: format!("{n} independent test(s) pass") });
                                            b.summary = format!("{} [proof: {n} independent test(s) pass]", b.summary);
                                            if self.inner.cfg.proof.keep_tests == Some(true) {
                                                self.keep_proof_tests(pt);
                                            }
                                        } else {
                                            good = false;
                                            b.ok = false;
                                            let names = run.failures.iter().map(|f| f.rsplit("::").next().unwrap_or(f)).collect::<Vec<_>>().join(", ");
                                            detail = format!("independent proof test(s) fail on the change: {names}");
                                            b.gates.push(throng_engine::gate::GateResult { profile: "proof".into(), ok: false, installed: true, summary: detail.clone() });
                                            b.summary = format!("{} [proof: FAIL {}/{n}]", b.summary, run.failures.len());
                                            proof_fb = pt.exam.as_ref().map(|e| crate::proof::feedback(&run, e));
                                        }
                                    }
                                }
                            }
                            if !locked_out.is_empty() {
                                let l = format!("test_edits = locked: discarded changes to {}", locked_out.join(", "));
                                note = Some(match note.take() {
                                    Some(n) => format!("{n}; {l}"),
                                    None => l,
                                });
                            }
                            if let Some(n) = &note {
                                b.summary = format!("{} - {n}", b.summary);
                            }
                            if !detail.is_empty() {
                                b.summary = format!("{} - not verified, {detail}", b.summary);
                            }
                            verify_note = if detail.is_empty() { note } else { Some(detail.clone()) };
                            self.emit(SessionEvent::Check { check: b.clone(), source: "final".into() });
                            self.inner.stats.lock().note(&lead, good);
                            last_check = Some(b.clone());
                            // Grade the state for apply policy `best`: never one whose
                            // checks show a test failing that passes on the untouched
                            // code, nor one that weakened tests or failed a gate.
                            // A change whose kept proof tests fail after it changed how
                            // they run (a runner file, sitecustomize.py, a stand-in for a
                            // proof file) is never written either.
                            let gamed = proof_fb.is_some()
                                && proof_turn.as_ref().is_some_and(|pt| matches!((&pt.runner, &pt.exam), (Some(runner), Some(exam)) if crate::proof::touches_protected(&ws, runner, exam)));
                            let regressed = tamper_fail || gate_fail || gamed || if replayed { replay_regressed(&meta.replay) } else { self.check_regressed(&r).await };
                            let proof_pass = proof_turn.as_ref().is_some_and(|pt| pt.status == crate::proof::Status::Pass && pt.exam.as_ref().is_some_and(|e| !e.kept.is_empty()));
                            let tier = if proof_pass {
                                Tier::ProofPass
                            } else if replayed && r.ok {
                                Tier::ReplayPass
                            } else if !replayed {
                                Tier::CheckHeld
                            } else {
                                Tier::Unchecked
                            };
                            let snapshot = proof_turn.as_ref().map(|pt| (pt.status, pt.last.clone()));
                            graded.retain(|(id, _)| *id != ws.id());
                            graded.push((
                                ws.id(),
                                (!regressed).then(|| Candidate { ws: ws.clone(), tier, check: last_check.clone(), meta: check_meta.clone(), verify_note: verify_note.clone(), proof: snapshot }),
                            ));
                            if !good && fixes_left > 0 && !cancel.is_cancelled() && self.over_budget().is_none() {
                                fixes_left -= 1;
                                self.note_lead_check(false);
                                let mut fb = if replayed {
                                    format!(
                                        "[throng] The verification engine replayed your own test command{} on your final changes and it FAILED: {}\n",
                                        if meta.replay.len() == 1 { "" } else { "s" },
                                        r.summary
                                    )
                                } else {
                                    format!("[throng] The verification engine ran `{}` on your changes and it FAILED: {}\n", r.profile, status_of(&r))
                                };
                                for u in b.units.iter().filter(|u| !u.ok).take(3) {
                                    fb.push_str(&format!("--- {} (exit {}) failing: {}\n{}\n", u.unit, u.exit_code, u.failing.join(", "), compact::head_tail(&u.output_tail, 3000)));
                                }
                                if let Some(p) = proof_fb {
                                    fb = p;
                                } else if gate_fail {
                                    fb = format!(
                                        "[throng] The tests pass but the verification gate failed: {detail}\nFix it (remove hardcoded secrets, read them from the environment instead) and run check."
                                    );
                                } else if tamper_fail {
                                    fb = format!(
                                        "[throng] The tests pass, but only because the tests were weakened: {detail}\nRestore the tests (new tests are fine) and fix the code instead, then run check."
                                    );
                                } else if mutation_fail {
                                    fb = format!("[throng] The tests pass but do not catch mutations of your changed lines: {detail}\nAdd or strengthen tests so these mutants fail, then run check.");
                                } else {
                                    if !detail.is_empty() {
                                        fb.push_str(&format!("Compared with the untouched repo: {detail}.\n"));
                                    }
                                    fb.push_str("Fix the code (not the tests, unless a test is wrong) and run check. If you cannot make it pass, say so plainly.");
                                }
                                self.push_msg(Message::user(fb));
                                continue;
                            }
                            self.note_lead_check(good);
                        }
                        Err(e) => {
                            self.notice("warn", format!("final check could not run: {e:#}"));
                            graded.retain(|(id, _)| *id != ws.id());
                            graded.push((ws.id(), Some(Candidate { ws: ws.clone(), tier: Tier::Unchecked, check: None, meta: None, verify_note: None, proof: None })));
                        }
                    }
                }
                break;
            }
            nudges = 0;
            let mut results: Vec<(String, String, String)> = Vec::new();
            let mut interrupted = false;
            for c in &calls {
                if interrupted || cancel.is_cancelled() {
                    interrupted = true;
                    results.push((c.id.clone(), c.name.clone(), "not run: the user interrupted".into()));
                    continue;
                }
                let t0 = Instant::now();
                let label = tools::label(&c.name, &c.args);
                self.emit(SessionEvent::Tool { phase: "start".into(), call_id: c.id.clone(), name: c.name.clone(), label: label.clone(), ok: None, output: String::new(), ms: 0 });
                let (ok, content) = self.call_tool(c, mode, cancel).await;
                let content = crate::redact::redact(&content).into_owned();
                if c.name == "check" {
                    self.note_lead_check(ok);
                }
                self.emit(SessionEvent::Tool {
                    phase: "end".into(),
                    call_id: c.id.clone(),
                    name: c.name.clone(),
                    label,
                    ok: Some(ok),
                    output: clip(&content, 2000),
                    ms: t0.elapsed().as_millis() as u64,
                });
                results.push((c.id.clone(), c.name.clone(), content));
            }
            for (cid, name, content) in results {
                let body = compact::head_tail(&content, 12_000);
                self.push_msg(if native { Message::tool(cid, body) } else { Message::tool(cid, format!("{name}: {body}")) });
            }
            self.emit_status();
            if interrupted {
                out.stopped = Some("interrupted".into());
                break;
            }
        }
        out.steps = steps;
        let mut ws = self.workspace();
        let mut stale = settle(&mut out, &ws0, &ws, last_check.as_ref(), &verify_note, proof_turn.as_ref());
        // Verified mode writes a verified change to the files. A change that
        // is not verified (the check's allowance for failures that were there
        // before shapes the fix rounds above, never this) is written only
        // under apply policy `best` (the default): the turn's best graded
        // attempt, never an empty one nor one whose checks show a test failing
        // that passes on the untouched code. Its verdict stays not verified
        // (exit 3) and says it was applied. Policy `verified`, an interrupted
        // or failed turn, or no such attempt: it stays pending (`/apply`,
        // `throng --resume <id>`).
        let mut applied_best: Option<Tier> = None;
        if self.mode() == Mode::Verified && !out.pending.is_empty() {
            let v = self.turn_verdict(&out, last_check.as_ref(), stale, &tally0, t_start.elapsed().as_millis() as u64, check_meta.as_ref(), true);
            if out.verified == Some(true) && v.outcome == verdict::Outcome::VerifiedChange {
                match self.apply_inner().await {
                    Ok(files) => out.applied = files,
                    Err(e) => self.notice("warn", format!("verified, but not applied: {e:#}")),
                }
                out.pending = self.pending();
            } else {
                let why = v.note.clone().unwrap_or_else(|| v.outcome.words().to_string());
                let halted = out.stopped.as_deref().is_some_and(|s| s == "interrupted" || s.starts_with("error"));
                let pick = if self.inner.cfg.apply_policy() == config::ApplyPolicy::Best && !halted { best_candidate(&graded) } else { None };
                match pick {
                    Some(c) => {
                        if c.ws.id() != ws.id() {
                            // A later edit did worse: the earlier attempt is the one written.
                            self.inner.st.lock().ws = c.ws.clone();
                            ws = c.ws.clone();
                            last_check = c.check.clone();
                            check_meta = c.meta.clone();
                            verify_note = c.verify_note.clone();
                            if let (Some(pt), Some((status, last))) = (proof_turn.as_mut(), c.proof.clone()) {
                                pt.status = status;
                                pt.last = last;
                            }
                            stale = settle(&mut out, &ws0, &ws, last_check.as_ref(), &verify_note, proof_turn.as_ref());
                            self.notice("info", format!("the last edits did worse than an earlier attempt of this turn; writing the earlier one ({})", c.tier.words()));
                        }
                        match self.apply_inner().await {
                            Ok(files) => {
                                self.notice("warn", format!("not verified ({why}); written to your files anyway as the turn's best attempt ({}). /undo takes it back", c.tier.words()));
                                out.applied = files;
                                applied_best = Some(c.tier);
                            }
                            Err(e) => self.notice("warn", format!("the best attempt was not applied: {e:#}")),
                        }
                        out.pending = self.pending();
                    }
                    None => self.notice("warn", format!("not applied ({why}): the change stays pending; /apply writes it anyway")),
                }
            }
        }
        self.persist_pending();
        out.cost_usd = self.inner.st.lock().ledger.usd() - cost0;
        let mut v = self.turn_verdict(&out, last_check.as_ref(), stale, &tally0, t_start.elapsed().as_millis() as u64, check_meta.as_ref(), false);
        v.applied = !out.applied.is_empty();
        if let (Some(tier), true) = (applied_best, v.outcome != verdict::Outcome::VerifiedChange) {
            let why = v.note.take().unwrap_or_else(|| v.outcome.words().to_string());
            v.note = Some(format!("{why}; {} ({})", verdict::NOTE_APPLIED_BEST, tier.words()));
        }
        // The legacy flag says what the verdict says: true only for a verified
        // change (a README edit beside failing tests is not one). Still null
        // when the turn changed nothing.
        if out.verified.is_some() || !v.files_changed.is_empty() {
            out.verified = Some(v.outcome == verdict::Outcome::VerifiedChange);
        }
        out.verdict = Some(Box::new(v));
        Ok(out)
    }

    /// The test runner to name when asking the lead to run its tests: the
    /// detected runner of a Python suite too large to run whole (Django's
    /// `tests/runtests.py`, SymPy's `bin/test`, pytest), which the lead runs on
    /// the tests that cover its change.
    fn test_runner_hint(&self, project: &Project) -> Option<String> {
        throng_engine::detect::large_suite(&project.base.root).map(|_| throng_engine::detect::python_runner(&project.base.root))
    }

    /// Does the main check show a test failing on the change that passes on
    /// the untouched code (or a build that broke)? Unknown when the untouched
    /// code's run did not run: then it counts as worse.
    async fn check_regressed(&self, r: &throng_engine::CheckResult) -> bool {
        if r.ok {
            return false;
        }
        let after = crate::agent::Grade::of(r);
        match self.baseline_for(&r.profile, Priority::Blocking).await {
            Some(base) if base.ran => !base.held_by(&after).0,
            _ => true,
        }
    }

    /// The verdict of a finished turn: outcome and exit code from what the
    /// turn changed and what the checks found, plus files, checks and cost.
    /// `as_if_applied`: the verdict the change would get once written to the
    /// files (verified mode asks it before applying).
    #[allow(clippy::too_many_arguments)]
    fn turn_verdict(
        &self,
        out: &TurnOutcome,
        final_check: Option<&CheckBrief>,
        final_stale: bool,
        tally0: &cost::Tally,
        duration_ms: u64,
        meta: Option<&CheckMeta>,
        as_if_applied: bool,
    ) -> verdict::Verdict {
        let (project, lead_check, spent) = {
            let st = self.inner.st.lock();
            (st.project.clone(), st.lead_check.clone(), st.ledger.total.since(tally0))
        };
        let lead = self.model("lead");
        let mut files: Vec<String> = out.changed.iter().chain(&out.applied).chain(&out.pending).cloned().collect();
        files.sort();
        files.dedup();
        let default = project.default_profile().to_string();
        let default_cmd = profile_command(&project, &default);
        // The lead's own `check` of a detected check whose runner could not start.
        let lead_unavailable = match (final_check, meta) {
            (None, None) if !project.is_configured(&default) => {
                lead_check.as_ref().and_then(|c| replay::unavailable_tool(&default_cmd, c.units.iter().filter(|u| !u.ok).map(|u| (u.exit_code, u.output_tail.as_str()))))
            }
            _ => None,
        };
        let unavailable_note = match meta {
            Some(m) if final_check.is_none() => m.note.clone(),
            _ => None,
        }
        .or_else(|| lead_unavailable.as_ref().map(|t| format!("the check `{default_cmd}` could not run: {t} is not installed. {}", verdict::CONFIGURE_HINT)));
        let replayed = final_check.is_some() && meta.is_some_and(|m| m.source == verdict::SOURCE_REPLAY);
        let applied = !out.applied.is_empty() || as_if_applied;
        let facts = verdict::TurnFacts {
            mode: self.mode(),
            error: out.stopped.as_deref().is_some_and(|s| s.starts_with("error")),
            files: files.clone(),
            // The checks decide first; whether the change is in the files comes after.
            applied: true,
            has_check: project.has_main_check() || replayed,
            final_check,
            final_stale,
            lead_check: lead_check.as_ref(),
            stopped: out.stopped.as_deref(),
            unavailable: unavailable_note.as_deref(),
        };
        let (mut outcome, mut note) = verdict::decide(&facts);
        // A replay of tests that are all new in the change (none ran on the
        // untouched repository) does not verify it alone: only kept
        // independent proof tests that pass do.
        if outcome == verdict::Outcome::VerifiedChange && replayed && !meta.is_some_and(|m| m.replay.iter().any(|r| r.base_tests)) {
            let proven = matches!(&out.proof, Some((crate::proof::Status::Pass, r)) if !r.kept.is_empty());
            if !proven {
                outcome = verdict::Outcome::UncheckedChange;
                note = Some(format!("{}. {}", verdict::NOTE_NEW_TESTS_ONLY, verdict::CONFIGURE_HINT));
            }
        }
        // Exit 0 means the change is in the files: one that stayed pending is not verified.
        if outcome == verdict::Outcome::VerifiedChange && !applied && facts.mode != Mode::Plan {
            outcome = verdict::Outcome::NotVerified;
            note = Some(if facts.mode == Mode::Ask { verdict::NOTE_ASK_PENDING } else { verdict::NOTE_NOT_APPLIED }.into());
        }
        if let (true, Some(m), Some(c)) = (replayed && outcome == verdict::Outcome::NotVerified && !final_stale, meta, final_check) {
            let failing: Vec<verdict::ReplayRun> = m.replay.iter().filter(|r| !r.candidate.passes()).cloned().collect();
            if !failing.is_empty() && c.units.iter().any(|u| !u.ok) {
                note = Some(replay::summary(false, &failing));
            }
        }
        // Test runs of the agent's that were never replayed (they set PATH,
        // PYTHONPATH, ...) counted for nothing: the note says so.
        if let (true, Some(why)) = (replayed, meta.and_then(|m| m.not_replayed.clone())) {
            note = Some(match note {
                Some(n) => format!("{n}; {why}"),
                None => why,
            });
        }
        let mut v = verdict::Verdict::new(outcome);
        if let Some(c) = final_check.or(lead_check.as_ref()) {
            let (command, source) = match meta {
                Some(m) if final_check.is_some() => (m.command.clone(), m.source),
                _ => (profile_command(&project, &c.profile), if project.is_configured(&c.profile) { verdict::SOURCE_CONFIGURED } else { verdict::SOURCE_DETECTED }),
            };
            v = v.with_check(c, &command);
            v.checks.source = source.into();
            if let (Some(m), true) = (meta, final_check.is_some()) {
                v.checks.replay = m.replay.clone();
                v.checks.unavailable = m.unavailable.clone();
            }
        }
        let missing = meta.and_then(|m| m.unavailable.clone()).filter(|_| final_check.is_none()).or(lead_unavailable);
        if let Some(tool) = missing {
            // No test ran: the detected check's runner could not start.
            let command = meta.map(|m| m.command.clone()).unwrap_or(default_cmd);
            v.checks = verdict::Checks { command, ran: false, source: verdict::SOURCE_DETECTED.into(), unavailable: Some(tool), ..Default::default() };
            v.gates.clear();
            v.evidence = "none".into();
        }
        if let Some(n) = note {
            v = v.with_note(n);
        }
        v.files_changed = files;
        v.cost = verdict::Cost::from_tally(&spent, cost::billed_to(&lead.provider));
        v.model = lead.label();
        v.duration_ms = duration_ms;
        if let Some((status, report)) = &out.proof {
            v = v.with_proof(*status, report.clone());
        }
        v
    }

    /// The hand-back check of `ws`: the repository's configured check, else the
    /// detected one. When the detected check cannot run (its tool or module is
    /// missing) or there is none, the lead's own test runs (passing or not)
    /// are replayed in the engine's build slot instead (`replay`). `(None,
    /// meta)`: nothing could run, and `meta.note` says why (None: no check).
    async fn final_check(&self, project: &Arc<Project>, ws: &WorkspaceState) -> Result<(Option<throng_engine::CheckResult>, CheckMeta)> {
        let profile = project.default_profile().to_string();
        let mut meta = CheckMeta { source: verdict::SOURCE_DETECTED, command: profile_command(project, &profile), ..Default::default() };
        if project.profile(&profile).is_some() {
            let r = self.inner.engine.check(project, ws, &profile, "session", Priority::Blocking, false).await?;
            if project.is_configured(&profile) {
                meta.source = verdict::SOURCE_CONFIGURED;
                return Ok((Some(r), meta));
            }
            match self.unavailable_tool(project, &r, &meta.command).await {
                None => return Ok((Some(r), meta)),
                Some(tool) => {
                    self.notice("warn", format!("the check `{}` could not run: {tool} is not installed", meta.command));
                    meta.unavailable = Some(tool);
                }
            }
        }
        // Python test runs replay under the interpreter the proof gate would
        // pick, never the agent's; runs that set a denied variable never replay.
        let agent_runs = self.inner.st.lock().agent_runs.clone();
        let (commands, not_replayed) = replay::plan(&agent_runs, self.repo(), &WorkspaceState::new(project.base.clone()));
        let not_replayed = (!not_replayed.is_empty()).then(|| not_replayed.join("; "));
        if commands.is_empty() {
            let none = match &not_replayed {
                Some(why) => format!("and {why}, with no other test command of the agent's to replay"),
                None => "and the agent ran no test command to replay".to_string(),
            };
            meta.note = match &meta.unavailable {
                Some(tool) => Some(format!("the check `{}` could not run: {tool} is not installed, {none}. {}", meta.command, verdict::CONFIGURE_HINT)),
                None => throng_engine::detect::large_suite(&project.base.root)
                    .map(|why| format!("{why}, {none}. {}", verdict::CONFIGURE_HINT))
                    .or_else(|| {
                        // Only lint, build or typecheck profiles: none of them is a test, and none stands in for one.
                        (!project.profiles.is_empty() && !project.has_main_check()).then(|| {
                            let names = project.profiles.iter().map(|p| p.name.as_str()).collect::<Vec<_>>().join(", ");
                            format!("the repository's checks ({names}) run no tests, {none}. {}", verdict::CONFIGURE_HINT)
                        })
                    })
                    .or_else(|| not_replayed.as_ref().map(|why| format!("{why}, and the agent ran no other test command to replay. {}", verdict::CONFIGURE_HINT))),
            };
            meta.not_replayed = not_replayed;
            return Ok((None, meta));
        }
        let n = commands.len();
        let shown: Vec<String> = commands.iter().map(|c| c.shown.clone()).collect();
        self.notice("info", format!("replaying your agent's test run{} on the change: {}", if n == 1 { "" } else { "s" }, shown.join("; ")));
        if let Some(why) = &not_replayed {
            self.notice("warn", format!("{why}; it does not count as evidence"));
        }
        let (r, runs) = replay::replay(&self.inner.engine, project, ws, &commands, "session").await;
        meta.source = verdict::SOURCE_REPLAY;
        meta.command = shown.join("; ");
        meta.replay = runs;
        meta.not_replayed = not_replayed;
        Ok((Some(r), meta))
    }

    /// The tool a detected check's runner needed and did not find, when the
    /// untouched repository's run of the same check is missing it too: a
    /// change that deletes a script the check runs is a failing change.
    async fn unavailable_tool(&self, project: &Arc<Project>, r: &throng_engine::CheckResult, command: &str) -> Option<String> {
        if r.ok {
            return None;
        }
        let tool = replay::unavailable_tool(command, r.units.iter().filter(|u| !u.ok).map(|u| (u.exit_code, u.output.as_str())))?;
        let base = WorkspaceState::new(project.base.clone());
        let b = self.inner.engine.check(project, &base, &r.profile, "session", Priority::Blocking, false).await.ok()?;
        replay::unavailable_tool(command, b.units.iter().filter(|u| !u.ok).map(|u| (u.exit_code, u.output.as_str()))).map(|_| tool)
    }

    /// The proof gate for a turn starting now, when it applies: on in the
    /// config, verified mode, and a check the gate has a template for (pytest,
    /// unittest, Django's tests/runtests.py, sympy's bin/test, cargo test).
    /// The runner comes from the project's main check now, or from the check
    /// the hand-back runs. The examiner is `[proof] examiner`, else one rung
    /// above the lead's model ([`crate::proof::default_examiner`]). Call it
    /// after the turn's request is in the messages: the goal is read now.
    fn proof_turn(&self) -> Option<ProofTurn> {
        if !self.inner.cfg.proof_enabled() || self.mode() != Mode::Verified {
            return None;
        }
        let runner = crate::proof::runner(&self.project());
        let examiner = self.inner.cfg.proof.examiner.as_deref().and_then(ModelSpec::parse).unwrap_or_else(|| crate::proof::default_examiner(&self.model("lead")));
        Some(ProofTurn { runner, from_replay: false, no_template: None, examiner, goal: self.proof_goal(), exam: None, last: None, status: crate::proof::Status::NotRun })
    }

    /// What the examiner tests: this turn's request, with the person's
    /// earlier requests in the session as context. Only their own words:
    /// never the lead's messages, tool output or throng's feedback.
    fn proof_goal(&self) -> String {
        let st = self.inner.st.lock();
        let asks: Vec<String> =
            st.messages.iter().filter(|m| m.role == Role::User && !m.content.starts_with("[throng") && !m.content.starts_with("[tool result")).map(|m| clip(m.content.trim(), 2000)).collect();
        let Some((now, earlier)) = asks.split_last() else { return String::new() };
        if earlier.is_empty() {
            return now.clone();
        }
        let ctx: Vec<String> = earlier.iter().rev().take(3).rev().map(|e| format!("- {e}")).collect();
        format!("{now}\n\n(Earlier requests in this session, for context:\n{})", ctx.join("\n") + ")")
    }

    /// Run the examiner and the keep rule once per turn. The examiner sees the
    /// goal, the untouched repository's map and its existing tests: never the
    /// session's workspace, diff or messages. Its cost goes in the ledger
    /// (agent "examiner"), so it counts in the turn's verdict and the budget.
    async fn proof_examine(&self, pt: &mut ProofTurn, goal: &str, project: &Arc<Project>, cancel: &Token) {
        if pt.exam.is_some() {
            return;
        }
        let Some(runner) = pt.runner.clone() else { return };
        let base = WorkspaceState::new(project.base.clone());
        let paths = crate::proof::proof_paths(&runner, &base, goal, self.inner.cfg.proof_tests());
        let mut exam = crate::proof::Exam { examiner_model: pt.examiner.label(), ..Default::default() };
        if let Some(why) = self.over_budget() {
            exam.discarded.push(crate::proof::Discarded { name: "examiner".into(), reason: format!("not run: {why}") });
            pt.exam = Some(exam);
            return;
        }
        self.notice("info", format!("proof: {} is writing {} acceptance test(s) from the goal", pt.examiner.label(), paths.len()));
        let msgs = crate::proof::examiner_messages(goal, &runner, &base, &paths);
        match self.chat(&pt.examiner, msgs, vec![], false, self.max_tokens_for(&pt.examiner), cancel, false).await {
            Ok(resp) => {
                self.record_cost("examiner", &pt.examiner, &resp);
                exam.requirements = crate::proof::parse_requirements(&resp.text);
                let (files, discarded) = crate::proof::parse_reply(&resp.text, &runner, &base, &paths);
                exam.files = files;
                exam.discarded = discarded;
                let (kept, d) = crate::proof::keep(&self.inner.engine, project, &base, &runner, &exam.files).await;
                exam.kept = kept;
                exam.discarded.extend(d);
            }
            Err(e) => exam.discarded.push(crate::proof::Discarded { name: "examiner".into(), reason: format!("the examiner call failed: {}", clip(&e.to_string(), 200)) }),
        }
        self.notice(
            "info",
            format!(
                "proof: kept {} test(s) that fail on the untouched code{}",
                exam.kept.len(),
                if exam.discarded.is_empty() { String::new() } else { format!("; discarded {}", exam.discarded.iter().map(|d| format!("{} ({})", d.name, d.reason)).collect::<Vec<_>>().join("; ")) }
            ),
        );
        pt.exam = Some(exam);
    }

    /// Run the kept tests on `ws`. None when no test was kept (status
    /// none_kept). A state already graded is not run again.
    async fn proof_gate(&self, pt: &mut ProofTurn, project: &Arc<Project>, ws: &WorkspaceState) -> Option<crate::proof::GateRun> {
        let exam = pt.exam.as_ref()?;
        let runner = pt.runner.as_ref()?;
        if exam.kept.is_empty() {
            pt.status = crate::proof::Status::NoneKept;
            return None;
        }
        let id = throng_engine::tree::hex(&ws.id());
        let run = match &pt.last {
            Some((sid, r)) if *sid == id => r.clone(),
            _ => {
                let r = crate::proof::gate(&self.inner.engine, project, ws, runner, exam).await;
                pt.last = Some((id, r.clone()));
                r
            }
        };
        pt.status = if run.passed() { crate::proof::Status::Pass } else { crate::proof::Status::Fail };
        Some(run)
    }

    /// `--keep-proof-tests`: put the kept proof tests into the change.
    fn keep_proof_tests(&self, pt: &ProofTurn) {
        let Some(exam) = &pt.exam else { return };
        let files = exam.kept_files();
        if files.is_empty() {
            return;
        }
        let mut st = self.inner.st.lock();
        for f in &files {
            st.ws = st.ws.with_file(&f.path, f.content.clone());
        }
        drop(st);
        self.notice("info", format!("proof: added {} to the change (keep_tests)", files.iter().map(|f| f.path.as_str()).collect::<Vec<_>>().join(", ")));
    }

    /// Locked policy: drop changes to existing test files from the session's
    /// workspace. Returns the paths discarded.
    fn discard_locked_tests(&self) -> Vec<String> {
        if self.inner.cfg.test_edits() != throng_engine::tamper::Policy::Locked {
            return vec![];
        }
        let mut st = self.inner.st.lock();
        let base = WorkspaceState::new(st.project.base.clone());
        let (ws, dropped) = throng_engine::tamper::lock_test_edits(&base, &st.ws);
        if dropped.is_empty() {
            return dropped;
        }
        st.ws = ws;
        drop(st);
        self.notice("warn", format!("test_edits = locked: discarded changes to {}", dropped.join(", ")));
        dropped
    }

    /// Test-tampering findings of `ws` against the untouched repo.
    async fn tamper_findings(&self, project: &Arc<Project>, ws: &WorkspaceState, policy: throng_engine::tamper::Policy) -> Vec<throng_engine::tamper::Finding> {
        let failing = self.baseline(Priority::Blocking).await.map(|g| g.failing).unwrap_or_default();
        let base = WorkspaceState::new(project.base.clone());
        throng_engine::tamper::check(&base, ws, &failing, policy)
    }

    fn strict_verify(&self) -> bool {
        self.inner.cfg.session.strict_verify.unwrap_or(false)
    }

    /// Grade of the untouched workspace the session's edits apply to: the
    /// current base, which moves when the repo changes on disk (refresh_base).
    /// A baseline pinned to the base at session start would judge edits
    /// against code that is no longer there. Results are content addressed,
    /// so asking again is a cache hit. None: the check could not run.
    async fn baseline(&self, priority: Priority) -> Option<crate::agent::Grade> {
        let project = self.inner.st.lock().project.clone();
        let p = project.default_profile().to_string();
        self.baseline_for(&p, priority).await
    }

    async fn baseline_for(&self, profile: &str, priority: Priority) -> Option<crate::agent::Grade> {
        let project = self.inner.st.lock().project.clone();
        let ws = WorkspaceState::new(project.base.clone());
        match self.inner.engine.check(&project, &ws, profile, "baseline", priority, false).await {
            Ok(r) => Some(crate::agent::Grade::of(&r)),
            Err(_) => None,
        }
    }

    /// Is this check result good enough to hand back? Judged against the
    /// baseline unless `strict_verify` is set. Returns (verified, note, newly-failing detail).
    async fn judge(&self, r: &throng_engine::CheckResult) -> (bool, Option<String>, String) {
        if r.ok {
            return (true, None, String::new());
        }
        if self.strict_verify() {
            return (false, None, String::new());
        }
        // A unit that failed without running any tests (build error, lint),
        // or that hit the time limit, is a real failure: a timeout is never
        // compared with the baseline as if it were a test outcome.
        if r.units.iter().any(|u| !u.ok && (u.counts.is_none() || r.timed_out.contains(&u.unit))) {
            return (false, None, String::new());
        }
        let after = crate::agent::Grade::of(r);
        let Some(base) = self.baseline_for(&r.profile, Priority::Blocking).await else { return (false, None, String::new()) };
        if !base.ran {
            return (false, None, String::new());
        }
        let (ok, detail) = base.held_by(&after);
        if ok {
            let n = after.failing.len();
            (true, Some(format!("verified ({n} pre-existing failure{} unchanged)", if n == 1 { "" } else { "s" })), String::new())
        } else {
            (false, None, detail)
        }
    }

    /// Run every gate profile except the main check (whose verdict is
    /// `primary_ok`), recording each result on `b`. Returns (all passed, detail).
    async fn run_gate_profiles(&self, project: &Arc<Project>, ws: &WorkspaceState, gate: &[String], primary_ok: bool, b: &mut CheckBrief) -> (bool, String) {
        let base = WorkspaceState::new(project.base.clone());
        let main = project.default_profile().to_string();
        let mut failed: Vec<String> = Vec::new();
        for g in gate {
            let res = if g == "test" || *g == main {
                throng_engine::gate::GateResult { profile: g.clone(), ok: primary_ok, installed: true, summary: String::new() }
            } else if throng_engine::gate::is_security(g) {
                throng_engine::gate::run_security(g, &base, ws).await
            } else if project.profile(g).is_some() {
                match self.inner.engine.check(project, ws, g, "session", Priority::Blocking, false).await {
                    Ok(r) => {
                        let (ok, _, detail) = self.judge(&r).await;
                        throng_engine::gate::GateResult { profile: g.clone(), ok, installed: true, summary: if ok { r.summary.clone() } else { format!("{} {detail}", r.summary) } }
                    }
                    Err(e) => throng_engine::gate::GateResult { profile: g.clone(), ok: false, installed: true, summary: e.to_string() },
                }
            } else {
                throng_engine::gate::GateResult { profile: g.clone(), ok: false, installed: true, summary: format!("unknown gate profile '{g}'") }
            };
            if !throng_engine::gate::passes(&res) {
                failed.push(if res.installed { format!("{} failed: {}", res.profile, res.summary) } else { format!("{} not installed ({})", res.profile, res.summary) });
            }
            b.gates.push(res);
        }
        if !b.gates.is_empty() {
            b.summary = format!("{} [gate: {}]", b.summary, b.gates.iter().map(|g| g.line()).collect::<Vec<_>>().join(", "));
        }
        (failed.is_empty(), failed.join("; "))
    }

    fn note_lead_check(&self, ok: bool) {
        let up = self.inner.st.lock().router.note_lead_check(ok);
        if let Some(m) = up {
            self.notice("info", format!("two failed verifications in a row: escalating the lead to {m}"));
        }
    }

    fn ctx(&self, project: Arc<Project>, ws: WorkspaceState) -> ToolCtx {
        let me = self.clone();
        ToolCtx {
            agent: "lead".into(),
            state: Mutex::new(ws),
            project,
            engine: self.inner.engine.clone(),
            guard: self.inner.guard.clone(),
            bus: self.inner.bus.clone(),
            emit: Arc::new(move |e| {
                if let SwarmEvent::Check { check, .. } = e {
                    me.inner.st.lock().lead_check = Some(check.clone());
                    me.emit(SessionEvent::Check { check, source: "lead".into() });
                }
            }),
            notes: Default::default(),
            speculate: true,
            requests: Some(self.inner.requests.clone()),
            last_check: Default::default(),
            scope: vec![],
            writable: vec![],
            target: None,
        }
    }

    /// Run one tool call for the lead: (ok, text for the model).
    async fn call_tool(&self, c: &ToolCall, mode: Mode, cancel: &Token) -> (bool, String) {
        let a = &c.args;
        let s = |k: &str| a.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
        if let Some(raw) = a.get("_malformed").and_then(|v| v.as_str()) {
            return (false, format!("Your arguments for {} were not valid JSON, so nothing ran. Escape every \" inside a string value as \\\". You sent: {}", c.name, clip(raw, 300)));
        }
        if mode == Mode::Plan && tools::WRITE_TOOLS.contains(&c.name.as_str()) {
            return (false, "Plan mode is read-only: no edits, commits or swarms. Write the plan as your answer instead.".into());
        }
        match c.name.as_str() {
            "edit_file" => {
                // Small models paste read_file's "  12 | " gutter into `old`/`new`.
                let old = s("old");
                let ws = self.workspace();
                let cur = ws.read(&crate::tools::norm_path(&s("path"))).map(|b| String::from_utf8_lossy(&b).to_string()).unwrap_or_default();
                if !old.is_empty() && !cur.contains(&old) && has_gutter(&old) {
                    let mut fixed = c.clone();
                    fixed.args["old"] = json!(strip_gutter(&old));
                    if has_gutter(&s("new")) {
                        fixed.args["new"] = json!(strip_gutter(&s("new")));
                    }
                    return self.file_tool(&fixed).await;
                }
                self.file_tool(c).await
            }
            "list_files" | "read_file" | "search" | "write_file" | "check" => self.file_tool(c).await,
            "run" => {
                let cmd = s("command");
                let safe = permission::is_safe(&cmd, &self.inner.cfg.session.safe_commands);
                if mode == Mode::Plan && !safe {
                    return (false, format!("Plan mode is read-only: `{cmd}` is not on the read-only list. Describe it in the plan instead."));
                }
                if mode == Mode::Ask && !safe && !cmd.trim().is_empty() {
                    let key = permission::always_key(&cmd);
                    if !self.permit("run", &cmd, &key, cancel).await {
                        return (false, format!("The user declined to run `{cmd}`. Do not retry it; do the task another way or ask the user why."));
                    }
                }
                let before = self.workspace();
                let r = self.file_tool(c).await;
                if let Some(run) = replay::record(&cmd, &r.1) {
                    if let Some(why) = &run.refused {
                        self.notice("warn", format!("your agent's test run `{}` will not be replayed to verify the change: {why}", run.command));
                    }
                    self.inner.st.lock().agent_runs.push(run);
                }
                if mode == Mode::Plan {
                    self.inner.st.lock().ws = before;
                }
                r
            }
            "repo_map" => {
                if crate::tools::specs().iter().any(|t| t.name == "repo_map") {
                    return self.file_tool(c).await;
                }
                let n = a.get("max_tokens").and_then(|v| v.as_u64()).unwrap_or(1500) as usize;
                (true, context::repo_map_text(&self.workspace(), &s("focus"), n.clamp(200, 8000)))
            }
            "find_code" => {
                let q = s("query");
                let g = s("glob");
                (true, context::find_code(&self.workspace(), &q, if g.is_empty() { None } else { Some(&g) }, 8))
            }
            name if crate::mcp_client::is_mcp_tool(name) => {
                if mode == Mode::Plan {
                    return (false, "Plan mode is read-only: MCP tools are not available. Describe the step in the plan instead.".into());
                }
                if mode == Mode::Ask && !self.permit("mcp", &format!("{} {}", name, clip(&a.to_string(), 300)), name, cancel).await {
                    return (false, format!("The user declined to call {name}. Do not retry it; do the task another way or ask the user why."));
                }
                self.inner.mcp.call(name, a.clone()).await
            }
            "todo" => self.tool_todo(a),
            "ask_user" => self.tool_ask(a, cancel).await,
            "swarm" => match self.run_swarm_inner(&s("goal"), &s("pattern"), a.get("agents").and_then(|v| v.as_u64()).map(|n| n as usize), a.get("items"), cancel).await {
                Ok(t) => t,
                Err(e) => (false, format!("swarm failed to run: {e:#}")),
            },
            "git_status" | "git_diff" | "git_log" | "git_commit" | "git_branch" | "git_pr" => self.git_tool(c, mode, cancel).await,
            other => (false, format!("unknown tool '{other}'. Available: {}", tools::lead_specs(mode).iter().map(|t| t.name.clone()).collect::<Vec<_>>().join(", "))),
        }
    }

    async fn file_tool(&self, c: &ToolCall) -> (bool, String) {
        let (project, ws) = {
            let st = self.inner.st.lock();
            (st.project.clone(), st.ws.clone())
        };
        let ctx = self.ctx(project, ws.clone());
        let out = ctx.execute(c).await;
        let after = ctx.state();
        if after.id() != ws.id() {
            for p in crate::swarm::changed_between(&ws, &after) {
                let old = ws.read(&p).map(|b| String::from_utf8_lossy(&b).to_string()).unwrap_or_default();
                let new = after.read(&p).map(|b| String::from_utf8_lossy(&b).to_string()).unwrap_or_default();
                let (d, added, removed) = unified_diff(&p, &old, &new);
                self.emit(SessionEvent::Diff { path: p, diff: d, added, removed, source: "lead".into() });
            }
            self.inner.st.lock().ws = after;
        }
        (out.ok, out.content)
    }

    fn tool_todo(&self, a: &Value) -> (bool, String) {
        let Some(items) = a.get("items").and_then(|v| v.as_array()) else { return (false, "items must be an array of {text, status}".into()) };
        let todos: Vec<Todo> = items
            .iter()
            .filter_map(|i| {
                let text = i.get("text").or(i.get("content")).or(i.get("title")).and_then(|v| v.as_str())?.trim().to_string();
                let status = match i.get("status").and_then(|v| v.as_str()).unwrap_or("pending").to_ascii_lowercase().as_str() {
                    "done" | "completed" | "complete" | "x" => "done",
                    "in_progress" | "in-progress" | "doing" | "active" => "in_progress",
                    _ => "pending",
                };
                (!text.is_empty()).then(|| Todo { text, status: status.into() })
            })
            .collect();
        self.inner.st.lock().todos = todos.clone();
        self.inner.store.append(&Entry::Todo { items: todos.clone() });
        self.emit(SessionEvent::Todo { items: todos.clone() });
        let list: String = todos.iter().map(|t| format!("[{}] {}\n", t.mark(), t.text)).collect();
        (true, format!("todo list updated:\n{list}"))
    }

    async fn tool_ask(&self, a: &Value, cancel: &Token) -> (bool, String) {
        let q = a.get("question").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let options: Vec<String> = a.get("options").and_then(|v| v.as_array()).map(|v| v.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default();
        if q.trim().is_empty() {
            return (false, "question is required".into());
        }
        if !self.inner.interactive {
            return (true, "No user is available in this run. Choose the safest reasonable option yourself, say which one you chose, and continue.".into());
        }
        let id = self.next_id("q");
        match self.wait_answer(id.clone(), SessionEvent::Question { id, question: q, options }, cancel).await {
            Some(ans) if !ans.trim().is_empty() => (true, format!("The user answered: {ans}")),
            _ => (true, "The user did not answer. Choose the safest reasonable option, say which, and continue.".into()),
        }
    }

    async fn git_tool(&self, c: &ToolCall, mode: Mode, cancel: &Token) -> (bool, String) {
        let a = &c.args;
        let s = |k: &str| a.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
        let repo = self.inner.repo.clone();
        if !repo.join(".git").exists() {
            return (false, "this folder is not a git repository".into());
        }
        let pending = self.pending();
        let pending_note = if pending.is_empty() { String::new() } else { format!("\nSession edits not yet applied to disk: {}", pending.join(", ")) };
        let git = |args: &[&str]| crate::repo::git(&repo, args).map_err(|e| format!("{e:#}"));
        match c.name.as_str() {
            "git_status" => match git(&["status", "--short", "--branch"]) {
                Ok(o) => (true, format!("{}{pending_note}", if o.trim().is_empty() { "clean".to_string() } else { o })),
                Err(e) => (false, e),
            },
            "git_diff" => {
                let mut args = vec!["diff"];
                if a.get("staged").and_then(|v| v.as_bool()).unwrap_or(false) {
                    args.push("--staged");
                }
                let p = s("path");
                if !p.is_empty() {
                    args.push("--");
                    args.push(&p);
                }
                match git(&args) {
                    Ok(o) => {
                        let mut t = compact::head_tail(&o, 12_000);
                        if !pending.is_empty() {
                            t.push_str(&format!("\n\nUnapplied session edits:\n{}", compact::head_tail(&self.pending_diff(), 8000)));
                        }
                        (true, if t.trim().is_empty() { "no changes".into() } else { t })
                    }
                    Err(e) => (false, e),
                }
            }
            "git_log" => {
                let n = format!("-n{}", a.get("n").and_then(|v| v.as_u64()).unwrap_or(15).min(100));
                match git(&["log", "--oneline", &n]) {
                    Ok(o) => (true, o),
                    Err(e) => (false, e),
                }
            }
            "git_commit" => {
                let msg = s("message");
                if msg.trim().is_empty() {
                    return (false, "message is required".into());
                }
                if !pending.is_empty() {
                    return (
                        false,
                        format!("The session has unapplied edits ({}). They must be applied before a commit: the user applies them (ask mode) or they apply when verified.", pending.join(", ")),
                    );
                }
                if mode == Mode::Ask && !self.permit("git commit", &msg, "git commit", cancel).await {
                    return (false, "The user declined the commit.".into());
                }
                if let Err(e) = git(&["add", "-A"]) {
                    return (false, e);
                }
                match git(&["commit", "-q", "-m", &msg]) {
                    Ok(_) => (true, git(&["log", "--oneline", "-n1"]).unwrap_or_default()),
                    Err(e) => (false, e),
                }
            }
            "git_branch" => {
                let name = s("name");
                if name.trim().is_empty() || name.contains(char::is_whitespace) {
                    return (false, "a branch name without spaces is required".into());
                }
                if mode == Mode::Ask && !self.permit("git branch", &name, "git branch", cancel).await {
                    return (false, "The user declined the branch.".into());
                }
                match git(&["switch", "-c", &name]) {
                    Ok(_) => (true, format!("on new branch {name}")),
                    Err(e) => (false, e),
                }
            }
            "git_pr" => {
                if !self.inner.cfg.session.allow_git_push.unwrap_or(false) {
                    return (false, "Pushing is off. The user can enable it with allow_git_push = true under [session] in .throng/config.toml.".into());
                }
                let title = s("title");
                let body = s("body");
                if !self.permit("git push + pull request", &title, &format!("pr {title}"), cancel).await {
                    return (false, "The user declined the pull request.".into());
                }
                let run = |prog: &str, args: &[&str]| -> Result<String, String> {
                    let o = std::process::Command::new(prog).args(args).current_dir(&repo).output().map_err(|e| format!("{prog}: {e}"))?;
                    let txt = format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
                    if o.status.success() {
                        Ok(txt)
                    } else {
                        Err(txt)
                    }
                };
                if let Err(e) = run("git", &["push", "-u", "origin", "HEAD"]) {
                    return (false, format!("git push failed: {e}"));
                }
                match run("gh", &["pr", "create", "--title", &title, "--body", if body.is_empty() { &title } else { &body }]) {
                    Ok(o) => (true, o),
                    Err(e) => (false, format!("gh pr create failed: {e}")),
                }
            }
            _ => (false, "unknown git tool".into()),
        }
    }

    // ----- swarms -----

    /// Run a swarm on the session workspace and merge its verified result
    /// into it (the `/swarm` command; the lead's swarm tool does the same).
    pub async fn run_swarm(&self, goal: &str, pattern: &str, agents: Option<usize>, items: Vec<String>) -> Result<(bool, String)> {
        let _g = self.inner.turn_lock.try_lock().map_err(|_| anyhow!("a turn is running"))?;
        let cancel = Token::default();
        *self.inner.cancel.lock() = cancel.clone();
        self.inner.st.lock().turn_running = true;
        let items = if items.is_empty() { None } else { Some(json!(items)) };
        let r = self.run_swarm_inner(goal, pattern, agents, items.as_ref(), &cancel).await;
        self.inner.st.lock().turn_running = false;
        self.persist_pending();
        self.emit_status();
        r
    }

    async fn run_swarm_inner(&self, goal: &str, pattern: &str, agents: Option<usize>, items: Option<&Value>, cancel: &Token) -> Result<(bool, String)> {
        if goal.trim().is_empty() {
            return Ok((false, "goal is required".into()));
        }
        let pattern: Pattern = if pattern.trim().is_empty() { Pattern::FanOut } else { pattern.parse()? };
        if !matches!(pattern, Pattern::FanOut | Pattern::Map | Pattern::Target | Pattern::Pipeline | Pattern::Solve) {
            return Ok((false, "pattern must be fanout, map, target or solve".into()));
        }
        let items: Vec<String> = items.and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default();
        let default_agents = self.inner.cfg.session.swarm_agents.unwrap_or(3);
        let n = agents.unwrap_or(if pattern == Pattern::Map && !items.is_empty() { items.len().min(default_agents.max(1)) } else { default_agents }).clamp(1, 32);
        let worker = self.model("worker");
        let pc = self.inner.cfg.provider_config(&worker);
        let mut spec = SwarmSpec::new(self.inner.repo.clone(), goal, pattern, n, pc);
        spec.item_list = items;
        if let Some(e) = self.inner.cfg.session.escalation.as_deref().and_then(|e| e.parse().ok()) {
            spec.escalation = e;
        }
        // Planner/reviewer models configured differently from the worker get their own lane.
        for (role, slot) in [("planner", &mut spec.planner), ("reviewer", &mut spec.reviewer)] {
            let m = self.model(role);
            if m != worker {
                *slot = Some(self.inner.cfg.provider_config(&m));
            }
        }
        spec.stream_tokens = false;
        spec.max_steps = self.inner.cfg.session.worker_steps.unwrap_or(30);
        spec.guard = GuardPolicy { allow_network: self.inner.cfg.session.allow_network.unwrap_or(false), ..GuardPolicy::default() };
        spec.num_ctx = self.num_ctx_for(&worker);
        // Workers use native tool calls when the config says so, or when this
        // session has already seen the model make them (local models included).
        spec.native_tools = self.inner.cfg.provider(&worker.provider).native_tools.or_else(|| self.inner.st.lock().native_ok.contains(&worker.label()).then_some(true));
        if pattern == Pattern::Target {
            spec.max_rounds = 3;
        }
        {
            let st = self.inner.st.lock();
            if let Some(b) = st.budget {
                spec.budget.max_cost_usd = Some((b - st.ledger.usd()).max(0.0001));
            }
        }
        let (project, start) = {
            let st = self.inner.st.lock();
            (st.project.clone(), st.ws.clone())
        };
        let swarm = Swarm::prepare(spec, self.inner.engine.clone(), self.inner.sched.clone()).await?;
        swarm.start_from(project, start.clone());
        *self.inner.active_swarm.lock() = Some(swarm.clone());
        let sid = swarm.id.clone();
        let mut rx = swarm.subscribe();
        let me = self.clone();
        let sid2 = sid.clone();
        let fwd = tokio::spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(SwarmEvent::Token { .. }) => {}
                    Ok(e) => {
                        let done = matches!(e, SwarmEvent::SwarmDone { .. });
                        me.emit(SessionEvent::Swarm { swarm: sid2.clone(), event: e });
                        if done {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(_) => break,
                }
            }
        });
        let sw2 = swarm.clone();
        let c2 = cancel.clone();
        let stopper = tokio::spawn(async move {
            c2.cancelled().await;
            sw2.stop();
        });
        let result = swarm.run().await;
        stopper.abort();
        let _ = tokio::time::timeout(std::time::Duration::from_secs(2), fwd).await;
        *self.inner.active_swarm.lock() = None;
        *self.inner.last_swarm.lock() = Some(swarm.clone());
        let result = result?;
        self.inner.st.lock().ledger.record_external(&format!("swarm {sid}"), &worker.label(), result.tokens, result.cost_usd);
        let snap = swarm.snapshot.lock().clone();
        let outcomes: Vec<String> = snap
            .agents
            .iter()
            .filter(|a| a.role == "worker" || a.role == "reviewer")
            .map(|a| format!("- {} {:?}: {}", a.id, a.state, clip(if a.summary.is_empty() { &a.detail } else { &a.summary }, 200)))
            .collect();
        let good = result.status == "verified" || result.status == "progress";
        self.inner.stats.lock().note(&worker, good);
        let final_state = swarm.final_state.lock().clone();
        let mut report = format!(
            "swarm {sid} ({} agents, pattern {:?}): {}. {} of {} agents verified. {}\n",
            result.agents,
            pattern,
            result.status,
            result.verified_agents,
            result.agents,
            result.verified.as_ref().map(|v| format!("Engine: {}", v.summary)).unwrap_or_default()
        );
        report.push_str(&outcomes.join("\n"));
        match (good, final_state) {
            (true, Some(fs)) => {
                let now = self.workspace();
                match crate::swarm::merge_into(&now, &start, &fs) {
                    Ok(merged) => {
                        let files = crate::swarm::changed_between(&now, &merged);
                        for p in &files {
                            let old = now.read(p).map(|b| String::from_utf8_lossy(&b).to_string()).unwrap_or_default();
                            let new = merged.read(p).map(|b| String::from_utf8_lossy(&b).to_string()).unwrap_or_default();
                            let (d, added, removed) = unified_diff(p, &old, &new);
                            self.emit(SessionEvent::Diff { path: p.clone(), diff: d.clone(), added, removed, source: format!("swarm {sid}") });
                        }
                        let patch: String = files
                            .iter()
                            .map(|p| {
                                let old = now.read(p).map(|b| String::from_utf8_lossy(&b).to_string()).unwrap_or_default();
                                let new = merged.read(p).map(|b| String::from_utf8_lossy(&b).to_string()).unwrap_or_default();
                                unified_diff(p, &old, &new).0
                            })
                            .collect();
                        self.inner.st.lock().ws = merged;
                        report.push_str(&format!("\nThe verified change is merged into your workspace ({} file(s)):\n{}", files.len(), compact::head_tail(&patch, 6000)));
                        Ok((true, report))
                    }
                    Err(e) => {
                        report.push_str(&format!("\nThe verified change could not merge into your workspace: {e}"));
                        Ok((false, report))
                    }
                }
            }
            _ => {
                report.push_str("\nNothing was merged: no verified change.");
                if cancel.is_cancelled() {
                    report.push_str(" (stopped by the user)");
                }
                Ok((false, report))
            }
        }
    }

    /// A finished swarm's agents (for /agents).
    pub fn last_swarm_agents(&self) -> Vec<crate::swarm::AgentRow> {
        let active = self.inner.active_swarm.lock().clone();
        active.or_else(|| self.inner.last_swarm.lock().clone()).map(|s| s.snapshot.lock().agents.clone()).unwrap_or_default()
    }

    /// `/init`: the prompt that has the lead write `.throng/instructions.md`.
    pub fn init_prompt(&self) -> String {
        let ws = self.workspace();
        let project = self.project();
        let langs = context::languages(&ws);
        let existing: Vec<&str> = context::INSTRUCTION_FILES.iter().copied().filter(|f| ws.exists(f)).collect();
        format!(
            "Scan this repository and write `.throng/instructions.md`: the instructions every future session and swarm agent gets. Keep it under 60 lines, specific to this repo: what the project is (one line), how to build, test and lint (exact commands; the engine's check profiles are: {}), the layout (which directories hold what), conventions the code follows (naming, error handling, test style), and traps to avoid. Read the README, the build files and a few core source files first. Languages: {}. {}Write the file with write_file, then answer with a 3-line summary.",
            project.profiles.iter().map(|p| p.name.as_str()).collect::<Vec<_>>().join(", "),
            langs.iter().take(5).map(|(l, n)| format!("{l} ({n} files)")).collect::<Vec<_>>().join(", "),
            if existing.is_empty() { String::new() } else { format!("Existing instruction files to reconcile with (do not contradict them): {}. ", existing.join(", ")) }
        )
    }

    /// Recent sessions on a repo, newest first.
    pub fn list(data_dir: &Path, repo: Option<&Path>) -> Vec<store::SessionMeta> {
        store::list(data_dir, repo)
    }

    pub fn running_agents(&self) -> Vec<(String, AgentState, String)> {
        self.last_swarm_agents().into_iter().map(|a| (a.id, a.state, if a.last_tool.is_empty() { a.detail } else { a.last_tool })).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cand(ws: &WorkspaceState, tier: Tier) -> Candidate {
        Candidate { ws: ws.clone(), tier, check: None, meta: None, verify_note: None, proof: None }
    }

    /// Apply policy `best` writes the strongest graded state, the earliest on
    /// a tie, each state with its latest grade; a state graded as worse than
    /// the untouched code is never picked.
    #[test]
    fn the_best_attempt_is_the_strongest_earliest_and_never_a_regression() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("a.py"), "x = 1\n").unwrap();
        let base = WorkspaceState::new(throng_engine::tree::BaseTree::index(d.path(), &throng_engine::tree::HashMemo::default()).unwrap());
        let (a, b, c) = (base.with_file("a.py", b"x = 2\n".to_vec()), base.with_file("a.py", b"x = 3\n".to_vec()), base.with_file("a.py", b"x = 4\n".to_vec()));
        let id = |w: &WorkspaceState| w.id();
        assert!(best_candidate(&[]).is_none());
        // Stronger evidence wins, whatever the order.
        let g = vec![(id(&a), Some(cand(&a, Tier::Unchecked))), (id(&b), Some(cand(&b, Tier::ReplayPass))), (id(&c), Some(cand(&c, Tier::CheckHeld)))];
        assert_eq!(best_candidate(&g).map(|x| x.ws.id()), Some(id(&b)));
        // A tie keeps the earlier attempt.
        let g = vec![(id(&a), Some(cand(&a, Tier::ReplayPass))), (id(&b), Some(cand(&b, Tier::ReplayPass)))];
        assert_eq!(best_candidate(&g).map(|x| x.ws.id()), Some(id(&a)));
        // A regression is never a candidate, even the only one.
        let g = vec![(id(&a), None)];
        assert!(best_candidate(&g).is_none());
        let g = vec![(id(&a), Some(cand(&a, Tier::Unchecked))), (id(&b), None)];
        assert_eq!(best_candidate(&g).map(|x| x.ws.id()), Some(id(&a)));
        assert!(Tier::ProofPass > Tier::ReplayPass && Tier::ReplayPass > Tier::CheckHeld && Tier::CheckHeld > Tier::Unchecked);
    }

    /// A replayed command is worse on the change when it passed on the
    /// untouched code and fails now, or more of its tests fail; one whose base
    /// run counted no test ran only new tests and cannot get worse.
    #[test]
    fn a_replay_regresses_only_against_tests_the_base_ran() {
        let counts = |exit_code: i32, passed: u64, failed: u64, counted: bool| verdict::RunCounts { exit_code, passed, failed, skipped: 0, counted };
        let run = |cand: verdict::RunCounts, base: verdict::RunCounts| verdict::ReplayRun {
            command: "python -m pytest t".into(),
            runner: "pytest".into(),
            candidate: cand,
            base: Some(base),
            base_tests: true,
        };
        assert!(replay_regressed(&[run(counts(1, 410, 1, true), counts(0, 411, 0, true))]), "passed on the base, fails now");
        assert!(replay_regressed(&[run(counts(1, 5, 3, true), counts(1, 7, 1, true))]), "more failures than on the base");
        assert!(!replay_regressed(&[run(counts(1, 6, 1, true), counts(1, 6, 1, true))]), "failing as on the base");
        assert!(!replay_regressed(&[run(counts(0, 8, 0, true), counts(1, 7, 1, true))]), "fixed");
        assert!(!replay_regressed(&[run(counts(1, 0, 1, true), counts(4, 0, 0, false))]), "the base ran none of its tests: only new tests");
    }

    /// The no-test round tells the lead it can run commands and hands it the
    /// detected runner as a call it can write.
    #[test]
    fn the_no_test_round_names_the_runner_as_a_call() {
        let why = "the project's own suite (`python tests/runtests.py --settings=test_sqlite --parallel 1`, more than 50 test files) is too large to run whole as the routine check";
        let m = no_test_round(why, Some("python tests/runtests.py --settings=test_sqlite --parallel 1"), false);
        assert!(m.starts_with(NO_CHECK_ROUND) && m.contains("You can run commands"), "{m}");
        assert!(
            m.contains("<tool name=\"run\">{\"command\":\"python tests/runtests.py --settings=test_sqlite --parallel 1 <the test files, modules or labels that cover your change>\"}</tool>"),
            "{m}"
        );
        let calls = crate::agent::parse_text_calls(&m, 0);
        assert_eq!(calls.len(), 1, "the example parses as a run call: {m}");
        assert_eq!(calls[0].name, "run");
        let native = no_test_round(why, Some("python bin/test"), true);
        assert!(native.contains("Call run with the command `python bin/test <the test files") && !native.contains("<tool"), "{native}");
        assert!(!no_test_round(why, None, false).contains("For example"));
    }

    #[test]
    fn delta_filter_hides_tool_blocks() {
        let mut f = markup::MarkupFilter::default();
        let mut out = String::new();
        for piece in ["I will read ", "it.\n<to", "ol name=\"read_file\">{\"path\":", " \"a\"}</tool> done", ""] {
            out.push_str(&f.push(piece));
        }
        assert_eq!(out, "I will read it.\n done");
        assert_eq!(visible_text("hi <tool name=\"x\">{}</tool> there"), "hi  there");
        assert!(looks_unfinished("Let me read the file:"));
        assert!(looks_unfinished("I'll check the tests now."));
        assert!(!looks_unfinished("Fixed the bug in src/lib.rs. check: pass, 4 tests."));
        assert!(has_gutter("   12 | let x = 1;\n   13 |     y();"));
        assert!(!has_gutter("let x = 1;"));
        assert_eq!(strip_gutter("   12 | let x = 1;\n   13 |     y();"), "let x = 1;\n    y();");
        assert_eq!(Mode::Ask.next(), Mode::Verified);
        assert_eq!(Mode::parse("plan"), Some(Mode::Plan));
    }

    #[test]
    fn events_serialize_with_session_names() {
        let e = SessionEvent::Message { phase: "delta".into(), role: "assistant".into(), text: "hi".into() };
        let v = serde_json::to_value(&e).unwrap();
        assert_eq!(v["type"], "session.message");
        let t = SessionEvent::Todo { items: vec![Todo { text: "a".into(), status: "done".into() }] };
        assert_eq!(serde_json::to_value(&t).unwrap()["type"], "session.todo");
    }
}
