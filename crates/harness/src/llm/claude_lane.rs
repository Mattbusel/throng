//! The `claude-code` model lane: one plain model call per request, made by a
//! headless Claude Code process on the user's own login (subscription or API
//! key, whatever `claude` is signed in with). Workers of claude-code swarms
//! are still full Claude Code sessions (crate::claude_code); this lane is for
//! everything that needs a single answer from a model: evolve mutations,
//! planners, reflectors, explorers, compaction summaries, calibration.
//!
//! Each call runs `claude -p --output-format json --tools ""` with the
//! request's system text as `--system-prompt` and the conversation on stdin,
//! in an empty folder, with the user's CLAUDE.md, memory, plugins, MCP
//! servers and background tasks switched off, and reads the text and the
//! token counts from the JSON result.
//!
//! The folder is new for every call, with a random name, and private to the
//! user (0700 on Unix): a folder someone else made under a predictable name in
//! a shared temp directory (a sandboxed job may write /tmp) is never used. No
//! settings file loads (`--setting-sources ""`), so a `.claude/settings.json`
//! in or above the folder cannot change where the call goes or run a helper.
//! The only settings are the ones throng passes on the command line: hooks
//! and plugins off, plus the user's own login settings ([`lane_settings`]).
//! They are never written to a file: a same-user process that can list the
//! temp folder could swap the file between throng writing it and Claude Code
//! reading it. The `env` part of the user's settings goes in the process
//! environment instead of on the command line, which other local users can
//! read ([`lane_call_settings`]).
//!
//! Tools: `--tools ""` is an allowlist with nothing on it, so Claude Code
//! itself can run no tool, including tools added in later Claude Code
//! releases. The lane is a text-protocol lane ([`Provider::text_tools`]):
//! the session describes its own tools in the system prompt, the model writes
//! its calls as text, and throng runs them in its sandbox. A lane that left
//! the tool list out of the prompt made Sonnet answer that it had no tools.

use super::{pricing, ChatRequest, ChatResponse, Delta, Provider, ProviderError, Role, Usage};
use serde_json::Value;
use std::time::{Duration, Instant};
use tokio::io::AsyncWriteExt;

/// The prompt-cache lifetime Claude Code's own cost reports reconcile with.
pub const PLAN_CACHE_TTL: &str = "1h";

/// Seconds one call may take (`THRONG_CLAUDE_CALL_TIMEOUT`, default 600).
fn call_timeout() -> Duration {
    Duration::from_secs(std::env::var("THRONG_CLAUDE_CALL_TIMEOUT").ok().and_then(|v| v.trim().parse().ok()).filter(|n| *n > 0).unwrap_or(600))
}

/// Claude Code's model aliases mapped to the model ids they stand for, so
/// costs can be priced. Unknown names pass through unchanged.
pub fn canonical_model(model: &str) -> String {
    let model = model.rsplit_once('@').map_or(model, |(m, _)| m);
    match model.trim() {
        "haiku" => "claude-haiku-5-5".into(),
        "sonnet" => "claude-sonnet-5-5".into(),
        "opus" => "claude-opus-5-5".into(),
        "fable" => "claude-fable-5-2".into(),
        m => m.to_string(),
    }
}

/// The request as (system prompt, stdin text). System messages are joined;
/// a single user message is sent as it is; a longer conversation is written
/// out turn by turn, ending with the last message, so text-protocol agents
/// (tool calls described in the prompt) work through this lane too.
pub fn render(req: &ChatRequest) -> (String, String) {
    let system: Vec<&str> = req.messages.iter().filter(|m| m.role == Role::System).map(|m| m.content.as_str()).collect();
    let rest: Vec<_> = req.messages.iter().filter(|m| m.role != Role::System).collect();
    let body = if rest.len() == 1 && rest[0].role == Role::User {
        rest[0].content.clone()
    } else {
        let mut s = String::from("The conversation so far is below. Reply as the assistant to the last message.\n");
        for m in rest {
            let who = match m.role {
                Role::User => "User",
                Role::Assistant => "Assistant",
                Role::Tool => "Tool result",
                Role::System => "System",
            };
            s.push_str(&format!("\n[{who}]\n{}\n", m.content));
        }
        s
    };
    (system.join("\n\n"), body)
}

/// Parse the JSON object `claude -p --output-format json` prints.
pub fn parse_result(stdout: &str) -> Result<(String, Usage), ProviderError> {
    let line = stdout.lines().rev().find(|l| l.trim_start().starts_with('{')).unwrap_or("").trim();
    let v: Value = serde_json::from_str(line).map_err(|e| fatal(format!("could not read Claude Code's output ({e}): {}", tail(stdout))))?;
    let text = v.get("result").and_then(Value::as_str).unwrap_or("").to_string();
    if v.get("is_error").and_then(Value::as_bool).unwrap_or(false) || v.get("subtype").and_then(Value::as_str).is_some_and(|s| s != "success") {
        return Err(classify(if text.is_empty() { v.get("subtype").and_then(Value::as_str).unwrap_or("error") } else { &text }));
    }
    let u = v.get("usage").cloned().unwrap_or(Value::Null);
    let n = |k: &str| u.get(k).and_then(Value::as_u64).unwrap_or(0);
    let usage = Usage { input_tokens: n("input_tokens"), output_tokens: n("output_tokens"), cache_read_tokens: n("cache_read_input_tokens"), cache_write_tokens: n("cache_creation_input_tokens") };
    Ok((text, usage))
}

/// The `total_cost_usd` Claude Code reports for the call, if it does.
pub fn reported_cost(stdout: &str) -> Option<f64> {
    let line = stdout.lines().rev().find(|l| l.trim_start().starts_with('{'))?.trim();
    serde_json::from_str::<Value>(line).ok()?.get("total_cost_usd")?.as_f64()
}

/// Usage and plan limits are not worth retrying; overload and rate errors are.
pub fn classify(msg: &str) -> ProviderError {
    let l = msg.to_lowercase();
    let transient = l.contains("overloaded") || l.contains("rate limit") || l.contains("rate_limit") || l.contains("529") || l.contains("timed out") || l.contains("econnreset");
    let quota = l.contains("usage limit") || l.contains("limit reached") || l.contains("out of extra usage") || l.contains("credit balance");
    let auth = l.contains("not logged in") || l.contains("invalid api key") || l.contains("/login") || l.contains("authentication");
    ProviderError { status: None, retryable: transient && !quota, retry_after_ms: if transient && !quota { Some(5_000) } else { None }, auth, message: format!("Claude Code: {}", msg.trim()) }
}

fn fatal(message: String) -> ProviderError {
    ProviderError { status: None, retryable: false, retry_after_ms: None, auth: false, message }
}

fn tail(s: &str) -> String {
    let t: String = s.chars().rev().take(400).collect();
    t.chars().rev().collect()
}

/// A folder for one call, removed when the call ends. Claude Code runs in
/// `work` (empty), the only thing in it. The folder is new, with a random
/// name, and private to the user (0700 on Unix), so nobody else can plant
/// files in it or read it.
struct CallDir(tempfile::TempDir);

impl CallDir {
    fn new() -> std::io::Result<CallDir> {
        let d = super::private_tempdir("throng-claude-call-")?;
        std::fs::create_dir(d.path().join("work"))?;
        Ok(CallDir(d))
    }

    fn path(&self) -> &std::path::Path {
        self.0.path()
    }
}

/// Settings keys of the user's own Claude Code settings that a lane call
/// keeps: how Claude Code signs in and where it sends requests. No settings
/// file loads in a lane call, so without them a login that depends on them
/// (an `apiKeyHelper`, a gateway in `env`) would stop working.
const LOGIN_KEYS: &[&str] = &["env", "apiKeyHelper", "awsAuthRefresh", "awsCredentialExport", "forceLoginMethod", "forceLoginOrgUUID"];

/// The settings of one lane call: hooks and plugins off (as for swarm
/// workers), plus [`LOGIN_KEYS`] from the user's own settings, later files
/// winning and `env` merged key by key. Nothing else from the user's
/// settings applies: permissions, output styles, the status line, hooks.
pub fn lane_settings(user_settings: &[Value]) -> Value {
    let mut v = crate::claude_code::worker_settings(user_settings);
    for s in user_settings {
        for k in LOGIN_KEYS {
            let Some(x) = s.get(*k) else { continue };
            match (*k, x.as_object(), v.get_mut(*k).and_then(Value::as_object_mut)) {
                ("env", Some(add), Some(have)) => have.extend(add.iter().map(|(a, b)| (a.clone(), b.clone()))),
                _ => v[*k] = x.clone(),
            }
        }
    }
    v
}

/// [`lane_settings`] split for one call: the settings to pass inline with
/// `--settings`, and the user's `env` settings as (name, value) pairs for the
/// process environment. Settings `env` is applied to Claude Code's
/// environment anyway, so the call behaves the same, but the values (which
/// can hold a token) stay off the command line, and throng's own variables,
/// set after these, win.
pub fn lane_call_settings(user_settings: &[Value]) -> (Value, Vec<(String, String)>) {
    let mut v = lane_settings(user_settings);
    let env = match v.as_object_mut().and_then(|o| o.remove("env")) {
        Some(Value::Object(m)) => m
            .into_iter()
            .filter_map(|(k, x)| match x {
                Value::Null => None,
                Value::String(s) => Some((k, s)),
                other => Some((k, other.to_string())),
            })
            .collect(),
        _ => Vec::new(),
    };
    (v, env)
}

/// The user's Claude Code settings files: `$CLAUDE_CONFIG_DIR` (where Claude
/// Code itself reads them when it is set), else `~/.claude`.
fn user_settings() -> Vec<Value> {
    let Some(dir) = std::env::var_os("CLAUDE_CONFIG_DIR").filter(|d| !d.is_empty()) else { return crate::claude_code::load_user_settings() };
    ["settings.json", "settings.local.json"].iter().filter_map(|f| std::fs::read_to_string(std::path::Path::new(&dir).join(f)).ok()).filter_map(|t| serde_json::from_str::<Value>(&t).ok()).collect()
}

/// The `claude` arguments of one lane call (the prompt goes on stdin).
/// Tools are an allowlist: `--tools ""` allows none, and no deny list is
/// used, so a tool Claude Code adds later is never available to the call.
/// `--setting-sources ""` loads no settings file (user, project or local):
/// only `settings` (inline JSON, never a file: see the module docs) applies.
pub fn lane_args(model: &str, effort: Option<&str>, system: &str, settings: &str) -> Vec<String> {
    let mut a: Vec<String> = [
        "-p",
        "--output-format",
        "json",
        "--model",
        model,
        "--tools",
        "",
        "--max-turns",
        "1",
        "--no-session-persistence",
        "--strict-mcp-config",
        "--disable-slash-commands",
        "--setting-sources",
        "",
        "--settings",
        settings,
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    if !system.is_empty() {
        a.extend(["--system-prompt".to_string(), system.to_string()]);
    }
    if let Some(e) = effort {
        a.extend(["--effort".to_string(), e.to_string()]);
    }
    a.extend(crate::claude_code::extra_args());
    a
}

pub struct ClaudeCodeLane;

#[async_trait::async_trait]
impl Provider for ClaudeCodeLane {
    fn id(&self) -> &str {
        "claude-code"
    }
    fn kind(&self) -> &str {
        "claude-code"
    }
    /// API list price of the model behind the alias: what the call would cost
    /// on the API. On a subscription the user pays nothing extra per call;
    /// benchmarks report this number so runs are comparable.
    fn price(&self, model: &str) -> Option<(f64, f64)> {
        self.model_price(model).map(|p| (p.input, p.output))
    }
    /// Cache writes at the 1-hour rate: the costs Claude Code reports for
    /// its calls reconcile with 1-hour cache writes, not 5-minute ones.
    fn model_price(&self, model: &str) -> Option<pricing::ModelPrice> {
        pricing::price_for_ttl("anthropic", &canonical_model(model), PLAN_CACHE_TTL)
    }
    fn text_tools(&self) -> bool {
        true
    }
    async fn chat(&self, req: &ChatRequest, on_delta: Delta<'_>) -> Result<ChatResponse, ProviderError> {
        let Some(exe) = crate::claude_code::claude_exe() else {
            return Err(fatal("Claude Code (claude) was not found; install it or set THRONG_CLAUDE".into()));
        };
        let (model, effort) = crate::claude_code::resolve_effort(&req.model).map_err(fatal)?;
        let (system, body) = render(req);
        // An empty, private folder, so nothing from the user's projects (or
        // anyone else) is read. The settings go on the command line, never in
        // a file another process could swap before Claude Code reads it; the
        // user's `env` settings go in the environment, before throng's own.
        let dir = CallDir::new().map_err(|e| fatal(format!("temp folder: {e}")))?;
        let (settings, user_env) = lane_call_settings(&user_settings());
        let mut cmd = tokio::process::Command::new(exe);
        cmd.current_dir(dir.path().join("work")).args(lane_args(&model, effort.as_deref(), &system, &settings.to_string())).envs(user_env);
        cmd.env("CLAUDE_CODE_DISABLE_CLAUDE_MDS", "1")
            .env("CLAUDE_CODE_DISABLE_AUTO_MEMORY", "1")
            .env("CLAUDE_CODE_DISABLE_BACKGROUND_TASKS", "1")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        {
            cmd.creation_flags(0x0800_0000);
        }
        let t0 = Instant::now();
        let mut child = cmd.spawn().map_err(|e| fatal(format!("could not start Claude Code: {e}")))?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(body.as_bytes()).await.map_err(|e| fatal(format!("could not send the prompt to Claude Code: {e}")))?;
            drop(stdin);
        }
        let out = match tokio::time::timeout(call_timeout(), child.wait_with_output()).await {
            Ok(Ok(o)) => o,
            Ok(Err(e)) => return Err(fatal(format!("Claude Code failed: {e}"))),
            Err(_) => return Err(classify("call timed out")),
        };
        let stdout = String::from_utf8_lossy(&out.stdout);
        if stdout.trim().is_empty() {
            let err = String::from_utf8_lossy(&out.stderr);
            return Err(classify(&format!("exited with {} and no output: {}", out.status, tail(&err))));
        }
        let (text, usage) = parse_result(&stdout)?;
        on_delta(&text);
        let ms = t0.elapsed().as_millis() as u64;
        let raw = reported_cost(&stdout).map(|c| serde_json::json!({ "total_cost_usd": c }));
        Ok(ChatResponse { text, usage, raw, stop: "end_turn".into(), total_ms: ms, ttft_ms: ms, ..Default::default() })
    }
}
