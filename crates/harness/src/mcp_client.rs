//! A minimal MCP client so agents can use the user's MCP servers as tools.
//!
//! Transports: stdio (newline-delimited JSON-RPC 2.0 with a child process) and
//! streamable HTTP (POST JSON-RPC; `application/json` or `text/event-stream`
//! replies; `Mcp-Session-Id` carried). Servers come from `.mcp.json`,
//! `.throng/mcp.json` and `<throng config dir>/mcp.json`, start lazily on first
//! use and die with the hub (the whole process tree is killed).

use anyhow::{anyhow, Result};
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::oneshot;

use crate::llm::ToolSpec;

pub const PROTOCOL_VERSION: &str = "2025-06-18";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(120);

// ---------- config ----------

#[derive(Debug, Clone, PartialEq)]
pub enum McpServerConfig {
    Stdio { command: String, args: Vec<String>, env: BTreeMap<String, String> },
    Http { url: String, headers: BTreeMap<String, String> },
}

impl McpServerConfig {
    pub fn transport(&self) -> &'static str {
        match self {
            McpServerConfig::Stdio { .. } => "stdio",
            McpServerConfig::Http { .. } => "http",
        }
    }
}

/// Expand `${VAR}` and `${VAR:-default}` using `get`; unset variables become "".
pub fn expand_env_with(s: &str, get: &dyn Fn(&str) -> Option<String>) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find("${") {
        out.push_str(&rest[..i]);
        match rest[i + 2..].find('}') {
            Some(j) => {
                let inner = &rest[i + 2..i + 2 + j];
                let (name, default) = match inner.split_once(":-") {
                    Some((n, d)) => (n, Some(d)),
                    None => (inner, None),
                };
                match get(name.trim()) {
                    Some(v) => out.push_str(&v),
                    None => out.push_str(default.unwrap_or("")),
                }
                rest = &rest[i + 2 + j + 1..];
            }
            None => {
                out.push_str(&rest[i..]);
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out
}

/// Expand `${VAR}` from the process environment.
pub fn expand_env(s: &str) -> String {
    expand_env_with(s, &|k| std::env::var(k).ok())
}

/// Parse one `mcp.json` ({"mcpServers": {...}}); env references are expanded.
pub fn parse_config(text: &str) -> Result<BTreeMap<String, McpServerConfig>> {
    parse_config_with(text, &|k| std::env::var(k).ok())
}

pub fn parse_config_with(text: &str, get: &dyn Fn(&str) -> Option<String>) -> Result<BTreeMap<String, McpServerConfig>> {
    let v: Value = serde_json::from_str(text).map_err(|e| anyhow!("invalid JSON: {e}"))?;
    let mut out = BTreeMap::new();
    let Some(servers) = v.get("mcpServers").and_then(|s| s.as_object()) else { return Ok(out) };
    let ex = |s: &str| expand_env_with(s, get);
    let strmap = |v: Option<&Value>| -> BTreeMap<String, String> {
        v.and_then(|x| x.as_object())
            .map(|o| o.iter().filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), ex(s)))).collect())
            .unwrap_or_default()
    };
    for (name, s) in servers {
        if s.get("disabled").and_then(|d| d.as_bool()) == Some(true) {
            continue;
        }
        if let Some(url) = s.get("url").and_then(|u| u.as_str()) {
            out.insert(name.clone(), McpServerConfig::Http { url: ex(url), headers: strmap(s.get("headers")) });
        } else if let Some(cmd) = s.get("command").and_then(|c| c.as_str()) {
            let args = s.get("args").and_then(|a| a.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(&ex)).collect()).unwrap_or_default();
            out.insert(name.clone(), McpServerConfig::Stdio { command: ex(cmd), args, env: strmap(s.get("env")) });
        }
    }
    Ok(out)
}

/// The user's throng config dir (where `config.toml` lives).
pub fn user_config_dir() -> PathBuf {
    crate::session::config::user_config_path().parent().map(|p| p.to_path_buf()).unwrap_or_else(|| PathBuf::from("."))
}

/// Merge the user's `mcp.json`, then the repo's `.mcp.json`, then `.throng/mcp.json` (later wins).
pub fn load_config_from(repo: &Path, user_dir: &Path) -> BTreeMap<String, McpServerConfig> {
    let mut all = BTreeMap::new();
    for p in [user_dir.join("mcp.json"), repo.join(".mcp.json"), repo.join(".throng").join("mcp.json")] {
        if let Ok(text) = std::fs::read_to_string(&p) {
            match parse_config(&text) {
                Ok(m) => all.extend(m),
                Err(e) => tracing::warn!("{}: {e}", p.display()),
            }
        }
    }
    all
}

pub fn load_config(repo: &Path) -> BTreeMap<String, McpServerConfig> {
    load_config_from(repo, &user_config_dir())
}

/// Configured servers for `/mcp`-style listings: (name, transport, target).
pub fn list(repo: &Path) -> Vec<(String, String, String)> {
    load_config(repo)
        .into_iter()
        .map(|(n, c)| {
            let target = match &c {
                McpServerConfig::Stdio { command, args, .. } => format!("{command} {}", args.join(" ")).trim().to_string(),
                McpServerConfig::Http { url, .. } => url.clone(),
            };
            (n, c.transport().to_string(), target)
        })
        .collect()
}

// ---------- results ----------

#[derive(Debug, Clone)]
pub struct McpTool {
    pub name: String,
    pub description: String,
    pub schema: Value,
}

#[derive(Debug, Clone)]
pub struct CallResult {
    pub is_error: bool,
    pub text: String,
}

fn parse_call_result(v: &Value) -> CallResult {
    let is_error = v.get("isError").and_then(|b| b.as_bool()).unwrap_or(false);
    let mut parts: Vec<String> = Vec::new();
    if let Some(items) = v.get("content").and_then(|c| c.as_array()) {
        for it in items {
            match it.get("type").and_then(|t| t.as_str()) {
                Some("text") => parts.push(it.get("text").and_then(|t| t.as_str()).unwrap_or("").to_string()),
                Some("resource") => match it.pointer("/resource/text").and_then(|t| t.as_str()) {
                    Some(t) => parts.push(t.to_string()),
                    None => parts.push(format!("[resource {}]", it.pointer("/resource/uri").and_then(|u| u.as_str()).unwrap_or(""))),
                },
                Some(other) => parts.push(format!("[{other} content omitted]")),
                None => {}
            }
        }
    }
    if parts.is_empty() {
        if let Some(s) = v.get("structuredContent") {
            parts.push(s.to_string());
        }
    }
    CallResult { is_error, text: parts.join("\n") }
}

// ---------- process tree ----------

fn kill_tree(pid: u32) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let _ = std::process::Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .creation_flags(0x0800_0000)
            .status();
    }
    #[cfg(not(windows))]
    {
        let _ = std::process::Command::new("kill").args(["-KILL", "--", &format!("-{pid}")]).stderr(std::process::Stdio::null()).status();
        let _ = std::process::Command::new("kill").args(["-KILL", &pid.to_string()]).stderr(std::process::Stdio::null()).status();
    }
}

// ---------- transports ----------

type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Value>>>>;

struct StdioConn {
    stdin: Arc<tokio::sync::Mutex<tokio::process::ChildStdin>>,
    pending: Pending,
    pid: Option<u32>,
    _child: tokio::process::Child,
}

impl Drop for StdioConn {
    fn drop(&mut self) {
        if let Some(pid) = self.pid {
            kill_tree(pid);
        }
    }
}

struct HttpConn {
    http: reqwest::Client,
    url: String,
    headers: BTreeMap<String, String>,
    session: Mutex<Option<String>>,
}

enum Conn {
    Stdio(StdioConn),
    Http(HttpConn),
}

pub struct McpClient {
    conn: Conn,
    next: AtomicU64,
}

async fn write_line(stdin: &tokio::sync::Mutex<tokio::process::ChildStdin>, v: &Value) -> Result<()> {
    let mut line = v.to_string();
    line.push('\n');
    let mut g = stdin.lock().await;
    g.write_all(line.as_bytes()).await?;
    g.flush().await?;
    Ok(())
}

impl McpClient {
    /// Connect and run the `initialize` handshake.
    pub async fn connect(cfg: &McpServerConfig) -> Result<McpClient> {
        let conn = match cfg {
            McpServerConfig::Stdio { command, args, env } => Conn::Stdio(spawn_stdio(command, args, env)?),
            McpServerConfig::Http { url, headers } => Conn::Http(HttpConn {
                http: reqwest::Client::builder().no_proxy().timeout(REQUEST_TIMEOUT).build()?,
                url: url.clone(),
                headers: headers.clone(),
                session: Mutex::new(None),
            }),
        };
        let c = McpClient { conn, next: AtomicU64::new(1) };
        c.request("initialize", json!({"protocolVersion": PROTOCOL_VERSION, "capabilities": {}, "clientInfo": {"name": "throng", "version": env!("CARGO_PKG_VERSION")}})).await?;
        c.notify("notifications/initialized", json!({})).await?;
        Ok(c)
    }

    pub async fn list_tools(&self) -> Result<Vec<McpTool>> {
        let mut out = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..50 {
            let params = match &cursor {
                Some(c) => json!({"cursor": c}),
                None => json!({}),
            };
            let r = self.request("tools/list", params).await?;
            for t in r.get("tools").and_then(|t| t.as_array()).cloned().unwrap_or_default() {
                let Some(name) = t.get("name").and_then(|n| n.as_str()) else { continue };
                out.push(McpTool {
                    name: name.to_string(),
                    description: t.get("description").and_then(|d| d.as_str()).unwrap_or("").to_string(),
                    schema: t.get("inputSchema").cloned().unwrap_or_else(|| json!({"type": "object", "properties": {}})),
                });
            }
            cursor = r.get("nextCursor").and_then(|c| c.as_str()).map(String::from);
            if cursor.is_none() {
                break;
            }
        }
        Ok(out)
    }

    pub async fn call_tool(&self, name: &str, args: Value) -> Result<CallResult> {
        let args = if args.is_object() { args } else { json!({}) };
        let r = self.request("tools/call", json!({"name": name, "arguments": args})).await?;
        Ok(parse_call_result(&r))
    }

    pub async fn request(&self, method: &str, params: Value) -> Result<Value> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let msg = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        let reply = match &self.conn {
            Conn::Stdio(s) => {
                let (tx, rx) = oneshot::channel();
                s.pending.lock().insert(id, tx);
                if let Err(e) = write_line(&s.stdin, &msg).await {
                    s.pending.lock().remove(&id);
                    return Err(anyhow!("write to mcp server: {e}"));
                }
                match tokio::time::timeout(REQUEST_TIMEOUT, rx).await {
                    Ok(Ok(v)) => v,
                    Ok(Err(_)) => return Err(anyhow!("mcp server closed the connection during {method}")),
                    Err(_) => {
                        s.pending.lock().remove(&id);
                        return Err(anyhow!("mcp {method} timed out"));
                    }
                }
            }
            Conn::Http(h) => h.post(&msg, Some(id)).await?.ok_or_else(|| anyhow!("no reply to {method}"))?,
        };
        if let Some(e) = reply.get("error") {
            return Err(anyhow!("mcp error {}: {}", e.get("code").map(|c| c.to_string()).unwrap_or_default(), e.get("message").and_then(|m| m.as_str()).unwrap_or("unknown")));
        }
        Ok(reply.get("result").cloned().unwrap_or(Value::Null))
    }

    pub async fn notify(&self, method: &str, params: Value) -> Result<()> {
        let msg = json!({"jsonrpc": "2.0", "method": method, "params": params});
        match &self.conn {
            Conn::Stdio(s) => write_line(&s.stdin, &msg).await,
            Conn::Http(h) => h.post(&msg, None).await.map(|_| ()),
        }
    }
}

fn spawn_stdio(command: &str, args: &[String], env: &BTreeMap<String, String>) -> Result<StdioConn> {
    let mut cmd = tokio::process::Command::new(command);
    cmd.args(args).envs(env).stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::null()).kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000);
    #[cfg(unix)]
    cmd.process_group(0);
    let mut child = cmd.spawn().map_err(|e| anyhow!("cannot start mcp server `{command}`: {e}"))?;
    let pid = child.id();
    let stdin = Arc::new(tokio::sync::Mutex::new(child.stdin.take().ok_or_else(|| anyhow!("no stdin"))?));
    let stdout = child.stdout.take().ok_or_else(|| anyhow!("no stdout"))?;
    let pending: Pending = Arc::new(Mutex::new(HashMap::new()));
    let (p2, w2) = (pending.clone(), stdin.clone());
    tokio::spawn(async move {
        let mut lines = BufReader::new(stdout).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            // Anything that is not a JSON object (stray log lines) is ignored.
            let Ok(v) = serde_json::from_str::<Value>(line.trim()) else { continue };
            if !v.is_object() {
                continue;
            }
            let id = v.get("id").cloned();
            if v.get("method").is_some() {
                // A request from the server: answer ping, refuse the rest.
                if let Some(id) = id {
                    let reply = if v["method"] == "ping" {
                        json!({"jsonrpc": "2.0", "id": id, "result": {}})
                    } else {
                        json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": "method not supported"}})
                    };
                    let _ = write_line(&w2, &reply).await;
                }
                continue;
            }
            if let Some(n) = id.and_then(|i| i.as_u64()) {
                if let Some(tx) = p2.lock().remove(&n) {
                    let _ = tx.send(v);
                }
            }
        }
        // EOF: fail everything still waiting.
        p2.lock().clear();
    });
    Ok(StdioConn { stdin, pending, pid, _child: child })
}

impl HttpConn {
    /// POST one message. With an id, returns the matching reply (JSON or SSE).
    async fn post(&self, msg: &Value, id: Option<u64>) -> Result<Option<Value>> {
        let mut rb = self.http.post(&self.url).header("Content-Type", "application/json").header("Accept", "application/json, text/event-stream").header("MCP-Protocol-Version", PROTOCOL_VERSION);
        for (k, v) in &self.headers {
            rb = rb.header(k.as_str(), v.as_str());
        }
        if let Some(s) = self.session.lock().clone() {
            rb = rb.header("Mcp-Session-Id", s);
        }
        let resp = rb.body(msg.to_string()).send().await.map_err(|e| anyhow!("mcp http: {e}"))?;
        if let Some(s) = resp.headers().get("mcp-session-id").and_then(|v| v.to_str().ok()) {
            *self.session.lock() = Some(s.to_string());
        }
        let status = resp.status();
        let ctype = resp.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("").to_ascii_lowercase();
        let body = resp.text().await.map_err(|e| anyhow!("mcp http body: {e}"))?;
        if !status.is_success() {
            return Err(anyhow!("mcp http {status}: {}", body.chars().take(300).collect::<String>()));
        }
        let Some(id) = id else { return Ok(None) };
        let matches = |v: &Value| v.get("id").and_then(|i| i.as_u64()) == Some(id) && v.get("method").is_none();
        if ctype.contains("text/event-stream") {
            for ev in body.replace("\r\n", "\n").split("\n\n") {
                let data: Vec<&str> = ev.lines().filter_map(|l| l.strip_prefix("data:")).map(|d| d.strip_prefix(' ').unwrap_or(d)).collect();
                if data.is_empty() {
                    continue;
                }
                if let Ok(v) = serde_json::from_str::<Value>(&data.join("\n")) {
                    if matches(&v) {
                        return Ok(Some(v));
                    }
                }
            }
            return Err(anyhow!("mcp http: event stream ended without a reply"));
        }
        let v: Value = serde_json::from_str(&body).map_err(|e| anyhow!("mcp http: bad JSON reply: {e}"))?;
        match v {
            Value::Array(items) => items.into_iter().find(|x| matches(x)).map(Some).ok_or_else(|| anyhow!("mcp http: no matching reply")),
            v => Ok(Some(v)),
        }
    }
}

// ---------- hub ----------

#[derive(Debug, Clone)]
pub struct ServerInfo {
    pub name: String,
    pub transport: String,
    pub started: bool,
    pub tools: Vec<String>,
    pub error: Option<String>,
}

#[derive(Clone)]
struct HubTool {
    full: String,
    server: String,
    tool: String,
    spec: ToolSpec,
}

#[derive(Default)]
struct HubState {
    clients: HashMap<String, Arc<McpClient>>,
    tools: Option<Vec<HubTool>>,
}

/// All configured servers of a session. Starts them lazily; drops kill them.
pub struct McpHub {
    servers: BTreeMap<String, McpServerConfig>,
    state: tokio::sync::Mutex<HubState>,
    info: Mutex<BTreeMap<String, ServerInfo>>,
}

pub fn sanitize(s: &str) -> String {
    let t: String = s.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' }).collect();
    if t.is_empty() { "_".into() } else { t }
}

/// The model-facing name of a server's tool.
pub fn tool_name(server: &str, tool: &str) -> String {
    format!("mcp__{}__{}", sanitize(server), sanitize(tool))
}

pub fn is_mcp_tool(name: &str) -> bool {
    name.starts_with("mcp__")
}

impl McpHub {
    pub fn new(servers: BTreeMap<String, McpServerConfig>) -> McpHub {
        let info = servers.iter().map(|(n, c)| (n.clone(), ServerInfo { name: n.clone(), transport: c.transport().into(), started: false, tools: vec![], error: None })).collect();
        McpHub { servers, state: Default::default(), info: Mutex::new(info) }
    }

    pub fn load(repo: &Path) -> McpHub {
        McpHub::new(load_config(repo))
    }

    pub fn is_empty(&self) -> bool {
        self.servers.is_empty()
    }

    /// Servers with their state (for a `/mcp` view).
    pub fn list(&self) -> Vec<ServerInfo> {
        self.info.lock().values().cloned().collect()
    }

    async fn client(&self, st: &mut HubState, server: &str) -> Result<Arc<McpClient>> {
        if let Some(c) = st.clients.get(server) {
            return Ok(c.clone());
        }
        let cfg = self.servers.get(server).ok_or_else(|| anyhow!("unknown mcp server '{server}'"))?;
        let c = Arc::new(McpClient::connect(cfg).await?);
        st.clients.insert(server.to_string(), c.clone());
        if let Some(i) = self.info.lock().get_mut(server) {
            i.started = true;
        }
        Ok(c)
    }

    /// Tool specs of every server, starting them on first call (cached).
    pub async fn specs(&self) -> Vec<ToolSpec> {
        if self.servers.is_empty() {
            return vec![];
        }
        let mut st = self.state.lock().await;
        if st.tools.is_none() {
            let mut all: Vec<HubTool> = Vec::new();
            for name in self.servers.keys() {
                let res = async {
                    let c = self.client(&mut st, name).await?;
                    c.list_tools().await
                }
                .await;
                match res {
                    Ok(tools) => {
                        if let Some(i) = self.info.lock().get_mut(name) {
                            i.tools = tools.iter().map(|t| t.name.clone()).collect();
                            i.error = None;
                        }
                        for t in tools {
                            let full = tool_name(name, &t.name);
                            if all.iter().any(|x| x.full == full) {
                                continue;
                            }
                            let desc = if t.description.is_empty() { format!("MCP tool {} from server {name}.", t.name) } else { format!("[MCP {name}] {}", t.description) };
                            all.push(HubTool { spec: ToolSpec { name: full.clone(), description: desc, parameters: t.schema }, full, server: name.clone(), tool: t.name });
                        }
                    }
                    Err(e) => {
                        tracing::warn!("mcp server {name}: {e:#}");
                        if let Some(i) = self.info.lock().get_mut(name) {
                            i.error = Some(format!("{e:#}"));
                        }
                    }
                }
            }
            st.tools = Some(all);
        }
        st.tools.as_ref().map(|t| t.iter().map(|x| x.spec.clone()).collect()).unwrap_or_default()
    }

    /// Call `mcp__server__tool`: (ok, text). Server-side errors come back as ok = false.
    pub async fn call(&self, full: &str, args: Value) -> (bool, String) {
        let mut st = self.state.lock().await;
        let Some(t) = st.tools.as_ref().and_then(|ts| ts.iter().find(|t| t.full == full).cloned()) else {
            return (false, format!("unknown MCP tool '{full}'"));
        };
        let c = match self.client(&mut st, &t.server).await {
            Ok(c) => c,
            Err(e) => return (false, format!("MCP server {} unavailable: {e:#}", t.server)),
        };
        drop(st);
        match c.call_tool(&t.tool, args).await {
            Ok(r) if r.is_error => (false, if r.text.is_empty() { "the MCP tool reported an error".into() } else { r.text }),
            Ok(r) => (true, r.text),
            Err(e) => (false, format!("{e:#}")),
        }
    }

    /// Stop every started server (also happens when the hub is dropped).
    pub async fn shutdown(&self) {
        let mut st = self.state.lock().await;
        st.clients.clear();
        st.tools = None;
        for i in self.info.lock().values_mut() {
            i.started = false;
        }
    }
}
