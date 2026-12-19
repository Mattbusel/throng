//! Model providers behind one trait, plus the global request scheduler.

pub mod anthropic;
pub mod batch;
pub mod claude_lane;
pub mod codex_lane;
pub mod gemini;
pub mod ollama;
pub mod openai;
pub mod presets;
pub mod pricing;
pub mod sched;

pub use presets::{detect_from_env, preset, presets, Preset};

use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    System,
    User,
    Assistant,
    Tool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub args: serde_json::Value,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Message {
    pub role: Role,
    pub content: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<ToolCall>,
    /// For Role::Tool: which call this answers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    /// Provider-native assistant content (e.g. Anthropic thinking blocks with
    /// signatures) that must be replayed verbatim on the next turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw: Option<serde_json::Value>,
    /// Cache breakpoint: this message ends a prefix shared across requests
    /// (and across a swarm's agents), so providers with explicit prompt
    /// caching mark it. Never set on anything that differs per agent.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cache: bool,
}

impl Message {
    /// Mark this message as the end of a shared, cacheable prefix.
    pub fn cached(mut self) -> Message {
        self.cache = true;
        self
    }
    pub fn system(s: impl Into<String>) -> Message {
        Message { role: Role::System, content: s.into(), tool_calls: vec![], tool_call_id: None, raw: None, cache: false }
    }
    pub fn user(s: impl Into<String>) -> Message {
        Message { role: Role::User, content: s.into(), tool_calls: vec![], tool_call_id: None, raw: None, cache: false }
    }
    pub fn assistant(s: impl Into<String>, calls: Vec<ToolCall>, raw: Option<serde_json::Value>) -> Message {
        Message { role: Role::Assistant, content: s.into(), tool_calls: calls, tool_call_id: None, raw, cache: false }
    }
    pub fn tool(id: impl Into<String>, s: impl Into<String>) -> Message {
        Message { role: Role::Tool, content: s.into(), tool_calls: vec![], tool_call_id: Some(id.into()), raw: None, cache: false }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    pub parameters: serde_json::Value,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ChatRequest {
    pub model: String,
    pub messages: Vec<Message>,
    #[serde(default)]
    pub tools: Vec<ToolSpec>,
    /// Send tools natively (provider tool-calling) instead of the text protocol.
    #[serde(default)]
    pub native_tools: bool,
    pub temperature: Option<f32>,
    pub seed: Option<u64>,
    pub max_tokens: u32,
    /// Context window hint for local models.
    pub num_ctx: Option<u32>,
}

/// Token usage of one request (or a running sum of several).
///
/// `input_tokens` counts only uncached prompt tokens; prompt tokens served
/// from a provider's prompt cache are in `cache_read_tokens` and tokens
/// written to it in `cache_write_tokens`, so the four fields never overlap
/// and each is billed at its own rate (see [`pricing::cost_usd`]).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    #[serde(default)]
    pub cache_read_tokens: u64,
    #[serde(default)]
    pub cache_write_tokens: u64,
}

impl Usage {
    /// Every prompt token the model processed: uncached input plus cache reads and writes.
    pub fn prompt_tokens(&self) -> u64 {
        self.input_tokens + self.cache_read_tokens + self.cache_write_tokens
    }
    /// All tokens, cached or not, in and out.
    pub fn total_tokens(&self) -> u64 {
        self.prompt_tokens() + self.output_tokens
    }
    /// Cost in USD, with cache reads and writes at the model's cache rates when it has them.
    pub fn cost_usd(&self, price: &pricing::ModelPrice) -> f64 {
        pricing::cost_usd(price, self.input_tokens, self.output_tokens, self.cache_read_tokens, self.cache_write_tokens)
    }
}

/// Share of prompt tokens served from the provider's prompt cache:
/// `cache_read / (input + cache_read)`, summed over a swarm's agents. 0 when
/// nothing was sent.
pub fn prefix_cache_hit_ratio(input_tokens: u64, cache_read_tokens: u64) -> f64 {
    let d = input_tokens + cache_read_tokens;
    if d == 0 {
        0.0
    } else {
        cache_read_tokens as f64 / d as f64
    }
}

impl std::ops::AddAssign<&Usage> for Usage {
    fn add_assign(&mut self, o: &Usage) {
        self.input_tokens += o.input_tokens;
        self.output_tokens += o.output_tokens;
        self.cache_read_tokens += o.cache_read_tokens;
        self.cache_write_tokens += o.cache_write_tokens;
    }
}

impl std::ops::Add<&Usage> for Usage {
    type Output = Usage;
    fn add(mut self, o: &Usage) -> Usage {
        self += o;
        self
    }
}

impl<'a> std::iter::Sum<&'a Usage> for Usage {
    fn sum<I: Iterator<Item = &'a Usage>>(it: I) -> Usage {
        it.fold(Usage::default(), |a, u| a + u)
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ChatResponse {
    pub text: String,
    pub tool_calls: Vec<ToolCall>,
    pub usage: Usage,
    pub stop: String,
    pub raw: Option<serde_json::Value>,
    /// Time to first token.
    pub ttft_ms: u64,
    pub total_ms: u64,
    /// Provider-reported generation time (Ollama eval_duration), if any.
    pub decode_ms: Option<u64>,
}

/// Errors carry whether they are worth retrying.
#[derive(Debug)]
pub struct ProviderError {
    pub status: Option<u16>,
    pub retryable: bool,
    pub retry_after_ms: Option<u64>,
    pub auth: bool,
    pub message: String,
}

impl std::fmt::Display for ProviderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.status {
            Some(s) => write!(f, "HTTP {s}: {}", self.message),
            None => write!(f, "{}", self.message),
        }
    }
}

impl std::error::Error for ProviderError {}

impl ProviderError {
    pub fn from_status(status: u16, body: String, retry_after_ms: Option<u64>) -> ProviderError {
        ProviderError {
            status: Some(status),
            retryable: status == 429 || status == 408 || status == 409 || status >= 500,
            retry_after_ms,
            auth: status == 401 || status == 403,
            message: body.chars().take(600).collect(),
        }
    }
    pub fn network(e: impl std::fmt::Display) -> ProviderError {
        ProviderError { status: None, retryable: true, retry_after_ms: None, auth: false, message: e.to_string() }
    }
    pub fn fatal(e: impl std::fmt::Display) -> ProviderError {
        ProviderError { status: None, retryable: false, retry_after_ms: None, auth: false, message: e.to_string() }
    }
}

pub type Delta<'a> = &'a (dyn Fn(&str) + Send + Sync);

#[async_trait::async_trait]
pub trait Provider: Send + Sync {
    fn id(&self) -> &str;
    fn kind(&self) -> &str;
    /// Dollars per million (input, output) tokens for a model, if known.
    fn price(&self, model: &str) -> Option<(f64, f64)>;
    /// Full price row for a model, including prompt-cache read/write rates
    /// when the provider has them. Budget accounting uses this; the default
    /// has no cache rates, so cached tokens are billed at the input rate.
    fn model_price(&self, model: &str) -> Option<pricing::ModelPrice> {
        self.price(model).map(|(input, output)| pricing::ModelPrice { input, output, cache_read: None, cache_write: None })
    }
    async fn chat(&self, req: &ChatRequest, on_delta: Delta<'_>) -> std::result::Result<ChatResponse, ProviderError>;
    /// The provider cannot carry native tool calls: tools are described in
    /// the system prompt (the text protocol) and the model writes its calls as
    /// text. The claude-code lane is one: Claude Code runs with an empty tool
    /// allowlist (`--tools ""`), so the session's tools reach the model only
    /// through the prompt, and throng runs them in its own sandbox.
    fn text_tools(&self) -> bool {
        false
    }
    async fn list_models(&self) -> Result<Vec<String>> {
        Ok(vec![])
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProviderConfig {
    /// "ollama" | "openai" | "anthropic"
    pub kind: String,
    pub base_url: Option<String>,
    /// Key entered in the app; falls back to the provider's standard env var.
    #[serde(default, skip_serializing)]
    pub api_key: Option<String>,
    pub model: String,
    /// Max concurrent requests to this provider.
    pub concurrency: Option<usize>,
    /// Requests per minute cap.
    pub rpm: Option<u32>,
    /// User-supplied prices for OpenAI-compatible endpoints ($/Mtok in, out).
    pub price_in: Option<f64>,
    pub price_out: Option<f64>,
}

impl ProviderConfig {
    pub fn ollama(model: &str) -> ProviderConfig {
        ProviderConfig { kind: "ollama".into(), base_url: None, api_key: None, model: model.into(), concurrency: None, rpm: None, price_in: None, price_out: None }
    }
}

/// A new folder for one plan-lane call (`claude -p`, `codex exec`): a random
/// name under the temp directory, never a folder that already exists, and
/// private to the user. On Unix it is created 0700 (tempfile's default is the
/// umask's, usually 0755); on Windows the temp directory is per-user.
pub(crate) fn private_tempdir(prefix: &str) -> std::io::Result<tempfile::TempDir> {
    let mut b = tempfile::Builder::new();
    b.prefix(prefix);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        b.permissions(std::fs::Permissions::from_mode(0o700));
    }
    b.tempdir()
}

pub fn build_provider(cfg: &ProviderConfig) -> Result<Arc<dyn Provider>> {
    // A registered instance stands in for its kind, built-in kinds included,
    // so tests can script a `claude-code` lane without a Claude Code process.
    if let Some(p) = registered(&cfg.kind) {
        return Ok(p);
    }
    Ok(match cfg.kind.as_str() {
        "ollama" => Arc::new(ollama::Ollama::new(cfg.base_url.clone())),
        "openai" => Arc::new(openai::OpenAi::new(cfg.base_url.clone(), cfg.api_key.clone(), cfg.price_in.zip(cfg.price_out))?),
        "anthropic" => Arc::new(anthropic::Anthropic::new(cfg.base_url.clone(), cfg.api_key.clone())?),
        "gemini" => Arc::new(gemini::Gemini::new(cfg.base_url.clone(), cfg.api_key.clone())?),
        "claude-code" => Arc::new(claude_lane::ClaudeCodeLane),
        "codex" => Arc::new(codex_lane::CodexLane),
        k if presets::preset(k).is_some() => {
            let p = presets::preset(k).unwrap();
            let key = p.resolve_key(cfg.api_key.as_deref(), &|e| std::env::var(e).ok());
            let headers = p.headers.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect();
            Arc::new(openai::OpenAi::with_options(p.name, p.resolve_base(cfg), key, cfg.price_in.zip(cfg.price_out), headers))
        }
        k => anyhow::bail!("unknown provider kind '{k}' (use ollama, openai, anthropic, gemini, claude-code or codex)"),
    })
}

fn registry() -> &'static parking_lot::Mutex<std::collections::HashMap<String, Arc<dyn Provider>>> {
    static R: std::sync::OnceLock<parking_lot::Mutex<std::collections::HashMap<String, Arc<dyn Provider>>>> = std::sync::OnceLock::new();
    R.get_or_init(Default::default)
}

/// Does a provider kind take its tools through the text protocol (see
/// [`Provider::text_tools`])? A registered instance (a scripted test lane)
/// answers for its kind; otherwise only the claude-code lane does.
pub fn text_tools_kind(kind: &str) -> bool {
    match registered(kind) {
        Some(p) => p.text_tools(),
        None => kind == "claude-code",
    }
}

/// Native tool calls for a provider kind, given its `native_tools` setting
/// (None when unset) and the default for other kinds. A text-protocol lane is
/// never native, whatever the setting or another role's choice says: it cannot
/// carry native calls (the claude-code lane passes the request's tools
/// nowhere), so a native request would leave the model with no tools at all.
pub fn native_tools_for(kind: &str, setting: Option<bool>, default: bool) -> bool {
    !text_tools_kind(kind) && setting.unwrap_or(default)
}

/// Register a provider instance under a kind name, so `build_provider`
/// (and every swarm) can use it: embedders, plugins and scripted test providers.
pub fn register_provider(kind: &str, p: Arc<dyn Provider>) {
    registry().lock().insert(kind.to_string(), p);
}

fn registered(kind: &str) -> Option<Arc<dyn Provider>> {
    registry().lock().get(kind).cloned()
}

/// How long one model call may take, from a `THRONG_MODEL_TIMEOUT_S` value:
/// unset or unreadable is 900 s, 0 is no limit. A router worker runs its task
/// sessions with 0: their calls wait behind a shared model at the coordinator,
/// which can take longer than an hour, and the link to the coordinator has its
/// own liveness checks.
pub fn model_call_timeout(v: Option<&str>) -> Option<std::time::Duration> {
    match v.and_then(|v| v.trim().parse::<u64>().ok()) {
        Some(0) => None,
        Some(n) => Some(std::time::Duration::from_secs(n)),
        None => Some(std::time::Duration::from_secs(900)),
    }
}

/// How many times a failed model call is retried when the failure is
/// transient, from a `THRONG_MODEL_RETRIES` value: unset or unreadable is 5,
/// 0 is no limit (router worker sessions: a busy or restarting model server
/// never ends the session).
pub fn model_retries(v: Option<&str>) -> Option<u32> {
    match v.and_then(|v| v.trim().parse::<u32>().ok()) {
        Some(0) => None,
        Some(n) => Some(n),
        None => Some(5),
    }
}

pub(crate) fn http_client() -> reqwest::Client {
    let mut b = reqwest::Client::builder().connect_timeout(std::time::Duration::from_secs(10)).pool_max_idle_per_host(256);
    if let Some(t) = model_call_timeout(std::env::var("THRONG_MODEL_TIMEOUT_S").ok().as_deref()) {
        b = b.timeout(t);
    }
    b.build().expect("http client")
}

pub(crate) fn retry_after(h: &reqwest::header::HeaderMap) -> Option<u64> {
    h.get("retry-after").and_then(|v| v.to_str().ok()).and_then(|s| s.trim().parse::<f64>().ok()).map(|s| (s * 1000.0) as u64)
}

/// Split a byte stream into SSE `data:` payloads.
pub(crate) struct SseParser {
    buf: String,
}

impl SseParser {
    pub fn new() -> SseParser {
        SseParser { buf: String::new() }
    }
    pub fn push(&mut self, chunk: &[u8]) -> Vec<String> {
        self.buf.push_str(&String::from_utf8_lossy(chunk));
        let mut out = Vec::new();
        loop {
            let norm = self.buf.replace("\r\n", "\n");
            if norm.len() != self.buf.len() {
                self.buf = norm;
            }
            let Some(i) = self.buf.find("\n\n") else { break };
            let event: String = self.buf[..i].to_string();
            self.buf.drain(..i + 2);
            let mut data = String::new();
            for line in event.lines() {
                if let Some(d) = line.strip_prefix("data:") {
                    if !data.is_empty() {
                        data.push('\n');
                    }
                    data.push_str(d.strip_prefix(' ').unwrap_or(d));
                }
            }
            if !data.is_empty() {
                out.push(data);
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sse_split_across_chunks() {
        let mut p = SseParser::new();
        assert!(p.push(b"event: a\ndata: {\"x\"").is_empty());
        let v = p.push(b":1}\n\ndata: [DONE]\r\n\r\n");
        assert_eq!(v, vec!["{\"x\":1}".to_string(), "[DONE]".to_string()]);
    }

    #[test]
    fn usage_sums_include_cache_tokens() {
        let a = Usage { input_tokens: 10, output_tokens: 5, cache_read_tokens: 100, cache_write_tokens: 20 };
        let b = Usage { input_tokens: 1, output_tokens: 2, cache_read_tokens: 3, cache_write_tokens: 4 };
        let s: Usage = [a.clone(), b.clone()].iter().sum();
        assert_eq!(s, Usage { input_tokens: 11, output_tokens: 7, cache_read_tokens: 103, cache_write_tokens: 24 });
        assert_eq!(a.prompt_tokens(), 130);
        assert_eq!(a.total_tokens(), 135);
        let mut c = a.clone();
        c += &b;
        assert_eq!(c, s);
    }

    #[test]
    fn usage_deserializes_without_cache_fields() {
        let u: Usage = serde_json::from_str(r#"{"input_tokens":3,"output_tokens":4}"#).unwrap();
        assert_eq!(u, Usage { input_tokens: 3, output_tokens: 4, ..Default::default() });
    }

    #[test]
    fn default_model_price_has_no_cache_rates() {
        let p = claude_lane::ClaudeCodeLane.model_price("x");
        assert!(p.is_none());
        struct Fixed;
        #[async_trait::async_trait]
        impl Provider for Fixed {
            fn id(&self) -> &str {
                "fixed"
            }
            fn kind(&self) -> &str {
                "test"
            }
            fn price(&self, _m: &str) -> Option<(f64, f64)> {
                Some((2.0, 8.0))
            }
            async fn chat(&self, _r: &ChatRequest, _d: Delta<'_>) -> std::result::Result<ChatResponse, ProviderError> {
                Ok(ChatResponse::default())
            }
        }
        assert_eq!(Fixed.model_price("m"), Some(pricing::ModelPrice { input: 2.0, output: 8.0, cache_read: None, cache_write: None }));
    }
}
