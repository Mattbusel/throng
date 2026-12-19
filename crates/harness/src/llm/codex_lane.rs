//! The `codex` model lane: one plain model call per request, made by a
//! one-shot `codex exec` on the user's own Codex login (a ChatGPT plan, or an
//! API key if that is what Codex is signed in with). It mirrors the
//! `claude-code` lane (claude_lane.rs): text in, text out, and throng runs the
//! tools.
//!
//! Each call runs `codex exec --json` with the prompt on stdin, in an empty
//! temporary folder, under Codex's read-only sandbox with approvals set to
//! never, web search off, and Codex's own shell, apps, plugins, hooks and
//! sub-agents switched off, so Codex cannot act on the user's files or the
//! network. The request's system text replaces Codex's agent instructions
//! (`model_instructions_file`). The final message and the token usage are read
//! from the JSONL events.
//!
//! Enforced, not assumed: the sandbox, the approval policy, the instructions
//! and the shell and exec disables are never dropped (a Codex that does not
//! know one fails with "update Codex"), and a call whose events show Codex
//! running anything itself (a command, a file change, an MCP tool call, a web
//! search, or an item type a later Codex adds) is refused. Other switches are
//! dropped, with a one-time warning, when the installed Codex does not know
//! them.
//!
//! Each call runs in its own process group (Unix) or Job Object (Windows,
//! killed when it closes), so a call that times out or is cancelled ends the
//! whole process tree: the npm launcher (`codex.cmd` -> node -> the native
//! codex) included.
//!
//! Tools use throng's text protocol (`<tool name="...">{json}</tool>`, the
//! same one the session and agents use for models without native tools).
//! When a caller sends tools natively, the lane writes the protocol and the
//! tool list into the instructions itself, parses the reply's tool blocks and
//! returns them as tool calls with the blocks removed from the text, so the
//! caller executes them exactly as it would native calls.
//!
//! Finding Codex: `THRONG_CODEX`, then `codex` on PATH, then (Windows) the
//! CLI bundled with the Codex desktop app, then (macOS) the Codex app bundle.
//! `codex login status` says whether it is signed in; the answer is cached for
//! the process.

use super::{pricing, ChatRequest, ChatResponse, Delta, Provider, ProviderError, Role, ToolCall, ToolSpec, Usage};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use tokio::io::AsyncWriteExt;

/// The model name that means "Codex's own default".
pub const DEFAULT_ALIAS: &str = "default";

/// Seconds one call may take (`THRONG_CODEX_CALL_TIMEOUT`, default 600).
fn call_timeout() -> Duration {
    Duration::from_secs(std::env::var("THRONG_CODEX_CALL_TIMEOUT").ok().and_then(|v| v.trim().parse().ok()).filter(|n| *n > 0).unwrap_or(600))
}

// ----- finding the executable -----

/// How a `codex` executable was found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Via {
    /// `THRONG_CODEX`.
    Env,
    /// `codex` on PATH.
    Path,
    /// The CLI inside the Codex desktop app (Windows).
    WindowsApp,
    /// The CLI inside the Codex app bundle (macOS).
    MacApp,
}

impl Via {
    pub fn label(self) -> &'static str {
        match self {
            Via::Env => "THRONG_CODEX",
            Via::Path => "PATH",
            Via::WindowsApp => "the Codex app",
            Via::MacApp => "the Codex app",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    pub path: PathBuf,
    pub via: Via,
}

/// What discovery looks at, so it can run against a made-up machine in tests.
pub struct Sources<'a> {
    pub env: &'a dyn Fn(&str) -> Option<String>,
    /// Codex desktop app packages on Windows as (package full name, package
    /// root folder), e.g. (`OpenAI.Codex_26.1215.2850.0_x64__2p2nqsd0c76g0`,
    /// `C:\Program Files\WindowsApps\OpenAI.Codex_...`). Only read on Windows.
    pub windows_packages: &'a dyn Fn() -> Vec<(String, PathBuf)>,
    /// macOS app bundles to look in, in order.
    pub mac_apps: Vec<PathBuf>,
}

/// Find `codex`: `THRONG_CODEX` (when set, it is the only place looked at, so
/// an explicit choice never silently falls back), then PATH, then on Windows
/// the newest Codex desktop app's bundled CLI, then a macOS Codex.app bundle.
pub fn find_in(src: &Sources) -> Option<Found> {
    if let Some(p) = (src.env)("THRONG_CODEX").filter(|v| !v.trim().is_empty()) {
        let p = PathBuf::from(p.trim());
        return p.is_file().then_some(Found { path: p, via: Via::Env });
    }
    let names: &[&str] = if cfg!(windows) { &["codex.exe", "codex.cmd"] } else { &["codex"] };
    if let Some(path) = (src.env)("PATH") {
        for dir in std::env::split_paths(&path) {
            for n in names {
                let p = dir.join(n);
                if p.is_file() {
                    return Some(Found { path: p, via: Via::Path });
                }
            }
        }
    }
    if cfg!(windows) {
        let mut pk: Vec<(Vec<u64>, PathBuf)> =
            (src.windows_packages)().into_iter().filter_map(|(name, root)| windows_package_version(&name).map(|v| (v, root.join("app").join("resources").join("codex.exe")))).collect();
        pk.sort_by(|a, b| b.0.cmp(&a.0));
        if let Some((_, p)) = pk.into_iter().find(|(_, p)| p.is_file()) {
            return Some(Found { path: p, via: Via::WindowsApp });
        }
    }
    src.mac_apps.iter().map(|a| a.join("Contents").join("Resources").join("codex")).find(|p| p.is_file()).map(|path| Found { path, via: Via::MacApp })
}

/// The version of a Codex desktop app package from its full name
/// (`OpenAI.Codex_26.1215.2850.0_x64__2p2nqsd0c76g0` is [26, 1215, 2850, 0]).
/// None for other packages, such as `OpenAI.CodexPrimaryRuntime...`.
pub fn windows_package_version(full_name: &str) -> Option<Vec<u64>> {
    let rest = full_name.strip_prefix("OpenAI.Codex_")?;
    let ver = rest.split('_').next()?;
    let v: Vec<u64> = ver.split('.').map(|p| p.parse().ok()).collect::<Option<_>>()?;
    (!v.is_empty()).then_some(v)
}

/// Codex app packages from `reg query ... /v PackageRootFolder` output: each
/// key line names a package, the value line after it holds its root folder.
pub fn parse_reg_packages(out: &str) -> Vec<(String, PathBuf)> {
    let mut v = Vec::new();
    let mut key: Option<String> = None;
    for line in out.lines() {
        let t = line.trim();
        if t.starts_with("HKEY_") {
            key = t.rsplit('\\').next().map(str::to_string);
        } else if let (Some(k), Some(i)) = (&key, t.find("REG_SZ")) {
            if t.starts_with("PackageRootFolder") {
                let root = t[i + "REG_SZ".len()..].trim();
                if !root.is_empty() && k.starts_with("OpenAI.Codex_") {
                    v.push((k.clone(), PathBuf::from(root)));
                }
            }
        }
    }
    v
}

/// Codex desktop app packages on this Windows machine. Listing
/// `Program Files\WindowsApps` is denied to most users; the per-user package
/// repository in the registry names the same folders, so it is the fallback.
fn windows_app_packages() -> Vec<(String, PathBuf)> {
    if !cfg!(windows) {
        return vec![];
    }
    let pf = std::env::var_os("ProgramW6432").or_else(|| std::env::var_os("ProgramFiles")).map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Program Files"));
    let apps = pf.join("WindowsApps");
    if let Ok(rd) = std::fs::read_dir(&apps) {
        let v: Vec<(String, PathBuf)> = rd.flatten().filter_map(|e| e.file_name().to_str().map(str::to_string)).filter(|n| n.starts_with("OpenAI.Codex_")).map(|n| (n.clone(), apps.join(n))).collect();
        if !v.is_empty() {
            return v;
        }
    }
    let mut cmd = std::process::Command::new("reg");
    cmd.args(["query", r"HKCU\Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppModel\Repository\Packages", "/s", "/f", "OpenAI.Codex_", "/k", "/v", "PackageRootFolder"])
        .stdin(std::process::Stdio::null());
    no_window(&mut cmd);
    match cmd.output() {
        Ok(o) => parse_reg_packages(&String::from_utf8_lossy(&o.stdout)),
        Err(_) => vec![],
    }
}

fn mac_apps() -> Vec<PathBuf> {
    if !cfg!(target_os = "macos") {
        return vec![];
    }
    let mut v = vec![PathBuf::from("/Applications/Codex.app")];
    if let Some(h) = std::env::var_os("HOME") {
        v.push(PathBuf::from(h).join("Applications").join("Codex.app"));
    }
    v
}

/// Where `codex` is on this machine (see [`find_in`]). Discovery past
/// `THRONG_CODEX` is cached for the process.
pub fn find() -> Option<Found> {
    let env = |k: &str| std::env::var(k).ok();
    if env("THRONG_CODEX").is_some_and(|v| !v.trim().is_empty()) {
        return find_in(&Sources { env: &env, windows_packages: &Vec::new, mac_apps: vec![] });
    }
    static CACHE: OnceLock<Option<Found>> = OnceLock::new();
    CACHE.get_or_init(|| find_in(&Sources { env: &env, windows_packages: &windows_app_packages, mac_apps: mac_apps() })).clone()
}

/// The `codex` executable, if there is one.
pub fn codex_exe() -> Option<PathBuf> {
    find().map(|f| f.path)
}

#[cfg(windows)]
fn no_window(cmd: &mut std::process::Command) {
    use std::os::windows::process::CommandExt;
    cmd.creation_flags(0x0800_0000);
}

#[cfg(not(windows))]
fn no_window(_cmd: &mut std::process::Command) {}

/// Run a short `codex` command and return (success, stdout, stderr), killing
/// it after `timeout`. None when it could not start or ran out of time.
fn run_short(exe: &Path, args: &[&str], timeout: Duration) -> Option<(bool, String, String)> {
    use std::io::Read;
    let mut cmd = std::process::Command::new(exe);
    cmd.args(args).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());
    if let Some(d) = exe.parent() {
        cmd.current_dir(d);
    }
    no_window(&mut cmd);
    let mut child = cmd.spawn().ok()?;
    let mut so = child.stdout.take()?;
    let mut se = child.stderr.take()?;
    let ro = std::thread::spawn(move || {
        let mut v = Vec::new();
        let _ = so.read_to_end(&mut v);
        v
    });
    let re = std::thread::spawn(move || {
        let mut v = Vec::new();
        let _ = se.read_to_end(&mut v);
        v
    });
    let t0 = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if t0.elapsed() < timeout => std::thread::sleep(Duration::from_millis(15)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    let out = String::from_utf8_lossy(&ro.join().unwrap_or_default()).into_owned();
    let err = String::from_utf8_lossy(&re.join().unwrap_or_default()).into_owned();
    Some((status.success(), out, err))
}

// ----- login -----

/// How Codex is signed in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Login {
    /// A ChatGPT account: calls use the ChatGPT plan.
    ChatGpt,
    /// An API key: calls are billed to that key.
    ApiKey,
    /// Signed in some other way (an access token, a provider login).
    Other,
    /// Not signed in, or `codex login status` failed.
    No,
}

impl Login {
    pub fn signed_in(self) -> bool {
        self != Login::No
    }
}

/// Read `codex login status` (its text is on stderr in 0.179): exit 0 and
/// "Logged in" mean signed in; the text says with what.
pub fn parse_login_status(ok: bool, text: &str) -> Login {
    let l = text.to_ascii_lowercase();
    if !ok || !l.contains("logged in") || l.contains("not logged in") {
        return Login::No;
    }
    if l.contains("chatgpt") {
        Login::ChatGpt
    } else if l.contains("api key") {
        Login::ApiKey
    } else {
        Login::Other
    }
}

fn login_cache() -> &'static parking_lot::Mutex<HashMap<PathBuf, Login>> {
    static C: OnceLock<parking_lot::Mutex<HashMap<PathBuf, Login>>> = OnceLock::new();
    C.get_or_init(Default::default)
}

/// `codex login status` for this executable. A signed-in answer is kept for
/// the process; a signed-out one is asked again next time, so a long-running
/// throng (the desktop app, an editor's ACP agent) sees a later `codex login`
/// without a restart.
pub fn login(exe: &Path) -> Login {
    let cached = login_cache().lock().get(exe).copied();
    match cached {
        Some(l) if l.signed_in() => l,
        _ => refresh_login(exe),
    }
}

/// Ask `codex login status` again (after a sign-in) and remember the answer.
pub fn refresh_login(exe: &Path) -> Login {
    let l = match run_short(exe, &["login", "status"], Duration::from_secs(20)) {
        Some((ok, out, err)) => parse_login_status(ok, &format!("{out}\n{err}")),
        None => Login::No,
    };
    login_cache().lock().insert(exe.to_path_buf(), l);
    l
}

/// The login of the Codex this process uses, if it was already asked for:
/// never starts a process.
pub fn cached_login() -> Option<Login> {
    let exe = codex_exe()?;
    login_cache().lock().get(&exe).copied()
}

/// Codex is installed and signed in with a ChatGPT account (a ChatGPT plan, no API key).
pub fn chatgpt_signed_in() -> bool {
    codex_exe().is_some_and(|e| login(&e) == Login::ChatGpt)
}

// ----- models -----

/// Codex's default model from its catalog (`codex debug models`): the first
/// model, by Codex's own priority, of those it lists in its model picker.
pub fn default_model_from_catalog(json: &str) -> Option<String> {
    let v: Value = serde_json::from_str(json.trim()).ok()?;
    let models = v.get("models")?.as_array()?;
    let listed = |m: &&Value| m.get("visibility").and_then(Value::as_str).is_none_or(|s| s == "list");
    models
        .iter()
        .filter(listed)
        .filter(|m| m.get("slug").and_then(Value::as_str).is_some_and(|s| !s.is_empty()))
        .min_by_key(|m| m.get("priority").and_then(Value::as_i64).unwrap_or(i64::MAX))?
        .get("slug")?
        .as_str()
        .map(str::to_string)
}

fn default_cache() -> &'static parking_lot::Mutex<HashMap<PathBuf, &'static str>> {
    static C: OnceLock<parking_lot::Mutex<HashMap<PathBuf, &'static str>>> = OnceLock::new();
    C.get_or_init(Default::default)
}

/// The model Codex uses when none is named, read from Codex once per process
/// and per executable. `"default"` when Codex is not installed or its catalog
/// can't be read: the lane then lets Codex choose.
pub fn default_model() -> &'static str {
    let Some(exe) = codex_exe() else { return DEFAULT_ALIAS };
    if let Some(m) = default_cache().lock().get(&exe) {
        return m;
    }
    let read = |args: &[&str]| run_short(&exe, args, Duration::from_secs(15)).filter(|r| r.0).and_then(|(_, out, _)| default_model_from_catalog(&out));
    let m: &'static str = match read(&["debug", "models"]).or_else(|| read(&["debug", "models", "--bundled"])) {
        Some(s) => Box::leak(s.into_boxed_str()),
        None => DEFAULT_ALIAS,
    };
    default_cache().lock().insert(exe, m);
    m
}

/// Split `gpt-6.3-astra@high` into the model and a reasoning effort. The
/// effort must be a plain word (Codex checks it against the model).
pub fn split_model(model: &str) -> Result<(String, Option<String>), String> {
    match model.trim().rsplit_once('@') {
        Some((m, e)) => {
            let e = e.trim().to_ascii_lowercase();
            if e.is_empty() || !e.chars().all(|c| c.is_ascii_lowercase()) {
                return Err(format!("unknown reasoning effort '@{e}' for codex (use a word such as low, medium or high)"));
            }
            Ok((m.trim().to_string(), Some(e)))
        }
        None => Ok((model.trim().to_string(), None)),
    }
}

/// The model id behind a lane model name, for pricing: the effort suffix
/// dropped, and "default" (or nothing) resolved to Codex's default model.
pub fn canonical_model(model: &str) -> String {
    let m = model.rsplit_once('@').map_or(model, |(m, _)| m).trim();
    if m.is_empty() || m == DEFAULT_ALIAS {
        default_model().to_string()
    } else {
        m.to_string()
    }
}

// ----- the prompt -----

const PREAMBLE: &str = "You are being called as a plain model by another program, throng, one message at a time. You have no tools of your own in this call: do not call functions, run commands or read files yourself. Reply in plain text.";

const TOOL_NOTE: &str = "throng runs the tools listed below for you. To use one, write its tool block in your reply; throng runs it and sends you the result in the next message.";

/// The request as (instructions, stdin text). The instructions replace
/// Codex's own agent prompt: the system messages, after a short preamble, and
/// with `emulated` tools the text tool protocol and the tool list. A single
/// user message is sent as it is; a longer conversation is written out turn by
/// turn, with each assistant tool call as a tool block and each tool result
/// labelled with its tool, ending with the last message.
pub fn render(req: &ChatRequest, emulated: &[ToolSpec]) -> (String, String) {
    let system: Vec<&str> = req.messages.iter().filter(|m| m.role == Role::System).map(|m| m.content.as_str()).collect();
    let mut instructions = String::from(PREAMBLE);
    if !system.is_empty() {
        instructions.push_str("\n\n");
        instructions.push_str(&system.join("\n\n"));
    }
    if !emulated.is_empty() {
        instructions.push_str("\n\n");
        instructions.push_str(TOOL_NOTE);
        instructions.push('\n');
        instructions.push_str(crate::session::context::TEXT_PROTOCOL);
        for t in emulated {
            let props = t.parameters["properties"].as_object().map(|o| o.keys().cloned().collect::<Vec<_>>().join(", ")).unwrap_or_default();
            instructions.push_str(&format!("- {}({}): {}\n", t.name, props, t.description));
        }
    }
    let rest: Vec<_> = req.messages.iter().filter(|m| m.role != Role::System).collect();
    let body = if rest.len() == 1 && rest[0].role == Role::User {
        rest[0].content.clone()
    } else {
        let mut names: HashMap<&str, &str> = HashMap::new();
        let mut s = String::from("The conversation so far is below. Reply as the assistant to the last message.\n");
        for m in rest {
            match m.role {
                Role::Assistant => {
                    s.push_str(&format!("\n[Assistant]\n{}\n", m.content));
                    for c in &m.tool_calls {
                        names.insert(c.id.as_str(), c.name.as_str());
                        s.push_str(&format!("<tool name=\"{}\">{}</tool>\n", c.name, c.args));
                    }
                }
                Role::Tool => match m.tool_call_id.as_deref().and_then(|id| names.get(id)) {
                    Some(n) => s.push_str(&format!("\n[Tool result: {n}]\n{}\n", m.content)),
                    None => s.push_str(&format!("\n[Tool result]\n{}\n", m.content)),
                },
                Role::User => s.push_str(&format!("\n[User]\n{}\n", m.content)),
                Role::System => {}
            }
        }
        s
    };
    (instructions, body)
}

// ----- the result -----

/// Read `codex exec --json` events: the final agent message (the last one in
/// the final-answer phase, else the last message) and the usage of every
/// turn. Codex counts cached prompt tokens inside `input_tokens`; throng's
/// `input_tokens` are the uncached ones, so cached reads and cache writes are
/// taken out. Reasoning tokens are part of `output_tokens`.
///
/// A turn that failed (`turn.failed`, or an `error` no completed turn came
/// after) is an error unless a final answer arrived: a commentary message
/// from before the failure is never passed off as the answer.
pub fn parse_events(stdout: &str) -> Result<(String, Usage), ProviderError> {
    let mut finals: Vec<String> = Vec::new();
    let mut others: Vec<String> = Vec::new();
    let mut usage = Usage::default();
    let mut error: Option<String> = None;
    let mut failed = false;
    let mut seen = false;
    for line in stdout.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line.trim()) else { continue };
        let Some(ty) = v.get("type").and_then(Value::as_str) else { continue };
        seen = true;
        // Fail closed: Codex ran something of its own in a call where it may
        // run nothing. Its answer is not used, whatever it says.
        if ty.starts_with("item.") {
            let kind = v.pointer("/item/type").and_then(Value::as_str).unwrap_or("untyped");
            if !QUIET_ITEMS.contains(&kind) {
                return Err(fatal(format!(
                    "Codex ran a `{kind}` item of its own during a text-only call, which throng never allows, so the call was refused. Codex's shell and tools should be off: update Codex (`codex update`)"
                )));
            }
        }
        match ty {
            "item.completed" => {
                let item = v.get("item").cloned().unwrap_or(Value::Null);
                if item.get("type").and_then(Value::as_str) == Some("agent_message") {
                    let text = item.get("text").and_then(Value::as_str).unwrap_or("").to_string();
                    if item.get("phase").and_then(Value::as_str) == Some("final_answer") {
                        finals.push(text);
                    } else {
                        others.push(text);
                    }
                }
            }
            "turn.completed" => {
                let u = v.get("usage").cloned().unwrap_or(Value::Null);
                let n = |k: &str| u.get(k).and_then(Value::as_u64).unwrap_or(0);
                let (input, cached, written) = (n("input_tokens"), n("cached_input_tokens"), n("cache_write_input_tokens"));
                usage += &Usage { input_tokens: input.saturating_sub(cached + written), output_tokens: n("output_tokens"), cache_read_tokens: cached, cache_write_tokens: written };
                // An error before a completed turn was one Codex recovered from (a reconnect).
                if !failed {
                    error = None;
                }
            }
            "turn.failed" => {
                failed = true;
                error = v.pointer("/error/message").and_then(Value::as_str).map(str::to_string).or(Some("turn failed".into()));
            }
            "error" => error = v.get("message").and_then(Value::as_str).map(str::to_string).or(error).or(Some("error".into())),
            _ => {}
        }
    }
    if let (true, Some(e)) = (finals.is_empty(), &error) {
        return Err(classify(e));
    }
    let text = finals.pop().or_else(|| others.pop());
    match (text, error) {
        (Some(t), _) => Ok((t, usage)),
        (None, Some(e)) => Err(classify(&e)),
        (None, None) if seen => Err(fatal(format!("Codex finished without a message: {}", tail(stdout)))),
        (None, None) => Err(fatal(format!("could not read Codex's output: {}", tail(stdout)))),
    }
}

/// Plan and usage limits are not worth retrying; overload, rate and network
/// errors are.
pub fn classify(msg: &str) -> ProviderError {
    let l = msg.to_lowercase();
    let quota = l.contains("usage limit") || l.contains("limit reached") || l.contains("insufficient_quota") || l.contains("quota exceeded") || l.contains("upgrade to");
    let transient = !quota
        && (l.contains("rate limit")
            || l.contains("429")
            || l.contains("overloaded")
            || l.contains("503")
            || l.contains("502")
            || l.contains("timed out")
            || l.contains("stream disconnected")
            || l.contains("connection reset")
            || l.contains("econnreset")
            || l.contains("temporarily unavailable"));
    let auth = l.contains("not logged in")
        || l.contains("not signed in")
        || l.contains("unauthorized")
        || l.contains("401")
        || l.contains("codex login")
        || l.contains("token expired")
        || l.contains("refresh token");
    ProviderError { status: None, retryable: transient, retry_after_ms: if transient { Some(5_000) } else { None }, auth, message: format!("Codex: {}", msg.trim()) }
}

fn fatal(message: String) -> ProviderError {
    ProviderError { status: None, retryable: false, retry_after_ms: None, auth: false, message }
}

fn tail(s: &str) -> String {
    let t: String = s.chars().rev().take(400).collect();
    t.chars().rev().collect()
}

// ----- the command -----

/// Codex features switched off for a text-only call: no shell or exec tool
/// (so nothing can run, and Codex's Windows sandbox is never entered), no
/// apps, plugins, browser or computer use, no user hooks (throng's own Codex
/// Stop hook would otherwise run inside throng), no background daemon.
const DISABLED_FEATURES: &[&str] =
    &["shell_tool", "unified_exec", "apps", "plugins", "computer_use", "browser_use", "image_generation", "hooks", "daemon_auto_start", "goals", "view_image", "sleep_tool", "tool_suggest"];

/// The disables that keep Codex from running commands of its own. They are
/// never dropped: a Codex that does not know them fails the call with
/// "update Codex" instead of running with its shell on.
const REQUIRED_DISABLES: &[&str] = &["shell_tool", "unified_exec"];

/// Item types a text-only call may produce: messages, reasoning, a plan and
/// error notices. Any other item (a command, a file change, an MCP tool call,
/// a web search, or a type a later Codex adds) means Codex acted on its own.
const QUIET_ITEMS: &[&str] = &["agent_message", "reasoning", "todo_list", "error"];

/// One argument (or flag + value) of the exec command. Optional ones are
/// dropped for the rest of the process, with a one-time warning, when the
/// installed Codex does not know them (feature flags and options come and go
/// between Codex versions); the sandbox, the approval policy, the
/// instructions and the shell and exec disables are never dropped.
struct Arg {
    key: String,
    parts: Vec<String>,
    optional: bool,
}

fn dropped() -> &'static parking_lot::Mutex<HashSet<String>> {
    static D: OnceLock<parking_lot::Mutex<HashSet<String>>> = OnceLock::new();
    D.get_or_init(Default::default)
}

/// A string as a TOML basic string (JSON's escaping is valid TOML here).
fn toml_str(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| format!("\"{s}\""))
}

fn exec_args(cwd: &Path, instructions: &Path, model: Option<&str>, effort: Option<&str>) -> Vec<Arg> {
    let a = |key: &str, parts: &[&str], optional: bool| Arg { key: key.to_string(), parts: parts.iter().map(|s| s.to_string()).collect(), optional };
    let mut v = vec![
        a("exec", &["exec"], false),
        a("--json", &["--json"], false),
        a("--ephemeral", &["--ephemeral"], true),
        a("--skip-git-repo-check", &["--skip-git-repo-check"], false),
        a("--ignore-user-config", &["--ignore-user-config"], true),
        a("--ignore-rules", &["--ignore-rules"], true),
        a("--no-subagents", &["--no-subagents"], true),
        a("--color", &["--color", "never"], true),
        a("--sandbox", &["--sandbox", "read-only"], false),
        Arg { key: "--cd".into(), parts: vec!["--cd".into(), cwd.display().to_string()], optional: false },
        a("approval_policy", &["-c", "approval_policy=\"never\""], false),
        a("web_search", &["-c", "web_search=\"disabled\""], true),
        Arg { key: "model_instructions_file".into(), parts: vec!["-c".into(), format!("model_instructions_file={}", toml_str(&instructions.display().to_string()))], optional: false },
    ];
    for f in DISABLED_FEATURES {
        v.push(Arg { key: (*f).to_string(), parts: vec!["--disable".into(), (*f).to_string()], optional: !REQUIRED_DISABLES.contains(f) });
    }
    if let Some(m) = model {
        v.push(Arg { key: "--model".into(), parts: vec!["--model".into(), m.to_string()], optional: false });
    }
    if let Some(e) = effort {
        v.push(Arg { key: "model_reasoning_effort".into(), parts: vec!["-c".into(), format!("model_reasoning_effort={}", toml_str(e))], optional: false });
    }
    let gone = dropped().lock();
    v.retain(|x| !(x.optional && gone.contains(&x.key)));
    v
}

/// The argument an installed Codex refused, from its error text: an unknown
/// feature flag, configuration field or command-line flag.
pub fn rejected_arg(stderr: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let re =
        RE.get_or_init(|| regex::Regex::new(r"(?i)unknown feature flag:\s*([A-Za-z0-9_\-]+)|unknown configuration field `([A-Za-z0-9_.\-]+)`|unexpected argument '(-{1,2}[A-Za-z0-9_\-]+)'").unwrap());
    let c = re.captures(stderr)?;
    c.get(1).or(c.get(2)).or(c.get(3)).map(|m| m.as_str().to_string())
}

/// What running without an optional switch means, for the warning.
fn dropped_effect(key: &str) -> &'static str {
    match key {
        "--ignore-user-config" => ": your ~/.codex/config.toml (MCP servers, notify commands) now loads for throng's calls",
        "web_search" => ": web search is not switched off (a call that searches is refused)",
        _ => "",
    }
}

/// An empty folder for one call, removed when the call ends. Codex runs in
/// `work` (empty); the instructions file sits next to it, outside Codex's root.
/// The folder is new, with a random name, and private to the user (0700 on
/// Unix): a folder someone else made in a shared temp directory is never
/// reused, so nobody else can read the prompt or plant files Codex would read.
struct CallDir(tempfile::TempDir);

impl CallDir {
    fn new() -> std::io::Result<CallDir> {
        let d = tempfile::Builder::new().prefix("throng-codex-call-").tempdir()?;
        std::fs::create_dir(d.path().join("work"))?;
        Ok(CallDir(d))
    }

    fn path(&self) -> &Path {
        self.0.path()
    }
}

impl Drop for CallDir {
    /// A Codex just killed with its job can hold `work` as its working folder
    /// for a moment, and Windows refuses to delete it until it exits: try a
    /// few more times (at most 1 s) before giving up.
    fn drop(&mut self) {
        for _ in 0..40 {
            match std::fs::remove_dir_all(self.path()) {
                Ok(()) => return,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
                Err(_) => std::thread::sleep(Duration::from_millis(25)),
            }
        }
    }
}

pub struct CodexLane;

#[async_trait::async_trait]
impl Provider for CodexLane {
    fn id(&self) -> &str {
        "codex"
    }
    fn kind(&self) -> &str {
        "codex"
    }
    /// OpenAI API list price of the model: what the call would cost on the
    /// API. On a ChatGPT plan the user pays nothing extra per call; this is
    /// the list-price equivalent.
    fn price(&self, model: &str) -> Option<(f64, f64)> {
        self.model_price(model).map(|p| (p.input, p.output))
    }
    fn model_price(&self, model: &str) -> Option<pricing::ModelPrice> {
        pricing::price_for("openai", &canonical_model(model))
    }
    async fn chat(&self, req: &ChatRequest, on_delta: Delta<'_>) -> Result<ChatResponse, ProviderError> {
        let Some(exe) = codex_exe() else {
            return Err(fatal("Codex (codex) was not found: install the Codex CLI or the Codex app and run `codex login`, or set THRONG_CODEX to the codex executable".into()));
        };
        let e = exe.clone();
        if tokio::task::spawn_blocking(move || login(&e)).await.unwrap_or(Login::No) == Login::No {
            return Err(ProviderError { auth: true, ..fatal(format!("Codex ({}) is not signed in: run `codex login`", exe.display())) });
        }
        let (model, effort) = split_model(&req.model).map_err(fatal)?;
        let model = if model.is_empty() || model == DEFAULT_ALIAS { tokio::task::spawn_blocking(default_model).await.unwrap_or(DEFAULT_ALIAS).to_string() } else { model };
        let model = (model != DEFAULT_ALIAS).then_some(model);
        let emulated: &[ToolSpec] = if req.native_tools { &req.tools } else { &[] };
        let (instructions, body) = render(req, emulated);
        let dir = CallDir::new().map_err(|e| fatal(format!("temp folder: {e}")))?;
        let ins = dir.path().join("instructions.md");
        std::fs::write(&ins, &instructions).map_err(|e| fatal(format!("temp folder: {e}")))?;
        let work = dir.path().join("work");
        let t0 = Instant::now();
        let mut out = None;
        for _ in 0..=DISABLED_FEATURES.len() + 6 {
            let args = exec_args(&work, &ins, model.as_deref(), effort.as_deref());
            let mut cmd = tokio::process::Command::new(&exe);
            cmd.current_dir(&work)
                .args(args.iter().flat_map(|a| a.parts.iter()))
                .arg("-")
                .env("NO_COLOR", "1")
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .kill_on_drop(true);
            // The whole tree Codex starts lives in one job: a process group on
            // Unix, a Job Object with KILL_ON_JOB_CLOSE on Windows (the child
            // starts suspended and enters the job before it runs). Dropping
            // the job (a time-out, a cancelled turn, the end of the call) ends
            // every process in it, not only the direct child: the npm
            // launcher's `codex.cmd` -> node -> native codex chain included.
            let job = throng_engine::proc::JobObject::new(0, false).ok();
            throng_engine::proc::own_group(&mut cmd);
            #[cfg(windows)]
            {
                cmd.creation_flags(0x0800_0000 | if job.is_some() { 0x0000_0004 } else { 0 });
            }
            let mut child = cmd.spawn().map_err(|e| fatal(format!("could not start Codex ({}): {e}", exe.display())))?;
            if let Some(j) = &job {
                if let Err(e) = j.adopt(&child) {
                    tracing::warn!("could not put Codex in a job; a time-out may leave its child processes running: {e:#}");
                }
            }
            // Sending the prompt is inside the time limit too: a Codex that
            // stops before reading a prompt bigger than the pipe holds must
            // not hang the call.
            let run = async {
                if let Some(mut stdin) = child.stdin.take() {
                    // Codex may exit before reading (a refused flag): its stderr says why.
                    let _ = stdin.write_all(body.as_bytes()).await;
                    drop(stdin);
                }
                child.wait_with_output().await
            };
            let o = match tokio::time::timeout(call_timeout(), run).await {
                Ok(Ok(o)) => o,
                Ok(Err(e)) => return Err(fatal(format!("Codex failed: {e}"))),
                Err(_) => return Err(classify("call timed out")),
            };
            let stdout = String::from_utf8_lossy(&o.stdout).into_owned();
            let stderr = String::from_utf8_lossy(&o.stderr).into_owned();
            if !o.status.success() && !stdout.contains("\"type\"") {
                if let Some(bad) = rejected_arg(&stderr) {
                    let hit = |a: &&Arg| a.key == bad || a.parts.contains(&bad);
                    // A switch that keeps Codex read-only and unable to run
                    // commands is never dropped.
                    if let Some(a) = args.iter().find(|a| !a.optional && hit(a)) {
                        let what = if a.key == bad { bad.clone() } else { format!("{bad} (for {})", a.key) };
                        return Err(fatal(format!("this Codex CLI does not support {what}, which throng needs to keep Codex read-only and unable to run commands: update Codex (`codex update`)")));
                    }
                    if let Some(a) = args.iter().find(|a| a.optional && hit(a)) {
                        if dropped().lock().insert(a.key.clone()) {
                            let n = format!("throng: this Codex CLI does not know {}; its calls run without it{}. Update Codex (`codex update`) to restore it.", a.key, dropped_effect(&a.key));
                            eprintln!("{n}");
                            tracing::warn!("{n}");
                        }
                        continue;
                    }
                    return Err(fatal(format!("this Codex CLI does not support {bad}, which throng needs to keep Codex read-only: update Codex (`codex update`)")));
                }
                return Err(classify(&format!("exited with {} and no output: {}", o.status, tail(&stderr))));
            }
            out = Some(stdout);
            break;
        }
        let Some(stdout) = out else { return Err(fatal("Codex refused every argument set".into())) };
        let (text, usage) = parse_events(&stdout)?;
        let (text, tool_calls) = if emulated.is_empty() {
            (text, vec![])
        } else {
            static ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let calls: Vec<ToolCall> =
                crate::agent::parse_text_calls(&text, 0).into_iter().map(|c| ToolCall { id: format!("cx{}", ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)), ..c }).collect();
            if calls.is_empty() {
                (text, calls)
            } else {
                (crate::session::visible_text(&text), calls)
            }
        };
        on_delta(&text);
        let ms = t0.elapsed().as_millis() as u64;
        let stop = if tool_calls.is_empty() { "end_turn" } else { "tool_use" };
        Ok(ChatResponse { text, tool_calls, usage, raw: None, stop: stop.into(), total_ms: ms, ttft_ms: ms, ..Default::default() })
    }
}
