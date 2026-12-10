//! Model providers behind one trait, plus the global request scheduler.

pub mod anthropic;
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
}

impl Message {
    pub fn system(s: impl Into<String>) -> Message {
        Message { role: Role::System, content: s.into(), tool_calls: vec![], tool_call_id: None, raw: None }
    }
    pub fn user(s: impl Into<String>) -> Message {
        Message { role: Role::User, content: s.into(), tool_calls: vec![], tool_call_id: None, raw: None }
    }
    pub fn assistant(s: impl Into<String>, calls: Vec<ToolCall>, raw: Option<serde_json::Value>) -> Message {
        Message { role: Role::Assistant, content: s.into(), tool_calls: calls, tool_call_id: None, raw }
    }
    pub fn tool(id: impl Into<String>, s: impl Into<String>) -> Message {
        Message { role: Role::Tool, content: s.into(), tool_calls: vec![], tool_call_id: Some(id.into()), raw: None }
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

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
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
    async fn chat(&self, req: &ChatRequest, on_delta: Delta<'_>) -> std::result::Result<ChatResponse, ProviderError>;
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

pub fn build_provider(cfg: &ProviderConfig) -> Result<Arc<dyn Provider>> {
    Ok(match cfg.kind.as_str() {
        "ollama" => Arc::new(ollama::Ollama::new(cfg.base_url.clone())),
        "openai" => Arc::new(openai::OpenAi::new(cfg.base_url.clone(), cfg.api_key.clone(), cfg.price_in.zip(cfg.price_out))?),
        "anthropic" => Arc::new(anthropic::Anthropic::new(cfg.base_url.clone(), cfg.api_key.clone())?),
        "gemini" => Arc::new(gemini::Gemini::new(cfg.base_url.clone(), cfg.api_key.clone())?),
        "claude-code" => Arc::new(ClaudeCodeLane),
        k if presets::preset(k).is_some() => {
            let p = presets::preset(k).unwrap();
            let key = p.resolve_key(cfg.api_key.as_deref(), &|e| std::env::var(e).ok());
            let headers = p.headers.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect();
            Arc::new(openai::OpenAi::with_options(p.name, p.resolve_base(cfg), key, cfg.price_in.zip(cfg.price_out), headers))
        }
        k if registered(k).is_some() => registered(k).unwrap(),
        k => anyhow::bail!("unknown provider kind '{k}' (use ollama, openai, anthropic, gemini or claude-code)"),
    })
}

fn registry() -> &'static parking_lot::Mutex<std::collections::HashMap<String, Arc<dyn Provider>>> {
    static R: std::sync::OnceLock<parking_lot::Mutex<std::collections::HashMap<String, Arc<dyn Provider>>>> = std::sync::OnceLock::new();
    R.get_or_init(Default::default)
}

/// Register a provider instance under a kind name, so `build_provider`
/// (and every swarm) can use it: embedders, plugins and scripted test providers.
pub fn register_provider(kind: &str, p: Arc<dyn Provider>) {
    registry().lock().insert(kind.to_string(), p);
}

fn registered(kind: &str) -> Option<Arc<dyn Provider>> {
    registry().lock().get(kind).cloned()
}

pub(crate) fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(10))
        .timeout(std::time::Duration::from_secs(900))
        .pool_max_idle_per_host(256)
        .build()
        .expect("http client")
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
}

/// Placeholder lane for `claude-code` swarms: those agents are Claude Code
/// processes that talk to Claude themselves (see crate::claude_code), so
/// nothing is ever sent through this lane.
struct ClaudeCodeLane;

#[async_trait::async_trait]
impl Provider for ClaudeCodeLane {
    fn id(&self) -> &str {
        "claude-code"
    }
    fn kind(&self) -> &str {
        "claude-code"
    }
    fn price(&self, _model: &str) -> Option<(f64, f64)> {
        None
    }
    async fn chat(&self, _req: &ChatRequest, _on_delta: Delta<'_>) -> std::result::Result<ChatResponse, ProviderError> {
        Err(ProviderError { status: None, retryable: false, retry_after_ms: None, auth: false, message: "claude-code agents run as Claude Code processes, not through a model lane".into() })
    }
}
