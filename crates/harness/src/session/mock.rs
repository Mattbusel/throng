//! A scripted provider: replays canned replies (text and tool calls) so
//! sessions and swarms can be tested end to end without a model. Each script
//! is picked by a substring of the request's system prompt (the lead, a
//! swarm agent such as "agent w-0", the compactor), so one provider can
//! drive a lead and its swarm workers at once.

use crate::llm::{ChatRequest, ChatResponse, Delta, Provider, ProviderError, ToolCall, Usage};
use parking_lot::Mutex;
use serde_json::Value;
use std::collections::VecDeque;
use std::sync::Arc;

pub struct Scripted {
    kind: String,
    scripts: Mutex<Vec<(String, VecDeque<ChatResponse>)>>,
    /// Every request received, in order.
    pub requests: Mutex<Vec<ChatRequest>>,
    seq: std::sync::atomic::AtomicU64,
    /// Prompt tokens reported per call (to exercise compaction and cost).
    pub prompt_tokens: std::sync::atomic::AtomicU64,
    /// Delay before each reply, in ms (to exercise interrupts).
    pub delay_ms: std::sync::atomic::AtomicU64,
    /// Report cache reads for a prefix (system + cache-marked messages) seen before.
    pub simulate_cache: std::sync::atomic::AtomicBool,
    /// Behave like a text-protocol lane (the claude-code lane): tools come in
    /// the prompt and calls are written as text (see `Provider::text_tools`).
    pub text_tools: std::sync::atomic::AtomicBool,
    seen_prefixes: Mutex<std::collections::HashSet<String>>,
}

/// A reply with text only (ends the lead's turn).
pub fn reply(text: &str) -> ChatResponse {
    ChatResponse { text: text.to_string(), stop: "end_turn".into(), ..Default::default() }
}

/// A reply that calls one tool.
pub fn call(name: &str, args: Value) -> ChatResponse {
    calls("", vec![(name, args)])
}

/// A reply with text and several tool calls.
pub fn calls(text: &str, cs: Vec<(&str, Value)>) -> ChatResponse {
    ChatResponse {
        text: text.to_string(),
        tool_calls: cs.into_iter().enumerate().map(|(i, (n, a))| ToolCall { id: format!("tc{i}"), name: n.to_string(), args: a }).collect(),
        stop: "tool_use".into(),
        ..Default::default()
    }
}

impl Scripted {
    /// Create and register under `kind` so `build_provider` (sessions and swarms) finds it.
    pub fn register(kind: &str) -> Arc<Scripted> {
        let s = Arc::new(Scripted {
            kind: kind.to_string(),
            scripts: Mutex::new(Vec::new()),
            requests: Mutex::new(Vec::new()),
            seq: Default::default(),
            prompt_tokens: Default::default(),
            delay_ms: Default::default(),
            simulate_cache: Default::default(),
            text_tools: Default::default(),
            seen_prefixes: Default::default(),
        });
        crate::llm::register_provider(kind, s.clone());
        s
    }

    /// Replies for requests whose system prompt contains `matcher` ("" matches all).
    pub fn script(&self, matcher: &str, replies: Vec<ChatResponse>) {
        self.scripts.lock().push((matcher.to_string(), replies.into_iter().collect()));
    }

    pub fn remaining(&self, matcher: &str) -> usize {
        self.scripts.lock().iter().filter(|s| s.0 == matcher).map(|s| s.1.len()).sum()
    }
}

/// Register scripted providers from JSON, for end-to-end tests of front ends
/// (the VS Code extension's CI test runs `throng serve` with
/// `THRONG_TEST_SCRIPT=<file>`). Shape:
/// `{"kind": "mock-ci", "delay_ms": 0, "scripts": [{"match": "", "replies": [{"text": "..", "calls": [{"name": "read_file", "args": {..}}]}]}]}`.
/// The kind must start with `mock` so session model specs accept it.
/// `"text_tools": true` makes it a text-protocol lane like claude-code: its
/// replies carry their tool calls as text markup.
pub fn register_json(text: &str) -> anyhow::Result<Arc<Scripted>> {
    let v: Value = serde_json::from_str(text)?;
    let kind = v.get("kind").and_then(|k| k.as_str()).unwrap_or("mock-test");
    if !kind.starts_with("mock") {
        anyhow::bail!("scripted provider kind must start with 'mock' (got '{kind}')");
    }
    let s = Scripted::register(kind);
    s.delay_ms.store(v.get("delay_ms").and_then(|d| d.as_u64()).unwrap_or(0), std::sync::atomic::Ordering::Relaxed);
    s.text_tools.store(v.get("text_tools").and_then(|d| d.as_bool()).unwrap_or(false), std::sync::atomic::Ordering::Relaxed);
    for sc in v.get("scripts").and_then(|x| x.as_array()).cloned().unwrap_or_default() {
        let matcher = sc.get("match").and_then(|m| m.as_str()).unwrap_or("");
        let replies = sc
            .get("replies")
            .and_then(|r| r.as_array())
            .cloned()
            .unwrap_or_default()
            .iter()
            .map(|r| {
                let text = r.get("text").and_then(|t| t.as_str()).unwrap_or("");
                let cs: Vec<(String, Value)> = r
                    .get("calls")
                    .and_then(|c| c.as_array())
                    .cloned()
                    .unwrap_or_default()
                    .iter()
                    .filter_map(|c| Some((c.get("name")?.as_str()?.to_string(), c.get("args").cloned().unwrap_or(Value::Object(Default::default())))))
                    .collect();
                if cs.is_empty() {
                    reply(text)
                } else {
                    calls(text, cs.iter().map(|(n, a)| (n.as_str(), a.clone())).collect())
                }
            })
            .collect();
        s.script(matcher, replies);
    }
    Ok(s)
}

/// Test hook: when `THRONG_TEST_SCRIPT` names a JSON file, register the
/// scripted provider it describes. Returns the kind registered.
pub fn register_from_env() -> Option<String> {
    let path = std::env::var("THRONG_TEST_SCRIPT").ok().filter(|p| !p.trim().is_empty())?;
    match std::fs::read_to_string(&path).map_err(anyhow::Error::from).and_then(|t| register_json(&t)) {
        Ok(s) => Some(s.kind.clone()),
        Err(e) => {
            eprintln!("throng: THRONG_TEST_SCRIPT {path}: {e:#}");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn json_scripts_register() {
        let s = super::register_json(r#"{"kind":"mock-json","scripts":[{"match":"","replies":[{"text":"hi","calls":[{"name":"todo","args":{"items":[]}}]},{"text":"done"}]}]}"#).unwrap();
        assert_eq!(s.remaining(""), 2);
        assert!(super::register_json(r#"{"kind":"openai"}"#).is_err());
    }
}

#[async_trait::async_trait]
impl Provider for Scripted {
    fn id(&self) -> &str {
        &self.kind
    }
    fn kind(&self) -> &str {
        &self.kind
    }
    fn price(&self, _model: &str) -> Option<(f64, f64)> {
        None
    }
    fn text_tools(&self) -> bool {
        self.text_tools.load(std::sync::atomic::Ordering::Relaxed)
    }
    async fn chat(&self, req: &ChatRequest, on_delta: Delta<'_>) -> Result<ChatResponse, ProviderError> {
        self.requests.lock().push(req.clone());
        let d = self.delay_ms.load(std::sync::atomic::Ordering::Relaxed);
        if d > 0 {
            tokio::time::sleep(std::time::Duration::from_millis(d)).await;
        }
        // Scripts match the system prompt or, for swarm agents, the per-agent
        // message that follows the shared prefix (the agent's id and task).
        let system = req.messages.iter().take(3).map(|m| m.content.as_str()).collect::<Vec<_>>().join("\n");
        let next = {
            let mut sc = self.scripts.lock();
            sc.iter_mut().find(|(m, q)| !q.is_empty() && (m.is_empty() || system.contains(m.as_str()))).and_then(|(_, q)| q.pop_front())
        };
        let mut r = next.unwrap_or_else(|| reply("(script exhausted)"));
        let n = self.seq.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        for (i, c) in r.tool_calls.iter_mut().enumerate() {
            c.id = format!("c{n}_{i}");
        }
        let chars: Vec<char> = r.text.chars().collect();
        for chunk in chars.chunks(7) {
            on_delta(&chunk.iter().collect::<String>());
        }
        let prompt = match self.prompt_tokens.load(std::sync::atomic::Ordering::Relaxed) {
            0 => req.messages.iter().map(|m| m.content.len() as u64).sum::<u64>() / 4,
            p => p,
        };
        r.usage = Usage { input_tokens: prompt, output_tokens: 50, ..Default::default() };
        if self.simulate_cache.load(std::sync::atomic::Ordering::Relaxed) {
            // A prefix cache: the system prompt plus the leading cache-marked
            // messages. A prefix seen before is read from the cache, once.
            let n_prefix = req.messages.iter().take_while(|m| m.role == crate::llm::Role::System || m.cache).count();
            let prefix: String = req.messages.iter().take(n_prefix).map(|m| m.content.as_str()).collect::<Vec<_>>().join("\u{1}");
            let ptok = (req.messages.iter().take(n_prefix).map(|m| m.content.len() as u64).sum::<u64>() / 4).min(prompt);
            if n_prefix > 0 && !self.seen_prefixes.lock().insert(prefix) {
                r.usage.cache_read_tokens = ptok;
                r.usage.input_tokens = prompt - ptok;
            } else if n_prefix > 0 {
                r.usage.cache_write_tokens = ptok;
                r.usage.input_tokens = prompt - ptok;
            }
        }
        Ok(r)
    }
}
