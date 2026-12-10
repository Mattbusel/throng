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
    async fn chat(&self, req: &ChatRequest, on_delta: Delta<'_>) -> Result<ChatResponse, ProviderError> {
        self.requests.lock().push(req.clone());
        let d = self.delay_ms.load(std::sync::atomic::Ordering::Relaxed);
        if d > 0 {
            tokio::time::sleep(std::time::Duration::from_millis(d)).await;
        }
        let system = req.messages.first().map(|m| m.content.clone()).unwrap_or_default();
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
        Ok(r)
    }
}
