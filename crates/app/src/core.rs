//! Shared application core: one engine, one model scheduler, many swarms.
//! The desktop shell (Tauri) and the local bridge (HTTP + WebSocket) are two
//! thin front doors onto this same object.

use anyhow::{anyhow, Result};
use parking_lot::Mutex;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use throng_engine::{Engine, EngineConfig, EngineEvent};
use throng_harness::events::{AgentState, CheckBrief, SwarmEvent};
use throng_harness::llm::sched::{Budget, LlmScheduler};
use throng_harness::llm::{build_provider, ProviderConfig};
use throng_harness::ollama_mgr::ManagedOllama;
use throng_harness::{Pattern, Swarm, SwarmResult, SwarmSpec};
use tokio::sync::broadcast;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

pub const DEFAULT_IMPROVE_GOAL: &str =
    "Make this project better: fix real bugs, add tests for untested behaviour, improve error handling and performance, and make confusing code clearer. Keep every existing test passing.";
pub const DEFAULT_GROW_GOAL: &str =
    "Grow this project: build the new features, commands, tools and integrations its users would want next, each with tests that exercise it. Keep every existing test passing.";
pub const DEFAULT_BOTH_GOAL: &str = "Make this project better and bigger: build the new features, commands, tools and integrations its users would want next, and fix real bugs, missing tests and error handling in what exists. Every change comes with tests. Keep every existing test passing.";

#[derive(Default)]
struct AgentHistory {
    items: VecDeque<Value>,
    text_bytes: usize,
}

impl AgentHistory {
    fn push(&mut self, v: Value) {
        self.items.push_back(v);
        while self.items.len() > 600 {
            self.items.pop_front();
        }
    }
    fn token(&mut self, t: &str) {
        if self.text_bytes > 400_000 {
            return;
        }
        self.text_bytes += t.len();
        if let Some(last) = self.items.back_mut() {
            if last["kind"] == "text" {
                let s = last["text"].as_str().unwrap_or("").to_string() + t;
                last["text"] = json!(s);
                return;
            }
        }
        self.push(json!({"kind": "text", "text": t}));
    }
}

#[derive(Default)]
struct Pending {
    events: Vec<Value>,
    tokens: Vec<(String, String, String)>,
    engine: Vec<Value>,
}

pub struct Core {
    pub engine: Engine,
    pub sched: Arc<LlmScheduler>,
    swarms: Mutex<HashMap<String, Arc<Swarm>>>,
    order: Mutex<Vec<String>>,
    results: Mutex<HashMap<String, SwarmResult>>,
    hub: broadcast::Sender<Arc<String>>,
    pending: Mutex<Pending>,
    history: Mutex<HashMap<String, AgentHistory>>,
    activity: Mutex<HashMap<String, HashMap<String, u32>>>,
    /// Per swarm: the last notable things that happened, as plain lines.
    notable: Mutex<HashMap<String, VecDeque<String>>>,
    keys: Mutex<HashMap<String, String>>,
    ollama: tokio::sync::Mutex<Option<ManagedOllama>>,
    started: Instant,
    /// Conversational sessions opened over the bridge or the desktop app.
    pub sessions: Mutex<HashMap<String, throng_harness::session::Session>>,
}

#[derive(Deserialize)]
struct StartArgs {
    repo: String,
    #[serde(default)]
    goal: String,
    /// Improve pattern: how many plan -> work -> reflect rounds.
    #[serde(default)]
    rounds: Option<usize>,
    /// Read and write the project's knowledge base (default on).
    #[serde(default)]
    learn: Option<bool>,
    /// Make better: "fix", "grow" or "both" (default both).
    #[serde(default)]
    ambition: Option<String>,
    /// Path prefixes agents may change, e.g. ["src/"].
    #[serde(default)]
    writable: Vec<String>,
    /// Test tampering policy: "add-only" (default), "allow" or "locked".
    #[serde(default)]
    test_edits: Option<String>,
    /// Target: commit each round's progress into the repo with its numbers.
    #[serde(default)]
    ledger: bool,
    /// Stop after this many minutes.
    #[serde(default)]
    minutes: Option<f64>,
    /// Target: minutes per round.
    #[serde(default)]
    round_minutes: Option<f64>,
    #[serde(default = "d_pattern")]
    pattern: String,
    #[serde(default = "d_agents")]
    agents: usize,
    #[serde(default = "d_kind")]
    provider: String,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    base_url: Option<String>,
    #[serde(default)]
    api_key: Option<String>,
    #[serde(default)]
    concurrency: Option<usize>,
    #[serde(default)]
    rpm: Option<u32>,
    #[serde(default)]
    budget_tokens: Option<u64>,
    #[serde(default)]
    budget_usd: Option<f64>,
    #[serde(default)]
    max_steps: Option<usize>,
    #[serde(default)]
    items: Option<String>,
    #[serde(default)]
    allow_network: bool,
    #[serde(default)]
    allow_git_push: bool,
    #[serde(default)]
    allow_secrets: bool,
    #[serde(default)]
    apply: bool,
    #[serde(default)]
    tuned_ollama: Option<usize>,
    #[serde(default)]
    num_ctx: Option<u32>,
    #[serde(default)]
    planner_model: Option<String>,
    #[serde(default)]
    planner_provider: Option<String>,
    #[serde(default)]
    worker_model: Option<String>,
    #[serde(default)]
    worker_provider: Option<String>,
    #[serde(default)]
    reviewer_model: Option<String>,
    #[serde(default)]
    reviewer_provider: Option<String>,
    #[serde(default)]
    reflector_model: Option<String>,
    #[serde(default)]
    reflector_provider: Option<String>,
    /// Send requests through the provider batch APIs (50% price).
    #[serde(default)]
    batch: bool,
    /// Cost ladder candidates as provider/model; default: the repo config's pool.
    #[serde(default)]
    ladder: Vec<String>,
    /// "adaptive" (default) or "all-at-once"; default from the session config.
    #[serde(default)]
    escalation: Option<String>,
    /// Gate profiles, comma separated (default from config: test,secrets).
    #[serde(default)]
    gate: Option<String>,
    #[serde(default)]
    explorer_model: Option<String>,
    #[serde(default)]
    no_brief: bool,
}

fn d_pattern() -> String {
    "fanout".into()
}
fn d_agents() -> usize {
    8
}
fn d_kind() -> String {
    "ollama".into()
}

/// The default verified cost ladder of swarm workers (`throng run`, `throng
/// ci`, the MCP swarm) when no model is pinned. On LiveCodeBench v6
/// (docs/benchmarks.md, bench/challenge/README.md) the ladder with throng's
/// checks passed 28/30 at $0.0114 per pass: better than Claude Code on sonnet
/// alone (25/30), not better than Claude Code on haiku alone (29/30 at
/// $0.0090). The session's own default is haiku alone (`default_model`).
/// Empty: no default ladder for this provider.
pub fn default_ladder(kind: &str) -> &'static [&'static str] {
    match kind {
        "claude-code" => &["claude-code/haiku", "claude-code/sonnet"],
        _ => &[],
    }
}

/// The verification gate when neither the run nor the repo config sets one:
/// test and secrets, plus the mutation check on Rust repositories (the tests
/// must catch small bugs injected into the changed lines, the repository
/// counterpart of the eval stress check).
pub fn default_gate_for(cfg: &throng_harness::session::config::Config, repo: &std::path::Path) -> Vec<String> {
    let mut g = cfg.gate();
    let configured = cfg.session.gate.as_ref().or(cfg.gate.as_ref()).is_some_and(|g| !g.is_empty());
    if !configured && repo.join("Cargo.toml").is_file() && !g.iter().any(|p| p == "mutation") {
        g.push("mutation".into());
    }
    g
}

/// The one default model table lives in the harness (session config); swarms,
/// `throng run`, `throng ci` and the REPL use it through this re-export.
pub use throng_harness::session::config::default_model;

impl Core {
    pub fn new(data_dir: Option<PathBuf>) -> Arc<Core> {
        let dir = data_dir.unwrap_or_else(throng_engine::default_data_dir);
        // End-to-end tests of front ends (the extension's CI test) select a scripted model this way.
        if let Some(kind) = throng_harness::session::mock::register_from_env() {
            eprintln!("throng: scripted test provider '{kind}' registered (THRONG_TEST_SCRIPT)");
        }
        let engine = Engine::new(EngineConfig::default_in(dir));
        let (hub, _) = broadcast::channel(4096);
        let core = Arc::new(Core {
            engine,
            sched: Arc::new(LlmScheduler::new()),
            swarms: Mutex::new(HashMap::new()),
            order: Mutex::new(Vec::new()),
            results: Mutex::new(HashMap::new()),
            hub,
            pending: Mutex::new(Pending::default()),
            history: Mutex::new(HashMap::new()),
            activity: Mutex::new(HashMap::new()),
            notable: Mutex::new(HashMap::new()),
            keys: Mutex::new(HashMap::new()),
            ollama: tokio::sync::Mutex::new(None),
            started: Instant::now(),
            sessions: Mutex::new(HashMap::new()),
        });
        core.clone().spawn_pumps();
        core
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Arc<String>> {
        self.hub.subscribe()
    }

    /// Send a message to every UI client (WebSocket and desktop app).
    pub fn broadcast(&self, msg: String) {
        let _ = self.hub.send(Arc::new(msg));
    }

    fn spawn_pumps(self: Arc<Self>) {
        // Engine events -> pending batch.
        let me = self.clone();
        let mut erx = self.engine.subscribe();
        tokio::spawn(async move {
            loop {
                match erx.recv().await {
                    Ok(e) => {
                        let keep = !matches!(e, EngineEvent::JobPhase { .. });
                        if keep || true {
                            me.pending.lock().engine.push(serde_json::to_value(&e).unwrap_or(Value::Null));
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(_) => break,
                }
            }
        });
        // Flush batches at 20 Hz, metrics at 2 Hz, field at 10 Hz.
        let me = self.clone();
        tokio::spawn(async move {
            let mut tick = 0u64;
            let mut iv = tokio::time::interval(Duration::from_millis(50));
            iv.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                iv.tick().await;
                tick += 1;
                me.flush();
                if tick % 2 == 0 {
                    me.send_field();
                }
                if tick % 10 == 0 {
                    let m = me.metrics();
                    let _ = me.hub.send(Arc::new(m.to_string()));
                }
            }
        });
    }

    fn flush(&self) {
        let p = std::mem::take(&mut *self.pending.lock());
        if p.events.is_empty() && p.tokens.is_empty() && p.engine.is_empty() {
            return;
        }
        // Coalesce token deltas per agent into one string per batch.
        let mut merged: Vec<(String, String, String)> = Vec::new();
        for (s, a, t) in p.tokens {
            if let Some(last) = merged.iter_mut().find(|x| x.0 == s && x.1 == a) {
                last.2.push_str(&t);
            } else {
                merged.push((s, a, t));
            }
        }
        let tokens: Vec<Value> = merged.into_iter().map(|(s, a, t)| json!({"swarm": s, "agent": a, "text": t})).collect();
        let msg = json!({"t": "batch", "events": p.events, "tokens": tokens, "engine": p.engine});
        let _ = self.hub.send(Arc::new(msg.to_string()));
    }

    fn active_swarm(&self) -> Option<Arc<Swarm>> {
        let order = self.order.lock();
        let swarms = self.swarms.lock();
        order.last().and_then(|id| swarms.get(id).cloned())
    }

    fn send_field(&self) {
        let Some(s) = self.active_swarm() else { return };
        let snap = s.snapshot.lock().clone();
        if snap.agents.is_empty() {
            return;
        }
        let act = self.activity.lock().remove(&s.id).unwrap_or_default();
        let states: String = snap.agents.iter().map(|a| char::from(b'0' + a.state.code())).collect();
        let activity: String = snap
            .agents
            .iter()
            .map(|a| {
                let n = act.get(&a.id).copied().unwrap_or(0);
                char::from(b'0' + (n.min(9) as u8))
            })
            .collect();
        let ids: Vec<&str> = snap.agents.iter().map(|a| a.id.as_str()).collect();
        let msg = json!({"t": "field", "swarm": s.id, "ids": ids, "states": states, "activity": activity});
        let _ = self.hub.send(Arc::new(msg.to_string()));
    }

    pub fn metrics(&self) -> Value {
        let llm = self.sched.metrics();
        let es = self.engine.snapshot();
        let running = es.jobs.iter().filter(|j| j.running).count();
        let queued = es.jobs.len() - running;
        let swarm = self.active_swarm().map(|s| {
            let snap = s.snapshot.lock();
            let count = |f: &dyn Fn(AgentState) -> bool| snap.agents.iter().filter(|a| f(a.state)).count();
            json!({
                "id": s.id,
                "status": snap.status,
                "total": snap.agents.len(),
                "alive": count(&|st| !st.is_terminal()),
                "verified": count(&|st| st == AgentState::Verified),
                "failed": count(&|st| st == AgentState::Failed),
                "blocked": snap.agents.iter().map(|a| a.blocked).sum::<usize>(),
                "tokens": s.budget.tokens(),
                "cost": s.budget.cost_usd(),
                "budget_tokens": s.budget.cfg.max_tokens,
                "budget_usd": s.budget.cfg.max_cost_usd,
                "stop_reason": s.budget.stopped(),
                "elapsed_ms": crate::core::now_ms().saturating_sub(snap.started_ms),
            })
        });
        let mem = throng_engine::cpu::memory().map(|(a, t)| json!({"avail": a, "total": t}));
        json!({
            "t": "metrics",
            "uptime_ms": self.started.elapsed().as_millis() as u64,
            "llm": llm,
            "engine": es.stats,
            "cache_entries": es.cache_entries,
            "jobs_running": running,
            "jobs_queued": queued,
            "swarm": swarm,
            "mem": mem,
            "process_mem": process_memory(),
        })
    }

    fn attach(self: &Arc<Self>, s: Arc<Swarm>) {
        let me = self.clone();
        let mut rx = s.subscribe();
        let sid = s.id.clone();
        tokio::spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(e) => {
                        me.record(&sid, &e);
                        let done = matches!(e, SwarmEvent::SwarmDone { .. });
                        if let SwarmEvent::Token { agent, text } = e {
                            me.pending.lock().tokens.push((sid.clone(), agent, text));
                        } else {
                            let mut v = serde_json::to_value(&e).unwrap_or(Value::Null);
                            v["swarm"] = json!(sid);
                            me.pending.lock().events.push(v);
                        }
                        if done {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(n)) => {
                        me.pending.lock().events.push(json!({"type": "log", "level": "warn", "text": format!("UI skipped {n} events under load"), "swarm": sid}));
                    }
                    Err(_) => break,
                }
            }
        });
    }

    /// The swarm's recent notable events, oldest first.
    pub fn notable(&self, sid: &str, n: usize) -> Vec<String> {
        self.notable.lock().get(sid).map(|q| q.iter().rev().take(n).rev().cloned().collect()).unwrap_or_default()
    }

    fn note(&self, sid: &str, line: String) {
        let mut m = self.notable.lock();
        let q = m.entry(sid.to_string()).or_default();
        q.push_back(line);
        while q.len() > 300 {
            q.pop_front();
        }
    }

    fn record(&self, sid: &str, e: &SwarmEvent) {
        let t = (crate::core::now_ms() / 1000) % 86_400;
        let ts = format!("{:02}:{:02}:{:02}Z", t / 3600, (t / 60) % 60, t % 60);
        match e {
            SwarmEvent::Check { agent, check } => self.note(sid, format!("{ts} {agent} check: {}", check.summary)),
            SwarmEvent::Guard { event } if event.blocked => self.note(sid, format!("{ts} {} guard blocked [{}]: {}", event.agent, event.rule, event.detail.chars().take(160).collect::<String>())),
            SwarmEvent::AgentDone { agent, state, summary, files_changed, added, removed, steps, .. } => {
                self.note(sid, format!("{ts} {agent} {state:?} after {steps} steps, {files_changed} file(s) +{added} -{removed}: {}", summary.chars().take(200).collect::<String>()))
            }
            SwarmEvent::Merge { agents, ok, detail } => {
                self.note(sid, format!("{ts} merge of {} agent(s) {}: {}", agents.len(), if *ok { "ok" } else { "failed" }, detail.chars().take(200).collect::<String>()))
            }
            SwarmEvent::Log { level, text } => self.note(sid, format!("{ts} [{level}] {}", text.chars().take(240).collect::<String>())),
            SwarmEvent::ToolRequested { agent, name, why, votes, .. } => {
                self.note(sid, format!("{ts} {agent} asks the user to install {name} ({votes} vote(s)): {}", why.chars().take(160).collect::<String>()))
            }
            SwarmEvent::Learned { agent, lessons, added } => {
                self.note(sid, format!("{ts} {agent} learned {} ({} new): {}", lessons.len(), added, lessons.iter().map(|l| l.chars().take(120).collect::<String>()).collect::<Vec<_>>().join(" | ")))
            }
            SwarmEvent::Bus { message } => self.note(sid, format!("{ts} {} -> {}: {}", message.from, message.to, message.text.chars().take(200).collect::<String>())),
            SwarmEvent::SwarmDone { status, summary, wall_ms, .. } => {
                self.note(sid, format!("{ts} swarm {status} in {:.1}s: {}", *wall_ms as f64 / 1000.0, summary.chars().take(240).collect::<String>()))
            }
            _ => {}
        }
        let key = |a: &str| format!("{sid}/{a}");
        let mut h = self.history.lock();
        match e {
            SwarmEvent::Token { agent, text } => {
                h.entry(key(agent)).or_default().token(text);
                *self.activity.lock().entry(sid.to_string()).or_default().entry(agent.clone()).or_default() += 1;
            }
            SwarmEvent::ToolCall { agent, call_id, name, args } => h.entry(key(agent)).or_default().push(json!({"kind": "tool", "call_id": call_id, "name": name, "args": args})),
            SwarmEvent::ToolResult { agent, call_id, ok, preview, diff, .. } => {
                let hist = h.entry(key(agent)).or_default();
                if let Some(item) = hist.items.iter_mut().rev().find(|i| i["kind"] == "tool" && i["call_id"] == json!(call_id)) {
                    item["ok"] = json!(ok);
                    item["result"] = json!(preview);
                    item["diff"] = json!(diff);
                }
            }
            SwarmEvent::Check { agent, check } => h.entry(key(agent)).or_default().push(json!({"kind": "check", "check": check})),
            SwarmEvent::AgentState { agent, state, detail } => {
                if matches!(state, AgentState::Blocked | AgentState::Verified | AgentState::Failed | AgentState::Stopped) {
                    h.entry(key(agent)).or_default().push(json!({"kind": "state", "state": state, "detail": detail}));
                }
            }
            SwarmEvent::Guard { event } => h.entry(key(&event.agent)).or_default().push(json!({"kind": "guard", "event": event})),
            SwarmEvent::AgentSpawned { agent, task, role, .. } => h.entry(key(agent)).or_default().push(json!({"kind": "task", "task": task, "role": role})),
            SwarmEvent::AgentDone { agent, state, summary, .. } => h.entry(key(agent)).or_default().push(json!({"kind": "done", "state": state, "summary": summary})),
            SwarmEvent::Learned { agent, lessons, added } => h.entry(key(agent)).or_default().push(json!({"kind": "learned", "lessons": lessons, "added": added})),
            _ => {}
        }
    }

    pub async fn start(self: &Arc<Self>, args: Value) -> Result<String> {
        let mut a: StartArgs = serde_json::from_value(args)?;
        let pattern: Pattern = a.pattern.parse()?;
        let ambition = throng_harness::Ambition::parse(a.ambition.as_deref().unwrap_or(""))?;
        if a.goal.trim().is_empty() {
            if pattern == Pattern::Improve {
                a.goal = match ambition {
                    throng_harness::Ambition::Fix => DEFAULT_IMPROVE_GOAL,
                    throng_harness::Ambition::Grow => DEFAULT_GROW_GOAL,
                    throng_harness::Ambition::Both => DEFAULT_BOTH_GOAL,
                }
                .to_string();
            } else {
                return Err(anyhow!("a goal is required for this pattern"));
            }
        }
        let kind = a.provider.to_ascii_lowercase();
        let mut key = a.api_key.clone().filter(|k| !k.is_empty());
        if let Some(k) = &key {
            self.keys.lock().insert(kind.clone(), k.clone());
        } else {
            key = self.keys.lock().get(&kind).cloned();
        }
        let mut base_url = a.base_url.clone().filter(|b| !b.is_empty());
        if kind == "ollama" && base_url.is_none() {
            if let Some(par) = a.tuned_ollama.filter(|p| *p > 0) {
                base_url = Some(self.ensure_tuned_ollama(par).await?);
            }
        }
        let provider = ProviderConfig {
            kind: kind.clone(),
            base_url,
            api_key: key,
            model: a.model.clone().filter(|m| !m.is_empty()).unwrap_or_else(|| default_model(&kind).to_string()),
            concurrency: a.concurrency.or(a.tuned_ollama.filter(|p| *p > 0)),
            rpm: a.rpm,
            price_in: None,
            price_out: None,
        };
        let mut spec = SwarmSpec::new(PathBuf::from(&a.repo), &a.goal, pattern, a.agents.clamp(1, 5000), provider);
        spec.budget = Budget { max_tokens: a.budget_tokens, max_cost_usd: a.budget_usd, per_agent_tokens: None };
        spec.guard.allow_network = a.allow_network;
        spec.guard.allow_git_push = a.allow_git_push;
        spec.guard.allow_secrets = a.allow_secrets;
        for (role, model, prov) in [
            ("planner", &a.planner_model, &a.planner_provider),
            ("worker", &a.worker_model, &a.worker_provider),
            ("reviewer", &a.reviewer_model, &a.reviewer_provider),
            ("reflector", &a.reflector_model, &a.reflector_provider),
        ] {
            let model = model.clone().filter(|m| !m.is_empty());
            let prov = prov.clone().filter(|p| !p.is_empty()).map(|p| p.to_ascii_lowercase());
            if model.is_none() && prov.is_none() {
                continue;
            }
            let mut pc = spec.provider.clone();
            if let Some(k) = prov.filter(|k| *k != pc.kind) {
                pc.base_url = None;
                pc.api_key = self.keys.lock().get(&k).cloned();
                pc.model = default_model(&k).to_string();
                pc.kind = k;
            }
            if let Some(m) = model {
                pc.model = m;
            }
            match role {
                "planner" => spec.planner = Some(pc),
                "worker" => spec.worker = Some(pc),
                "reviewer" => spec.reviewer = Some(pc),
                _ => spec.reflector = Some(pc),
            }
        }
        spec.batch = a.batch;
        spec.shared_brief = !a.no_brief;
        if let Some(m) = a.explorer_model.clone().filter(|m| !m.is_empty()) {
            let mut pc = spec.provider.clone();
            pc.model = m;
            spec.explorer = Some(pc);
        }
        {
            let cfg = throng_harness::session::config::Config::load(&PathBuf::from(&a.repo));
            let policy = match a.test_edits.clone().filter(|e| !e.is_empty()) {
                Some(p) => throng_engine::tamper::Policy::parse(&p).ok_or_else(|| anyhow!("test_edits must be \"add-only\", \"allow\" or \"locked\" (got \"{p}\")"))?,
                None => cfg.test_edits(),
            };
            spec.test_edits = Some(policy.as_str().to_string());
            spec.gate = Some(match a.gate.as_deref().map(throng_engine::gate::parse_list).filter(|g| !g.is_empty()) {
                Some(g) => g,
                None => default_gate_for(&cfg, std::path::Path::new(&a.repo)),
            });
            if let Some(e) = a.escalation.clone().filter(|e| !e.is_empty()).or(cfg.session.escalation.clone()) {
                spec.escalation = e.parse()?;
            }
        }
        // route = "auto": unless the user pinned a worker model, workers climb a
        // cost ladder built from --ladder or the repo config's model pool.
        if spec.worker.is_none() {
            let cfg = throng_harness::session::config::Config::load(&PathBuf::from(&a.repo));
            let mut specs: Vec<throng_harness::session::config::ModelSpec> = a.ladder.iter().filter_map(|m| throng_harness::session::config::ModelSpec::parse(m)).collect();
            if specs.is_empty() && a.model.as_deref().is_none_or(|m| m.is_empty()) && cfg.models.pool.is_empty() {
                // The verified cost ladder is the default: cheapest model first,
                // the next rung only when throng's check rejects its work.
                specs = default_ladder(&spec.provider.kind).iter().filter_map(|m| throng_harness::session::config::ModelSpec::parse(m)).collect();
            }
            if specs.is_empty() && throng_harness::session::routing::Router::route_auto(&cfg) {
                let r = throng_harness::session::routing::Router::new(&cfg, throng_harness::session::config::ModelSpec::new(&spec.provider.kind, &spec.provider.model));
                if !cfg.models.pool.is_empty() {
                    specs = r.pool;
                }
            }
            if specs.len() > 1 {
                spec.ladder = specs
                    .iter()
                    .map(|m| {
                        let mut pc = spec.provider.clone();
                        if m.provider != pc.kind {
                            pc.base_url = None;
                            pc.api_key = self.keys.lock().get(&m.provider).cloned();
                            pc.kind = m.provider.clone();
                        }
                        pc.model = m.model.clone();
                        pc
                    })
                    .collect();
            }
        }
        spec.apply = a.apply;
        spec.items = a.items.filter(|s| !s.is_empty());
        spec.num_ctx = a.num_ctx;
        if let Some(m) = a.max_steps {
            spec.max_steps = m.clamp(2, 200);
        }
        if let Some(r) = a.rounds {
            spec.max_rounds = r.clamp(1, 1000);
        } else if pattern == Pattern::Improve {
            spec.max_rounds = 3;
        }
        if let Some(l) = a.learn {
            spec.learn = l;
        }
        spec.ambition = ambition;
        spec.writable = a.writable.iter().map(|w| w.trim().replace('\\', "/")).filter(|w| !w.is_empty()).collect();
        spec.ledger = a.ledger;
        spec.round_secs = a.round_minutes.filter(|m| *m > 0.0).map(|m| (m * 60.0) as u64);
        spec.time_limit_secs = a.minutes.filter(|m| *m > 0.0).map(|m| (m * 60.0) as u64);

        let swarm = Swarm::prepare(spec, self.engine.clone(), self.sched.clone()).await?;
        let id = swarm.id.clone();
        self.swarms.lock().insert(id.clone(), swarm.clone());
        self.order.lock().push(id.clone());
        self.attach(swarm.clone());
        let me = self.clone();
        tokio::spawn(async move {
            match swarm.run().await {
                Ok(r) => {
                    me.results.lock().insert(r.id.clone(), r);
                }
                Err(e) => tracing::error!("swarm failed: {e:#}"),
            }
        });
        Ok(id)
    }

    pub async fn ensure_tuned_ollama(&self, parallel: usize) -> Result<String> {
        let mut g = self.ollama.lock().await;
        if let Some(m) = g.as_ref() {
            if m.parallel == parallel {
                return Ok(m.base_url.clone());
            }
        }
        *g = None;
        let m = ManagedOllama::start(11435, parallel).await?;
        let url = m.base_url.clone();
        *g = Some(m);
        Ok(url)
    }

    pub fn swarm(&self, id: Option<&str>) -> Option<Arc<Swarm>> {
        match id {
            Some(i) if !i.is_empty() => self.swarms.lock().get(i).cloned(),
            _ => self.active_swarm(),
        }
    }

    pub fn result(&self, id: &str) -> Option<SwarmResult> {
        self.results.lock().get(id).cloned()
    }

    /// Single entry point for the UI (Tauri invoke or bridge POST).
    pub async fn call(self: &Arc<Self>, cmd: &str, args: Value) -> Result<Value> {
        let s = |k: &str| args.get(k).and_then(|v| v.as_str()).map(String::from);
        match cmd {
            "env" => Ok(self.env_info().await),
            "models" => {
                let kind = s("kind").unwrap_or_else(|| "ollama".into());
                let key = s("api_key").filter(|k| !k.is_empty()).or_else(|| self.keys.lock().get(&kind).cloned());
                let cfg = ProviderConfig {
                    kind: kind.clone(),
                    base_url: s("base_url").filter(|b| !b.is_empty()),
                    api_key: key,
                    model: String::new(),
                    concurrency: None,
                    rpm: None,
                    price_in: None,
                    price_out: None,
                };
                if kind == "anthropic" {
                    return Ok(json!(["claude-opus-5", "claude-sonnet-5", "claude-haiku-4-5", "claude-opus-5-5", "claude-fable-5-1"]));
                }
                let p = build_provider(&cfg)?;
                let models = tokio::time::timeout(Duration::from_secs(5), p.list_models()).await.map_err(|_| anyhow!("timed out listing models"))??;
                Ok(json!(models))
            }
            "set_key" => {
                let kind = s("kind").ok_or_else(|| anyhow!("kind required"))?;
                self.keys.lock().insert(kind, s("key").unwrap_or_default());
                Ok(json!(true))
            }
            "start" => Ok(json!({"id": self.start(args).await?})),
            "stop" => {
                let sw = self.swarm(s("id").as_deref()).ok_or_else(|| anyhow!("no such swarm"))?;
                sw.stop();
                Ok(json!(true))
            }
            "snapshot" => {
                let sw = self.swarm(s("id").as_deref());
                match sw {
                    Some(sw) => {
                        let snap = sw.snapshot.lock().clone();
                        let result = self.result(&sw.id);
                        // `patch` is a file in the run folder; send its text for the UI.
                        let patch_text = result.as_ref().and_then(|r| r.patch.as_ref()).and_then(|p| std::fs::read_to_string(p).ok()).map(|t| t.chars().take(200_000).collect::<String>());
                        Ok(
                            json!({"swarm": snap, "result": result, "patch_text": patch_text, "spec": {"repo": sw.spec.repo, "provider": sw.spec.provider.kind, "model": sw.spec.provider.model, "agents": sw.spec.agents, "pattern": sw.spec.pattern, "budget": sw.spec.budget}}),
                        )
                    }
                    None => Ok(Value::Null),
                }
            }
            "agent" => {
                let sw = self.swarm(s("id").as_deref()).ok_or_else(|| anyhow!("no such swarm"))?;
                let agent = s("agent").ok_or_else(|| anyhow!("agent required"))?;
                let row = sw.snapshot.lock().agents.iter().find(|a| a.id == agent).cloned();
                let items: Vec<Value> = self.history.lock().get(&format!("{}/{}", sw.id, agent)).map(|h| h.items.iter().cloned().collect()).unwrap_or_default();
                Ok(json!({"row": row, "items": items}))
            }
            "engine" => Ok(serde_json::to_value(self.engine.snapshot())?),
            "guard" => {
                let sw = self.swarm(s("id").as_deref()).ok_or_else(|| anyhow!("no such swarm"))?;
                Ok(serde_json::to_value(sw.guard.log())?)
            }
            "bus" => {
                let sw = self.swarm(s("id").as_deref()).ok_or_else(|| anyhow!("no such swarm"))?;
                Ok(serde_json::to_value(sw.bus.all())?)
            }
            "runs" => {
                let order = self.order.lock().clone();
                let swarms = self.swarms.lock();
                let v: Vec<Value> = order
                    .iter()
                    .rev()
                    .filter_map(|id| swarms.get(id))
                    .map(|sw| {
                        let snap = sw.snapshot.lock();
                        json!({"id": sw.id, "goal": snap.goal, "status": snap.status, "agents": snap.agents.len(), "started_ms": snap.started_ms})
                    })
                    .collect();
                Ok(json!(v))
            }
            "engine_check" => {
                let repo = PathBuf::from(s("repo").ok_or_else(|| anyhow!("repo required"))?);
                let profile = s("profile");
                let r = self.engine_check(&repo, profile.as_deref(), "external").await?;
                Ok(serde_json::to_value(r)?)
            }
            "metrics" => Ok(self.metrics()),
            "history" => Ok(json!(self.history_list(args.get("limit").and_then(|v| v.as_u64()).unwrap_or(60) as usize))),
            "run_result" => {
                let id = s("id").ok_or_else(|| anyhow!("id required"))?;
                self.run_result(&id)
            }
            "tool_requests" => Ok(serde_json::to_value(self.tool_requests().list())?),
            "tool_request" => {
                let id = s("id").ok_or_else(|| anyhow!("id required"))?;
                let status = match s("status").as_deref() {
                    Some("installed") => throng_harness::requests::RequestStatus::Installed,
                    Some("dismissed") => throng_harness::requests::RequestStatus::Dismissed,
                    _ => throng_harness::requests::RequestStatus::Open,
                };
                Ok(json!(self.tool_requests().set_status(&id, status)))
            }
            "knowledge" => {
                let repo = PathBuf::from(s("repo").ok_or_else(|| anyhow!("repo required"))?);
                Ok(self.knowledge(&repo).view())
            }
            "knowledge.cost_curve" => {
                let repo = PathBuf::from(s("repo").ok_or_else(|| anyhow!("repo required"))?);
                Ok(self.knowledge(&repo).cost_curve_view())
            }
            "arena" => {
                let repo = PathBuf::from(s("repo").ok_or_else(|| anyhow!("repo required"))?);
                Ok(crate::arena_view::view(&self.engine.config().data_dir, &repo))
            }
            "forget" => {
                let repo = PathBuf::from(s("repo").ok_or_else(|| anyhow!("repo required"))?);
                self.knowledge(&repo).forget();
                Ok(json!(true))
            }
            "apply" => {
                let files = self.apply(s("id").as_deref())?;
                Ok(json!({"applied": files}))
            }
            c if c.starts_with("session.") => crate::session_api::call(self, c, args).await,
            other => Err(anyhow!("unknown command '{other}'")),
        }
    }

    /// Write a finished swarm's verified change into the user's repo, refusing
    /// if any file it touches was edited since the swarm's snapshot.
    pub fn apply(&self, id: Option<&str>) -> Result<Vec<String>> {
        let sw = self.swarm(id).ok_or_else(|| anyhow!("no such swarm"))?;
        let r = self.result(&sw.id).ok_or_else(|| anyhow!("swarm {} has not finished", sw.id))?;
        if r.applied {
            return Err(anyhow!("already applied"));
        }
        if !r.verified.as_ref().map(|v| v.ok).unwrap_or(false) {
            return Err(anyhow!("swarm {} has no verified change to apply (status: {})", sw.id, r.status));
        }
        let state = sw.final_state.lock().clone().ok_or_else(|| anyhow!("no change recorded"))?;
        let files = throng_harness::repo::apply_checked(&sw.spec.repo, &state)?;
        if let Some(r) = self.results.lock().get_mut(&sw.id) {
            r.applied = true;
        }
        Ok(files)
    }

    /// Past runs from any throng process (app, terminal, MCP), newest first,
    /// read from the run folders on disk.
    pub fn history_list(&self, limit: usize) -> Vec<Value> {
        let dir = self.engine.config().data_dir.join("runs");
        let Ok(rd) = std::fs::read_dir(&dir) else { return vec![] };
        let mut runs: Vec<(std::time::SystemTime, PathBuf)> =
            rd.flatten().filter(|e| e.path().is_dir()).map(|e| (e.metadata().and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH), e.path())).collect();
        runs.sort_by(|a, b| b.0.cmp(&a.0));
        runs.into_iter()
            .take(limit)
            .map(|(when, path)| {
                let id = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                // The first event names the goal, repo and model.
                let started: Value = std::fs::read_to_string(path.join("events.jsonl")).ok().and_then(|t| t.lines().next().and_then(|l| serde_json::from_str(l).ok())).unwrap_or(Value::Null);
                let result: Value = std::fs::read_to_string(path.join("result.json")).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
                let modified_ms = when.duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
                json!({
                    "id": id,
                    "goal": started["goal"],
                    "repo": started["repo"],
                    "pattern": started["pattern"],
                    "agents": started["agents"],
                    "model": format!("{}/{}", started["provider"].as_str().unwrap_or(""), started["model"].as_str().unwrap_or("")),
                    "status": result["status"].as_str().unwrap_or(if self.swarms.lock().contains_key(&id) { "running" } else { "interrupted" }),
                    "summary": result["summary"],
                    "wall_ms": result["wall_ms"],
                    "tokens": result["tokens"],
                    "verified_agents": result["verified_agents"],
                    "modified_ms": modified_ms,
                })
            })
            .collect()
    }

    /// A finished run's result and patch, from disk.
    pub fn run_result(&self, id: &str) -> Result<Value> {
        if id.contains(['/', '\\', '.']) {
            return Err(anyhow!("bad run id"));
        }
        let dir = self.engine.config().data_dir.join("runs").join(id);
        let result: Value = std::fs::read_to_string(dir.join("result.json")).ok().and_then(|t| serde_json::from_str(&t).ok()).ok_or_else(|| anyhow!("run {id} has no result"))?;
        let patch = result["patch"].as_str().and_then(|p| std::fs::read_to_string(p).ok()).map(|t| t.chars().take(200_000).collect::<String>());
        Ok(json!({"result": result, "patch_text": patch}))
    }

    /// Tools agents have asked the user to install.
    pub fn tool_requests(&self) -> Arc<throng_harness::requests::ToolRequests> {
        throng_harness::requests::ToolRequests::open(&self.engine.config().data_dir)
    }

    /// The Obsidian vault configured in the user's config / THRONG_VAULT, if any.
    pub fn vault(&self, repo: &std::path::Path) -> Option<Arc<throng_harness::vault::Vault>> {
        let settings = throng_harness::vault::VaultSettings::for_repo(repo)?;
        Some(throng_harness::vault::Vault::open(settings, &self.engine.config().data_dir))
    }

    /// The knowledge base for a repository (what swarms have learned about it).
    pub fn knowledge(&self, repo: &std::path::Path) -> Arc<throng_harness::knowledge::Knowledge> {
        throng_harness::knowledge::Knowledge::open(&self.engine.config().data_dir, repo)
    }

    /// Wait until a swarm has a result, or the timeout passes.
    pub async fn wait_result(&self, id: &str, timeout: Duration) -> Option<SwarmResult> {
        let t0 = Instant::now();
        loop {
            if let Some(r) = self.result(id) {
                return Some(r);
            }
            if t0.elapsed() >= timeout {
                return None;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }

    /// Text of a finished swarm's patch file, if it produced one.
    pub fn patch_text(&self, id: &str) -> Option<String> {
        self.result(id).and_then(|r| r.patch).and_then(|p| std::fs::read_to_string(p).ok())
    }

    pub async fn engine_check(&self, repo: &std::path::Path, profile: Option<&str>, agent: &str) -> Result<CheckBrief> {
        Ok(CheckBrief::from(&self.engine_check_full(repo, profile, agent).await?, agent))
    }

    /// A check of a directory through the shared engine, with full per-test detail.
    pub async fn engine_check_full(&self, repo: &std::path::Path, profile: Option<&str>, agent: &str) -> Result<throng_engine::CheckResult> {
        Ok(self.check_with_project(repo, profile, agent).await?.1)
    }

    async fn check_with_project(&self, repo: &std::path::Path, profile: Option<&str>, agent: &str) -> Result<(Arc<throng_engine::Project>, throng_engine::CheckResult)> {
        let base = throng_harness::repo::snapshot(repo, &self.engine.instance_dir())?;
        let name = repo.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        let project = self.engine.open_project(&base, &name)?;
        self.engine.ensure_ready(&project).await?;
        let st = throng_engine::tree::WorkspaceState::new(project.base.clone());
        if profile.is_none() {
            if let Some(why) = project.no_check_reason() {
                return Err(NoCheck(why).into());
            }
        }
        let prof = profile.unwrap_or(project.default_profile()).to_string();
        let r = self.engine.check_accept(&project, &st, &prof, agent, throng_engine::Priority::Blocking).await?;
        Ok((project, r))
    }

    /// A check of a directory, with where it came from (`configured`: the
    /// repository's throng.toml, else `detected`) and, when a detected
    /// check's runner could not start, the tool it is missing.
    pub async fn engine_check_sourced(&self, repo: &std::path::Path, profile: Option<&str>, agent: &str) -> Result<(CheckBrief, CheckOrigin)> {
        let (project, r) = self.check_with_project(repo, profile, agent).await?;
        let command = project.profile(&r.profile).map(|p| std::iter::once(p.program.as_str()).chain(p.args.iter().map(|a| a.as_str())).collect::<Vec<_>>().join(" ")).unwrap_or_default();
        let configured = project.is_configured(&r.profile);
        let unavailable = if configured { None } else { throng_harness::session::replay::unavailable_tool(&command, r.units.iter().filter(|u| !u.ok).map(|u| (u.exit_code, u.output.as_str()))) };
        let source = if configured { throng_harness::session::verdict::SOURCE_CONFIGURED } else { throng_harness::session::verdict::SOURCE_DETECTED };
        Ok((CheckBrief::from(&r, agent), CheckOrigin { source, command, unavailable }))
    }

    pub async fn env_info(&self) -> Value {
        let topo = self.engine.topology().clone();
        let ollama_url = std::env::var("OLLAMA_HOST").ok().map(|h| if h.starts_with("http") { h } else { format!("http://{h}") }).unwrap_or_else(|| "http://127.0.0.1:11434".into());
        let reachable = throng_harness::ollama_mgr::reachable(&ollama_url).await;
        let models = if reachable {
            let p = throng_harness::llm::ollama::Ollama::new(Some(ollama_url.clone()));
            use throng_harness::llm::Provider;
            tokio::time::timeout(Duration::from_secs(3), p.list_models()).await.ok().and_then(|r| r.ok()).unwrap_or_default()
        } else {
            vec![]
        };
        let limits_path = self.engine.config().data_dir.join("limits.json");
        let limits: Value = std::fs::read_to_string(&limits_path).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
        json!({
            "version": VERSION,
            "topology": topo,
            "memory": throng_engine::cpu::memory().map(|(a, t)| json!({"avail": a, "total": t})),
            "ollama": {"url": ollama_url, "reachable": reachable, "models": models},
            "keys": {
                "anthropic": std::env::var("ANTHROPIC_API_KEY").is_ok() || self.keys.lock().contains_key("anthropic"),
                "openai": std::env::var("OPENAI_API_KEY").is_ok() || self.keys.lock().contains_key("openai"),
            },
            "data_dir": self.engine.config().data_dir,
            "limits": limits,
            "default_models": {"ollama": default_model("ollama"), "anthropic": default_model("anthropic"), "openai": default_model("openai"), "claude-code": default_model("claude-code")},
            "detected": detected_model(reachable).await,
        })
    }
}

/// No profile was asked for and the repository has no main check (a Python
/// suite too large to run on every change, or only lint/build checks): the
/// reason, e.g. "no check: the suite is too large to run on every change;
/// set [check.test] in throng.toml". `throng check` exits 3 with it, and
/// `throng_verify` reports the change unchecked.
#[derive(Clone, Debug)]
pub struct NoCheck(pub String);

impl std::fmt::Display for NoCheck {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for NoCheck {}

/// Where a check came from, for `throng check --json` and `throng_verify`.
#[derive(Clone, Debug)]
pub struct CheckOrigin {
    /// configured | detected
    pub source: &'static str,
    /// The check's command line.
    pub command: String,
    /// The tool a detected check's runner needed and did not find.
    pub unavailable: Option<String>,
}

/// What the app should start on when nothing is chosen: a key, a signed-in
/// Claude Code (the user's Claude plan), a running Ollama or Codex signed in
/// with ChatGPT (the user's ChatGPT plan). Null when none.
async fn detected_model(ollama: bool) -> Value {
    let claude_code = tokio::task::spawn_blocking(throng_harness::session::config::claude_code_signed_in).await.unwrap_or(false);
    // Codex is asked (a process) only when a key, the Claude plan or Ollama would not win anyway.
    let keyed = throng_harness::session::config::key_set(&|k| std::env::var(k).ok());
    let codex = !claude_code && !keyed && !ollama && tokio::task::spawn_blocking(throng_harness::llm::codex_lane::chatgpt_signed_in).await.unwrap_or(false);
    let local = throng_harness::session::config::LocalProviders { claude_code, codex, ollama };
    match throng_harness::session::config::detect(&|k| std::env::var(k).ok(), local) {
        Some(d) => json!({"provider": d.spec.provider, "model": d.spec.model, "reason": d.reason}),
        None => Value::Null,
    }
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// (working set, private bytes) of this process.
#[cfg(windows)]
pub fn process_memory() -> Value {
    use windows_sys::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    unsafe {
        let mut c: PROCESS_MEMORY_COUNTERS_EX = std::mem::zeroed();
        c.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
        if GetProcessMemoryInfo(GetCurrentProcess(), &mut c as *mut _ as *mut _, c.cb) == 0 {
            return Value::Null;
        }
        json!({"working_set": c.WorkingSetSize, "private": c.PrivateUsage})
    }
}

#[cfg(not(windows))]
pub fn process_memory() -> Value {
    match throng_engine::cpu::process_memory() {
        Some((resident, private)) => json!({"working_set": resident, "private": private}),
        None => Value::Null,
    }
}

#[cfg(test)]
mod verified_ladder_defaults {
    use super::*;

    /// One default table: `core::default_model` is the harness's function
    /// itself (a re-export), so the two can never disagree again.
    #[test]
    fn default_model_is_the_session_table() {
        let core_fn: fn(&str) -> &'static str = default_model;
        let session_fn: fn(&str) -> &'static str = throng_harness::session::config::default_model;
        assert!(std::ptr::fn_addr_eq(core_fn, session_fn), "core::default_model must re-export the session table");
        for k in ["claude-code", "anthropic", "openai", "gemini", "ollama", "openrouter", "deepseek"] {
            assert_eq!(default_model(k), throng_harness::session::config::default_model(k), "{k}");
        }
        assert_eq!(default_model("claude-code"), "haiku");
    }

    #[test]
    fn claude_code_defaults_to_the_haiku_then_sonnet_ladder() {
        assert_eq!(default_ladder("claude-code"), &["claude-code/haiku", "claude-code/sonnet"]);
        assert!(default_ladder("ollama").is_empty());
    }

    #[test]
    fn rust_repos_get_the_mutation_gate_unless_configured() {
        use throng_harness::session::config::Config;
        let no_user = std::path::Path::new("Z:/no/such/user/config.toml");
        let rust = tempfile::tempdir().unwrap();
        std::fs::write(rust.path().join("Cargo.toml"), "[package]\nname = \"x\"\n").unwrap();
        assert_eq!(default_gate_for(&Config::load_from(no_user, rust.path()), rust.path()), vec!["test", "secrets", "mutation"]);
        let node = tempfile::tempdir().unwrap();
        std::fs::write(node.path().join("package.json"), "{}").unwrap();
        assert_eq!(default_gate_for(&Config::load_from(no_user, node.path()), node.path()), vec!["test", "secrets"]);
        std::fs::create_dir_all(rust.path().join(".throng")).unwrap();
        std::fs::write(rust.path().join(".throng/config.toml"), "[session]\ngate = [\"test\", \"secrets\"]\n").unwrap();
        assert_eq!(default_gate_for(&Config::load_from(no_user, rust.path()), rust.path()), vec!["test", "secrets"]);
    }

    #[test]
    fn every_run_result_prints_its_false_done_count() {
        assert_eq!(crate::cli::done_line(3, 1), "false done 1 of 3 done claim(s) caught by the check; none handed back");
    }
}
