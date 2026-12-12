//! `agent[:max_turns]`: the model operating through a native agent harness with
//! Python, and `sc-agent:k`: k such sessions whose answers are clustered. On
//! claude-code models a session is one headless Claude Code run; elsewhere it
//! is throng's own agent loop with a single `python` tool.

use super::arms::{Arm, ArmCtx, ArmOutput, CallError, Meter, ModelRef};
use super::cluster::cluster;
use super::python;
use super::suite::Task;
use crate::agent::{run_agent_with, AgentSpec, Custom, CustomTools, Role, Runtime};
use crate::llm::sched::{Budget, BudgetState, LlmScheduler};
use crate::llm::{ChatRequest, ChatResponse, Delta, Message, Provider, ProviderError, ToolCall, ToolSpec, Usage};
use crate::tools::ToolOut;
use anyhow::{anyhow, bail, Context, Result};
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use throng_engine::tree::WorkspaceState;
use throng_engine::{Engine, EngineConfig};

pub const DEFAULT_MAX_TURNS: u32 = 60;
pub const SESSION_TIMEOUT_S: u64 = 2700;
const PYTHON_TIMEOUT: Duration = Duration::from_secs(120);
const OUTPUT_CHARS: usize = 8000;

/// Added to the task prompt on both paths.
pub const PARAGRAPH: &str = "You can run Python 3 with sympy, numpy, scipy, networkx, mpmath, pandas and z3 in your working folder. There is no internet access. End your reply with the final answer.";

/// The only tools a Claude Code session is allowed to use.
pub const ALLOWED_TOOLS: [&str; 7] = ["Read", "Write", "Edit", "Glob", "Grep", "Bash(python:*)", "Bash(python3:*)"];

pub fn session_prompt(task_prompt: &str) -> String {
    format!("{task_prompt}\n\n{PARAGRAPH}")
}

/// The Claude Code command of one session; the prompt goes to its stdin.
pub fn claude_command(exe: &Path, dir: &Path, model: &str, max_turns: u32, settings: &Value, extra: &[String]) -> tokio::process::Command {
    // `opus@high` carries its effort; THRONG_CLAUDE_EFFORT applies without a suffix.
    let (model, effort) = crate::claude_code::resolve_effort(model).unwrap_or_else(|_| (model.to_string(), None));
    let model = model.as_str();
    let mut cmd = tokio::process::Command::new(exe);
    cmd.current_dir(dir)
        .arg("-p")
        // With --verbose the JSON is the whole session, which is the transcript.
        .args(["--output-format", "json", "--verbose"])
        .args(["--model", model])
        .args(["--max-turns", &max_turns.to_string()])
        .args(["--permission-mode", "acceptEdits"])
        .args(["--tools", "Read,Write,Edit,Glob,Grep,Bash"])
        .arg("--allowedTools")
        .args(ALLOWED_TOOLS)
        .args(["--disallowedTools", "WebSearch", "WebFetch", "Task"])
        .args(["--no-session-persistence", "--strict-mcp-config", "--disable-slash-commands"])
        .args(["--settings", &settings.to_string()])
        .args(effort.iter().flat_map(|e| ["--effort".to_string(), e.clone()]))
        .args(extra)
        .env("CLAUDE_CODE_DISABLE_BACKGROUND_TASKS", "1")
        .env("CLAUDE_CODE_DISABLE_CLAUDE_MDS", "1")
        .env("CLAUDE_CODE_DISABLE_AUTO_MEMORY", "1")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    cmd
}

/// What a finished Claude Code session printed.
#[derive(Debug)]
pub struct ClaudeSession {
    pub text: String,
    pub usage: Usage,
    pub cost_usd: Option<f64>,
    pub turns: u64,
    pub subtype: String,
    pub is_error: bool,
    pub transcript: Value,
}

/// Read `--output-format json`: the result object, or with `--verbose` the
/// array of messages that ends with it.
pub fn parse_session(stdout: &str) -> Option<ClaudeSession> {
    let all: Value = serde_json::from_str(stdout.trim()).ok().or_else(|| stdout.lines().rev().find_map(|l| serde_json::from_str(l.trim()).ok()))?;
    let r = match &all {
        Value::Array(a) => a.iter().rev().find(|v| v["type"] == "result")?,
        v if v["type"] == "result" || v.get("result").is_some() => v,
        _ => return None,
    };
    let n = |k: &str| r["usage"][k].as_u64().unwrap_or(0);
    let subtype = r["subtype"].as_str().unwrap_or("").to_string();
    Some(ClaudeSession {
        text: r["result"].as_str().unwrap_or("").to_string(),
        usage: Usage { input_tokens: n("input_tokens"), output_tokens: n("output_tokens"), cache_read_tokens: n("cache_read_input_tokens"), cache_write_tokens: n("cache_creation_input_tokens") },
        cost_usd: r["total_cost_usd"].as_f64(),
        turns: r["num_turns"].as_u64().unwrap_or(1).max(1),
        is_error: r["is_error"].as_bool().unwrap_or(false) || (!subtype.is_empty() && subtype != "success"),
        subtype,
        transcript: all.clone(),
    })
}

async fn claude_session(ctx: &ArmCtx, m: &ModelRef, prompt: &str, max_turns: u32, session: u64) -> Result<String> {
    use tokio::io::AsyncWriteExt;
    let (_, effort) = crate::claude_code::resolve_effort(&m.model).map_err(|e| anyhow::anyhow!(e))?;
    let exe = crate::claude_code::claude_exe().context("Claude Code (claude) was not found; install it or set THRONG_CLAUDE")?;
    let lane = ctx.meter.sched().lane(&m.lane).with_context(|| format!("no provider lane '{}'", m.lane))?;
    let _slot = lane.slot().await;
    let dir = tempfile::tempdir()?;
    let settings = crate::claude_code::worker_settings(&crate::claude_code::load_user_settings());
    let mut cmd = claude_command(&exe, dir.path(), &m.model, max_turns, &settings, &crate::claude_code::extra_args());
    // The session and everything it starts live in a job, killed on timeout.
    let job = throng_engine::proc::JobObject::new(0, false).ok();
    throng_engine::proc::own_group(&mut cmd);
    #[cfg(windows)]
    {
        // No console window; start suspended so it enters the job first.
        cmd.creation_flags(0x0800_0000 | if job.is_some() { 0x0000_0004 } else { 0 });
    }
    let mut child = cmd.spawn().context("could not start Claude Code")?;
    if let Some(j) = &job {
        if let Err(e) = j.adopt(&child) {
            tracing::warn!("eval: could not tie Claude Code to a job: {e:#}");
        }
    }
    let stdin = child.stdin.take();
    let run = async {
        if let Some(mut stdin) = stdin {
            // A process that exits early says why on stdout or stderr.
            let _ = stdin.write_all(prompt.as_bytes()).await;
        }
        child.wait_with_output().await
    };
    let out = tokio::time::timeout(ctx.session_timeout, run).await;
    if let Some(j) = &job {
        j.terminate();
    }
    drop(job);
    let mut record = json!({"session": session, "model": m.label, "effort": effort, "prompt": prompt});
    let Ok(out) = out else {
        record["error"] = json!(format!("session timed out after {} s; its cost is unknown", ctx.session_timeout.as_secs()));
        ctx.meter.record_external(1, &Usage::default(), 0.0, true, record);
        return Ok(String::new());
    };
    let out = out.context("Claude Code failed")?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    let Some(s) = parse_session(&stdout) else {
        let err = String::from_utf8_lossy(&out.stderr);
        let tail: String = err.chars().rev().take(600).collect::<Vec<_>>().into_iter().rev().collect();
        bail!("Claude Code ({}) printed no result: {tail}", out.status);
    };
    let cost = s.cost_usd.unwrap_or_else(|| ctx.meter.list_cost(m, &s.usage));
    record["output"] = json!(s.text);
    record["usage"] = json!(s.usage);
    record["cost_usd"] = json!(cost);
    record["turns"] = json!(s.turns);
    record["subtype"] = json!(s.subtype);
    record["transcript"] = serde_json::from_str(&crate::redact::redact(&s.transcript.to_string())).unwrap_or(Value::Null);
    ctx.meter.record_external(s.turns, &s.usage, cost, s.is_error, record);
    // Running out of turns is the arm's result; anything else is worth a retry.
    if s.is_error && s.subtype != "error_max_turns" {
        bail!("Claude Code ended with an error ({}): {}", s.subtype, s.text);
    }
    Ok(s.text)
}

/// The `python` tool of one session; files stay in its folder between calls.
struct PythonTool {
    dir: PathBuf,
    /// Runs not yet in the transcript.
    ran: Arc<Mutex<Vec<Value>>>,
}

/// The head and tail of long output, 8000 characters in all.
fn clip(s: &str) -> String {
    let n = s.chars().count();
    if n <= OUTPUT_CHARS {
        return s.to_string();
    }
    let marker = "\n[... output clipped ...]\n";
    let half = (OUTPUT_CHARS - marker.len()) / 2;
    let head: String = s.chars().take(half).collect();
    let tail: String = s.chars().skip(n - half).collect();
    format!("{head}{marker}{tail}")
}

#[async_trait::async_trait]
impl CustomTools for PythonTool {
    fn specs(&self) -> Vec<ToolSpec> {
        vec![ToolSpec {
            name: "python".into(),
            description: "Run Python 3 code and get its stdout and stderr. Each call is a new process; files stay in the working folder. Print what you want to see.".into(),
            parameters: json!({"type":"object","properties":{"code":{"type":"string"}},"required":["code"]}),
        }]
    }

    async fn execute(&self, call: &ToolCall) -> ToolOut {
        let (ok, content) = match (call.name.as_str(), call.args["code"].as_str()) {
            ("python", Some(code)) => match python::run_in(&self.dir, code, PYTHON_TIMEOUT).await {
                Ok((r, stderr)) => {
                    let mut s = r.stdout;
                    if !stderr.trim().is_empty() {
                        s.push_str(&format!("\n[stderr]\n{stderr}"));
                    }
                    if r.timed_out {
                        s.push_str(&format!("\n[timed out after {} s]", PYTHON_TIMEOUT.as_secs()));
                    } else if r.exit_code != 0 {
                        s.push_str(&format!("\n[exit {}]", r.exit_code));
                    }
                    if s.trim().is_empty() {
                        s = "(no output; print what you want to see)".into();
                    }
                    (!r.timed_out && r.exit_code == 0, clip(&crate::redact::redact(&s)))
                }
                Err(e) => (false, format!("python could not run: {e:#}")),
            },
            ("python", None) => (false, "python needs a `code` string".to_string()),
            (other, _) => (false, format!("unknown tool {other}; the only tool is python")),
        };
        self.ran.lock().push(json!({"tool": call.name, "args": call.args, "ok": ok, "result": content}));
        ToolOut { ok, content, finish: None, diff: None }
    }
}

#[derive(Default)]
struct SessionState {
    /// Messages already in the transcript.
    logged: usize,
    last_text: String,
    /// A call failed for a reason other than the budget.
    failure: Option<String>,
}

/// A provider that sends a session's calls through the arm's meter, so each
/// one is budgeted, priced and logged.
struct Metered {
    meter: Arc<Meter>,
    model: ModelRef,
    session: u64,
    state: Arc<Mutex<SessionState>>,
    ran: Arc<Mutex<Vec<Value>>>,
}

#[async_trait::async_trait]
impl Provider for Metered {
    fn id(&self) -> &str {
        "eval-session"
    }
    fn kind(&self) -> &str {
        "eval-session"
    }
    fn price(&self, _model: &str) -> Option<(f64, f64)> {
        None
    }
    async fn chat(&self, req: &ChatRequest, _on_delta: Delta<'_>) -> Result<ChatResponse, ProviderError> {
        let from = {
            let mut s = self.state.lock();
            // A compacted conversation is shorter: log it whole again.
            let from = if req.messages.len() < s.logged { 0 } else { s.logged };
            s.logged = req.messages.len();
            from
        };
        let mut tag = json!({"session": self.session});
        let ran = std::mem::take(&mut *self.ran.lock());
        if !ran.is_empty() {
            tag["tool_runs"] = json!(ran);
        }
        match self.meter.chat(&self.model, req.clone(), from, tag).await {
            Ok(r) => {
                if !r.text.trim().is_empty() {
                    self.state.lock().last_text = r.text.clone();
                }
                Ok(r)
            }
            Err(e) => {
                if let CallError::Model(m) = &e {
                    self.state.lock().failure = Some(m.clone());
                }
                Err(ProviderError { status: None, retryable: false, retry_after_ms: None, auth: false, message: e.to_string() })
            }
        }
    }
}

/// One session of throng's agent loop with only the `python` tool.
async fn loop_session(ctx: &ArmCtx, m: &ModelRef, kind: &str, prompt: &str, max_turns: u32, session: u64) -> Result<String> {
    let dir = tempfile::tempdir()?;
    let (work, py) = (dir.path().join("work"), dir.path().join("python"));
    std::fs::create_dir_all(&work)?;
    std::fs::create_dir_all(&py)?;
    // The loop is built around a workspace; this one is empty and never checked.
    let engine = Engine::new(EngineConfig::default_in(dir.path().join("data")));
    let project = engine.open_project(&work, "eval")?;
    let start = WorkspaceState::new(project.base.clone());

    let state = Arc::new(Mutex::new(SessionState::default()));
    let ran: Arc<Mutex<Vec<Value>>> = Arc::default();
    let sched = Arc::new(LlmScheduler::new());
    sched.add_lane("session", Arc::new(Metered { meter: ctx.meter.clone(), model: m.clone(), session, state: state.clone(), ran: ran.clone() }), 1, None);
    let native = kind != "ollama";
    let mut system = "You are solving one task. You have one tool, `python`, which runs Python 3 code and returns its stdout and stderr. When you are done, reply with your answer and no tool call.".to_string();
    if !native {
        system.push_str("\n\nTo use the tool, write a block exactly like this (JSON arguments):\n<tool name=\"python\">{\"code\": \"print(1 + 1)\"}</tool>\nAfter your reply you will receive the output.");
    }
    let spec = AgentSpec {
        id: format!("eval-{session}"),
        idx: 0,
        role: Role::Worker,
        goal: String::new(),
        task: String::new(),
        start,
        scope: vec![],
        temperature: None,
        seed: Some(ctx.seed.wrapping_add(session)),
        max_steps: max_turns as usize,
        verify: false,
        context: String::new(),
        require_change: false,
        target: None,
        writable: vec![],
        notes: String::new(),
        repo_map: None,
        strategy: None,
        brief: None,
    };
    let rt = Runtime {
        sched,
        lane: "session".into(),
        model: m.model.clone(),
        native_tools: native,
        num_ctx: m.num_ctx,
        max_tokens: ctx.max_output_tokens(),
        budget: Arc::new(BudgetState::new(Budget::default())),
        engine,
        project,
        guard: Arc::new(crate::guard::Guard::new(Default::default())),
        bus: Arc::new(Default::default()),
        emit: Arc::new(|_| {}),
        cancel: Default::default(),
        speculate: false,
        stream_tokens: false,
        requests: None,
        vault: None,
    };
    let custom = Custom { messages: vec![Message::system(system), Message::user(prompt)], tools: Arc::new(PythonTool { dir: py, ran: ran.clone() }) };
    let done = tokio::time::timeout(ctx.session_timeout, run_agent_with(spec, rt, Some(custom))).await;
    // Runs after the last model call.
    let left = std::mem::take(&mut *ran.lock());
    if !left.is_empty() {
        ctx.note(json!({"session": session, "tool_runs": left}));
    }
    let s = state.lock();
    Ok(match done {
        Ok(r) if !r.summary.is_empty() => r.summary,
        Ok(_) => {
            if let Some(e) = &s.failure {
                return Err(anyhow!("{e}"));
            }
            s.last_text.clone()
        }
        Err(_) => {
            ctx.note(json!({"session": session, "error": format!("session timed out after {} s", ctx.session_timeout.as_secs())}));
            s.last_text.clone()
        }
    })
}

/// One session of `m` on `task_prompt`; `None` when the budget allows no new
/// one.
async fn session(ctx: &ArmCtx, m: &ModelRef, task_prompt: &str, max_turns: u32, session: u64) -> Result<Option<String>> {
    if let Err(why) = ctx.budget_open() {
        ctx.note(json!({"session": session, "not_started": why.to_string()}));
        return Ok(None);
    }
    let kind = ctx.meter.sched().lane(&m.lane).with_context(|| format!("no provider lane '{}'", m.lane))?.provider.kind().to_string();
    let prompt = session_prompt(task_prompt);
    let answer = if kind == "claude-code" {
        claude_session(ctx, m, &prompt, max_turns, session).await?
    } else {
        loop_session(ctx, m, &kind, &prompt, max_turns, session).await?
    };
    Ok(Some(answer))
}

/// One session to start.
pub(super) struct Job {
    pub number: u64,
    pub model: ModelRef,
    pub prompt: String,
}

impl Job {
    /// Session `number` on the model it gets round-robin.
    pub(super) fn round_robin(ctx: &ArmCtx, number: u64, prompt: &str) -> Job {
        Job { number, model: ctx.models[number as usize % ctx.models.len()].clone(), prompt: prompt.to_string() }
    }

    async fn run(&self, ctx: &ArmCtx, max_turns: u32) -> Result<Option<String>> {
        session(ctx, &self.model, &self.prompt, max_turns, self.number).await
    }
}

/// Run `jobs`, results in their order: together without a budget, one at a time
/// under one, so no session starts once it is spent.
pub(super) async fn sessions(ctx: &ArmCtx, jobs: &[Job], max_turns: u32) -> Vec<Result<Option<String>>> {
    let l = ctx.limits;
    let raw = if l.calls.is_some() || l.tokens.is_some() || l.cost_usd.is_some() {
        let mut v = Vec::new();
        for j in jobs {
            v.push(j.run(ctx, max_turns).await);
        }
        v
    } else {
        futures::future::join_all(jobs.iter().map(|j| j.run(ctx, max_turns))).await
    };
    // A refused session is an outcome: it is recorded and the arm goes on.
    raw.into_iter()
        .zip(jobs)
        .map(|(r, j)| match r {
            Err(e) if super::failure::is_refusal(&format!("{e:#}")) => {
                let msg = format!("{e:#}");
                ctx.note(json!({"session": j.number, "refused": msg}));
                ctx.record_refusal(&msg);
                Ok(None)
            }
            r => r,
        })
        .collect()
}

struct Agent {
    max_turns: u32,
}

#[async_trait::async_trait]
impl Arm for Agent {
    fn name(&self) -> String {
        if self.max_turns == DEFAULT_MAX_TURNS {
            "agent".into()
        } else {
            format!("agent:{}", self.max_turns)
        }
    }

    async fn solve(&self, task: &Task, ctx: &ArmCtx) -> Result<ArmOutput> {
        let answer = Job::round_robin(ctx, 0, &ctx.prompt(task)).run(ctx, self.max_turns).await?;
        Ok(ctx.output(answer.unwrap_or_default()))
    }
}

struct ScAgent {
    k: u64,
}

#[async_trait::async_trait]
impl Arm for ScAgent {
    fn name(&self) -> String {
        format!("sc-agent:{}", self.k)
    }

    async fn solve(&self, task: &Task, ctx: &ArmCtx) -> Result<ArmOutput> {
        let prompt = ctx.prompt(task);
        let jobs: Vec<Job> = (0..self.k).map(|i| Job::round_robin(ctx, i, &prompt)).collect();
        let results = sessions(ctx, &jobs, DEFAULT_MAX_TURNS).await;
        let mut answers = Vec::new();
        let mut failure = None;
        for r in results {
            match r {
                Ok(Some(a)) => answers.push(a),
                Ok(None) => {}
                Err(e) => {
                    ctx.note(json!({"session_failed": format!("{e:#}")}));
                    failure = Some(e);
                }
            }
        }
        if answers.is_empty() {
            // Every session refused: the task is refused.
            if let (n, Some(msg)) = ctx.refusals() {
                if n > 0 && failure.is_none() {
                    return Err(anyhow!("{msg}"));
                }
            }
            return match failure {
                Some(e) => Err(e),
                None => Ok(ctx.output(String::new())),
            };
        }
        let clusters = cluster(task, &answers, ctx).await;
        let i = clusters.first().map_or(0, |c| c.representative);
        ctx.note(json!({"picked": i, "why": "largest cluster"}));
        Ok(ctx.output(answers.swap_remove(i)))
    }
}

pub(super) fn agent_arm(p: &str) -> Result<Arc<dyn Arm>> {
    let max_turns = if p.is_empty() {
        DEFAULT_MAX_TURNS
    } else {
        p.parse::<u32>().ok().filter(|n| (1..=1000).contains(n)).with_context(|| format!("expected a turn count, as in agent:30 (got '{p}')"))?
    };
    Ok(Arc::new(Agent { max_turns }))
}

pub(super) fn sc_agent_arm(p: &str) -> Result<Arc<dyn Arm>> {
    let k = p.parse::<u64>().ok().filter(|k| (1..=100).contains(k)).with_context(|| format!("expected a session count, as in sc-agent:5 (got '{p}')"))?;
    Ok(Arc::new(ScAgent { k }))
}
