//! Anthropic Messages API over raw HTTP with SSE streaming and native tool use.
//! Assistant content blocks (including thinking blocks and their signatures)
//! are kept verbatim and replayed unchanged on the next turn.

use super::*;
use futures::StreamExt;
use serde_json::json;
use std::time::Instant;

pub const DEFAULT_MODEL: &str = "claude-opus-5";

pub struct Anthropic {
    base: String,
    key: Option<String>,
    http: reqwest::Client,
}

impl Anthropic {
    pub fn new(base: Option<String>, key: Option<String>) -> Result<Anthropic> {
        let key = key.filter(|k| !k.is_empty()).or_else(|| std::env::var("ANTHROPIC_API_KEY").ok());
        Ok(Anthropic { base: base.unwrap_or_else(|| "https://api.anthropic.com".into()).trim_end_matches('/').to_string(), key, http: http_client() })
    }
}

/// First-party list prices, $ per million tokens (input, output).
pub fn anthropic_price(model: &str) -> Option<(f64, f64)> {
    let m = model.trim();
    let table: &[(&str, f64, f64)] = &[
        ("claude-fable-5-2", 8.0, 40.0),
        ("claude-fable-5-1", 10.0, 50.0),
        ("claude-fable-5", 10.0, 50.0),
        ("claude-opus-5-5", 4.0, 20.0),
        ("claude-opus-5", 5.0, 25.0),
        ("claude-opus-4-8", 5.0, 25.0),
        ("claude-opus-4-7", 5.0, 25.0),
        ("claude-opus-4-6", 5.0, 25.0),
        ("claude-sonnet-5-5", 2.0, 10.0),
        ("claude-sonnet-5", 2.0, 10.0),
        ("claude-sonnet-4-6", 3.0, 15.0),
        ("claude-haiku-5-5", 0.10, 0.50),
        ("claude-haiku-4-5", 1.0, 5.0),
    ];
    table.iter().find(|(id, _, _)| *id == m).map(|(_, i, o)| (*i, *o))
}

/// Prompt-cache multipliers on the base input price: reads cost 0.1x, and
/// 5-minute (ephemeral) cache writes cost 1.25x.
pub const CACHE_READ_MULT: f64 = 0.1;
pub const CACHE_WRITE_MULT: f64 = 1.25;

/// Full price row for an Anthropic model, cache rates included. Rows that
/// lack cache rates get Anthropic's standard multipliers.
pub fn anthropic_model_price(model: &str) -> Option<pricing::ModelPrice> {
    let p = pricing::price_for("anthropic", model).or_else(|| anthropic_price(model).map(|(input, output)| pricing::ModelPrice { input, output, cache_read: None, cache_write: None }))?;
    Some(pricing::ModelPrice { cache_read: p.cache_read.or(Some(p.input * CACHE_READ_MULT)), cache_write: p.cache_write.or(Some(p.input * CACHE_WRITE_MULT)), ..p })
}

/// Anthropic accepts at most this many `cache_control` breakpoints per request.
pub const MAX_CACHE_BREAKPOINTS: usize = 4;

fn ephemeral() -> serde_json::Value {
    json!({"type": "ephemeral"})
}

/// Wire messages plus the indices of those that end a shared prefix (`Message::cache`).
fn to_wire(msgs: &[Message]) -> (String, Vec<serde_json::Value>, Vec<usize>) {
    let mut pinned = Vec::new();
    let mut system = String::new();
    let mut out: Vec<serde_json::Value> = Vec::new();
    for m in msgs {
        match m.role {
            Role::System => {
                if !system.is_empty() {
                    system.push_str("\n\n");
                }
                system.push_str(&m.content);
            }
            Role::User => {
                if m.cache {
                    pinned.push(out.len());
                }
                out.push(json!({"role": "user", "content": [{"type": "text", "text": m.content}]}))
            }
            Role::Assistant => {
                let content = if let Some(raw) = m.raw.as_ref().filter(|r| r.is_array()) {
                    // Replayed verbatim, minus any cache breakpoint: those are
                    // placed fresh on every request (see `build_body`).
                    let mut raw = raw.clone();
                    if let Some(blocks) = raw.as_array_mut() {
                        for b in blocks {
                            if let Some(o) = b.as_object_mut() {
                                o.remove("cache_control");
                            }
                        }
                    }
                    raw
                } else {
                    let mut blocks = Vec::new();
                    if !m.content.is_empty() {
                        blocks.push(json!({"type": "text", "text": m.content}));
                    }
                    for c in &m.tool_calls {
                        blocks.push(json!({"type": "tool_use", "id": c.id, "name": c.name, "input": c.args}));
                    }
                    json!(blocks)
                };
                out.push(json!({"role": "assistant", "content": content}));
            }
            Role::Tool => {
                let block = json!({"type": "tool_result", "tool_use_id": m.tool_call_id, "content": m.content});
                // All results for one assistant turn go in a single user message.
                if let Some(last) = out.last_mut() {
                    if last["role"] == "user" && last["content"].as_array().map(|a| a.iter().all(|b| b["type"] == "tool_result")).unwrap_or(false) {
                        last["content"].as_array_mut().unwrap().push(block);
                        continue;
                    }
                }
                out.push(json!({"role": "user", "content": [block]}));
            }
        }
    }
    (system, out, pinned)
}

/// Put a cache breakpoint on the last content block of a wire message that
/// can carry one (empty text blocks cannot). Returns whether one was placed.
fn mark_last_block(msg: &mut serde_json::Value) -> bool {
    if let Some(text) = msg["content"].as_str().map(String::from) {
        if text.is_empty() {
            return false;
        }
        msg["content"] = json!([{"type": "text", "text": text}]);
    }
    let Some(blocks) = msg["content"].as_array_mut() else { return false };
    for b in blocks.iter_mut().rev() {
        let empty_text = b["type"] == "text" && b["text"].as_str().map(str::is_empty).unwrap_or(true);
        if b.is_object() && !empty_text && b["type"] != "thinking" && b["type"] != "redacted_thinking" {
            b["cache_control"] = ephemeral();
            return true;
        }
    }
    false
}

/// The Messages API request body, with prompt-cache breakpoints.
///
/// The cached prefix is tools, then system, then messages, so breakpoints go
/// (in priority order) on the last tool definition, the system prompt, the
/// last block of the most recent user turn (a prompt or tool results), and the
/// last block of the user turn before it. Each agent step then reads the whole
/// previous conversation from the cache and writes only what the step added;
/// the fourth breakpoint keeps that hit even when one step adds more blocks
/// than the API's cache lookback covers. Never more than
/// [`MAX_CACHE_BREAKPOINTS`]; `tools` and `system` are omitted when empty.
pub fn build_body(req: &ChatRequest) -> serde_json::Value {
    let (system, mut messages, pinned) = to_wire(&req.messages);
    let mut left = MAX_CACHE_BREAKPOINTS;
    let mut body = json!({
        "model": req.model,
        "max_tokens": req.max_tokens.max(1024),
        "stream": true,
    });
    if !req.tools.is_empty() {
        let mut tools: Vec<serde_json::Value> = req.tools.iter().map(|t| json!({"name": t.name, "description": t.description, "input_schema": t.parameters, "eager_input_streaming": true})).collect();
        if let Some(last) = tools.last_mut() {
            last["cache_control"] = ephemeral();
            left -= 1;
        }
        body["tools"] = json!(tools);
    }
    if !system.is_empty() {
        body["system"] = json!([{"type": "text", "text": system, "cache_control": ephemeral()}]);
        left -= 1;
    }
    // Shared-prefix ends (the swarm goal message) come first: they are what
    // other agents hit, so they outrank the rolling per-conversation points.
    for &i in &pinned {
        if left > 0 && mark_last_block(&mut messages[i]) {
            left -= 1;
        }
    }
    let user_turns: Vec<usize> = messages.iter().enumerate().rev().filter(|(i, m)| m["role"] == "user" && !pinned.contains(i)).map(|(i, _)| i).take(2).collect();
    for i in user_turns {
        if left == 0 {
            break;
        }
        if mark_last_block(&mut messages[i]) {
            left -= 1;
        }
    }
    body["messages"] = json!(messages);
    body
}

/// Read an Anthropic `usage` object. `message_start` carries the prompt side
/// and `message_delta` cumulative totals, so a field only ever grows and one
/// an event leaves out keeps its value.
fn read_usage(u: &mut Usage, v: &serde_json::Value) {
    let set = |field: &mut u64, key: &str| {
        if let Some(n) = v[key].as_u64() {
            *field = (*field).max(n);
        }
    };
    set(&mut u.input_tokens, "input_tokens");
    set(&mut u.output_tokens, "output_tokens");
    set(&mut u.cache_read_tokens, "cache_read_input_tokens");
    set(&mut u.cache_write_tokens, "cache_creation_input_tokens");
}

/// Accumulates one streamed Messages API response from its SSE events.
struct Accum {
    out: ChatResponse,
    blocks: Vec<serde_json::Value>,
    partial: Vec<String>,
    first: bool,
}

impl Accum {
    fn new() -> Accum {
        Accum { out: ChatResponse::default(), blocks: Vec::new(), partial: Vec::new(), first: true }
    }

    fn push(&mut self, v: &serde_json::Value, t0: &Instant, on_delta: Delta<'_>) -> std::result::Result<(), ProviderError> {
        let (out, blocks, partial) = (&mut self.out, &mut self.blocks, &mut self.partial);
        match v["type"].as_str().unwrap_or("") {
            "message_start" => read_usage(&mut out.usage, &v["message"]["usage"]),
            "content_block_start" => {
                let i = v["index"].as_u64().unwrap_or(0) as usize;
                while blocks.len() <= i {
                    blocks.push(json!(null));
                    partial.push(String::new());
                }
                blocks[i] = v["content_block"].clone();
            }
            "content_block_delta" => {
                let i = v["index"].as_u64().unwrap_or(0) as usize;
                if i >= blocks.len() {
                    return Ok(());
                }
                let d = &v["delta"];
                match d["type"].as_str().unwrap_or("") {
                    "text_delta" => {
                        let t = d["text"].as_str().unwrap_or("");
                        if self.first {
                            out.ttft_ms = t0.elapsed().as_millis() as u64;
                            self.first = false;
                        }
                        let prev = blocks[i]["text"].as_str().unwrap_or("").to_string();
                        blocks[i]["text"] = json!(prev + t);
                        out.text.push_str(t);
                        on_delta(t);
                    }
                    "input_json_delta" => partial[i].push_str(d["partial_json"].as_str().unwrap_or("")),
                    "thinking_delta" => {
                        let prev = blocks[i]["thinking"].as_str().unwrap_or("").to_string();
                        blocks[i]["thinking"] = json!(prev + d["thinking"].as_str().unwrap_or(""));
                    }
                    "signature_delta" => {
                        let prev = blocks[i]["signature"].as_str().unwrap_or("").to_string();
                        blocks[i]["signature"] = json!(prev + d["signature"].as_str().unwrap_or(""));
                    }
                    _ => {}
                }
            }
            "content_block_stop" => {
                let i = v["index"].as_u64().unwrap_or(0) as usize;
                if i < blocks.len() && blocks[i]["type"] == "tool_use" {
                    let raw = std::mem::take(&mut partial[i]);
                    let input = if raw.trim().is_empty() { json!({}) } else { serde_json::from_str(&raw).unwrap_or(json!({"_invalid_json": raw})) };
                    blocks[i]["input"] = input;
                }
            }
            "message_delta" => {
                if let Some(s) = v["delta"]["stop_reason"].as_str() {
                    out.stop = s.to_string();
                }
                read_usage(&mut out.usage, &v["usage"]);
            }
            "error" => {
                let t = v["error"]["type"].as_str().unwrap_or("error");
                let retryable = t == "overloaded_error" || t == "api_error" || t == "rate_limit_error";
                return Err(ProviderError { status: None, retryable, retry_after_ms: None, auth: false, message: format!("{t}: {}", v["error"]["message"]) });
            }
            _ => {}
        }
        Ok(())
    }

    fn finish(self) -> ChatResponse {
        let mut out = self.out;
        for b in &self.blocks {
            if b["type"] == "tool_use" {
                out.tool_calls.push(ToolCall { id: b["id"].as_str().unwrap_or("").into(), name: b["name"].as_str().unwrap_or("").into(), args: b["input"].clone() });
            }
        }
        if out.stop == "refusal" {
            out.text.push_str("\n[the model declined this request]");
        }
        out.raw = Some(json!(self.blocks.into_iter().filter(|b| !b.is_null()).collect::<Vec<_>>()));
        out
    }
}

#[async_trait::async_trait]
impl Provider for Anthropic {
    fn id(&self) -> &str {
        "anthropic"
    }
    fn kind(&self) -> &str {
        "anthropic"
    }
    fn price(&self, model: &str) -> Option<(f64, f64)> {
        pricing::io_price("anthropic", model).or_else(|| anthropic_price(model))
    }
    fn model_price(&self, model: &str) -> Option<pricing::ModelPrice> {
        anthropic_model_price(model)
    }

    async fn chat(&self, req: &ChatRequest, on_delta: Delta<'_>) -> std::result::Result<ChatResponse, ProviderError> {
        let Some(key) = &self.key else {
            return Err(ProviderError { status: None, retryable: false, retry_after_ms: None, auth: true, message: "no Anthropic API key: enter one in the app or set ANTHROPIC_API_KEY".into() });
        };
        let t0 = Instant::now();
        let body = build_body(req);
        let resp = self.http.post(format!("{}/v1/messages", self.base)).header("x-api-key", key).header("anthropic-version", "2023-06-01").json(&body).send().await.map_err(ProviderError::network)?;
        let status = resp.status().as_u16();
        if status != 200 {
            let ra = retry_after(resp.headers());
            let text = resp.text().await.unwrap_or_default();
            return Err(ProviderError::from_status(status, text, ra));
        }
        let mut acc = Accum::new();
        let mut sse = SseParser::new();
        let mut stream = resp.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(ProviderError::network)?;
            for data in sse.push(&chunk) {
                let Ok(v) = serde_json::from_str::<serde_json::Value>(&data) else { continue };
                acc.push(&v, &t0, on_delta)?;
            }
        }
        let mut out = acc.finish();
        out.total_ms = t0.elapsed().as_millis() as u64;
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_results_are_batched_into_one_user_turn() {
        let msgs = vec![
            Message::system("sys"),
            Message::user("hi"),
            Message::assistant("", vec![ToolCall { id: "a".into(), name: "read_file".into(), args: json!({}) }, ToolCall { id: "b".into(), name: "search".into(), args: json!({}) }], None),
            Message::tool("a", "one"),
            Message::tool("b", "two"),
        ];
        let (sys, wire, _) = to_wire(&msgs);
        assert_eq!(sys, "sys");
        assert_eq!(wire.len(), 3);
        assert_eq!(wire[2]["content"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn prices_known() {
        assert_eq!(anthropic_price("claude-opus-5"), Some((5.0, 25.0)));
        assert_eq!(anthropic_price("nope"), None);
    }

    fn tool(name: &str) -> ToolSpec {
        ToolSpec { name: name.into(), description: format!("{name} tool"), parameters: json!({"type": "object", "properties": {"path": {"type": "string"}}}) }
    }

    fn req(messages: Vec<Message>, tools: Vec<ToolSpec>) -> ChatRequest {
        ChatRequest { model: "claude-opus-5".into(), messages, tools, native_tools: true, temperature: None, seed: None, max_tokens: 4096, num_ctx: None }
    }

    fn call(id: &str) -> ToolCall {
        ToolCall { id: id.into(), name: "read_file".into(), args: json!({"path": id}) }
    }

    /// Every `cache_control` anywhere in the body.
    fn breakpoints(v: &serde_json::Value) -> usize {
        match v {
            serde_json::Value::Object(o) => o.iter().map(|(k, x)| usize::from(k == "cache_control") + breakpoints(x)).sum(),
            serde_json::Value::Array(a) => a.iter().map(breakpoints).sum(),
            _ => 0,
        }
    }

    fn cached(block: &serde_json::Value) -> bool {
        block["cache_control"] == json!({"type": "ephemeral"})
    }

    #[test]
    fn breakpoints_with_system_tools_and_multi_turn_conversation() {
        let msgs = vec![
            Message::system("you are a coding agent"),
            Message::user("fix the bug"),
            Message::assistant("looking", vec![call("a"), call("b")], None),
            Message::tool("a", "file a"),
            Message::tool("b", "file b"),
            Message::assistant("", vec![call("c")], None),
            Message::tool("c", "file c"),
        ];
        let b = build_body(&req(msgs, vec![tool("read_file"), tool("search"), tool("write_file")]));
        // Tools: only the last definition is a breakpoint.
        let tools = b["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 3);
        assert!(!cached(&tools[0]) && !cached(&tools[1]) && cached(&tools[2]));
        assert_eq!(tools[2]["name"], "write_file");
        // System prompt is a single cached text block.
        let sys = b["system"].as_array().unwrap();
        assert_eq!(sys.len(), 1);
        assert_eq!(sys[0]["type"], "text");
        assert_eq!(sys[0]["text"], "you are a coding agent");
        assert!(cached(&sys[0]));
        // Messages: user, assistant, user(results a, b), assistant, user(result c).
        let m = b["messages"].as_array().unwrap();
        assert_eq!(m.len(), 5);
        assert_eq!(m[4]["role"], "user");
        let last = m[4]["content"].as_array().unwrap();
        assert_eq!(last.last().unwrap()["type"], "tool_result");
        assert!(cached(last.last().unwrap()), "most recent tool-result turn is cached");
        // The previous user turn keeps its breakpoint (the last turn's cache write point).
        let prev = m[2]["content"].as_array().unwrap();
        assert!(!cached(&prev[0]) && cached(&prev[1]));
        // Nothing else carries one.
        assert!(!cached(&m[0]["content"][0]));
        assert_eq!(breakpoints(&m[1]) + breakpoints(&m[3]), 0);
        assert_eq!(breakpoints(&b), MAX_CACHE_BREAKPOINTS);
        assert_eq!(b["stream"], true);
        assert_eq!(b["max_tokens"], 4096);
    }

    #[test]
    fn breakpoint_on_latest_plain_user_message() {
        let msgs = vec![Message::system("sys"), Message::user("first"), Message::assistant("ok", vec![], None), Message::user("second")];
        let b = build_body(&req(msgs, vec![tool("read_file")]));
        let m = b["messages"].as_array().unwrap();
        assert!(cached(&m[2]["content"][0]));
        assert_eq!(m[2]["content"][0]["text"], "second");
        assert!(cached(&m[0]["content"][0]));
        assert_eq!(breakpoints(&m[1]), 0);
    }

    #[test]
    fn no_tools_omits_tools_and_still_caches() {
        let msgs = vec![Message::system("sys"), Message::user("hi"), Message::assistant("", vec![call("a")], None), Message::tool("a", "out")];
        let b = build_body(&req(msgs, vec![]));
        assert!(b.get("tools").is_none(), "no empty tools array");
        assert!(cached(&b["system"][0]));
        let m = b["messages"].as_array().unwrap();
        assert!(cached(&m[2]["content"][0]));
        assert!(cached(&m[0]["content"][0]));
        assert_eq!(breakpoints(&b), 3);
    }

    #[test]
    fn no_system_and_no_tools_is_valid() {
        let b = build_body(&req(vec![Message::user("just this")], vec![]));
        assert!(b.get("system").is_none());
        assert!(b.get("tools").is_none());
        let m = b["messages"].as_array().unwrap();
        assert_eq!(m.len(), 1);
        assert_eq!(m[0]["content"][0]["text"], "just this");
        assert!(cached(&m[0]["content"][0]));
        assert_eq!(breakpoints(&b), 1);
        // Tools but no system prompt.
        let b = build_body(&req(vec![Message::user("x")], vec![tool("a")]));
        assert!(b.get("system").is_none());
        assert!(cached(&b["tools"][0]));
        assert_eq!(breakpoints(&b), 2);
    }

    #[test]
    fn empty_text_blocks_never_get_a_breakpoint() {
        let b = build_body(&req(vec![Message::user("real"), Message::assistant("ok", vec![], None), Message::user("")], vec![]));
        let m = b["messages"].as_array().unwrap();
        assert!(m[2]["content"][0].get("cache_control").is_none());
        assert!(cached(&m[0]["content"][0]));
        assert_eq!(breakpoints(&b), 1);
    }

    #[test]
    fn never_more_than_four_breakpoints() {
        for turns in 0..12 {
            for with_tools in [false, true] {
                for with_system in [false, true] {
                    let mut msgs = Vec::new();
                    if with_system {
                        msgs.push(Message::system("sys one"));
                        msgs.push(Message::system("sys two"));
                    }
                    msgs.push(Message::user("start"));
                    for t in 0..turns {
                        let ids: Vec<String> = (0..3).map(|k| format!("c{t}_{k}")).collect();
                        // Replayed raw content with a stray breakpoint must not count.
                        let raw = json!([{"type": "thinking", "thinking": "hm", "signature": "s"}, {"type": "text", "text": "go", "cache_control": {"type": "ephemeral"}}]);
                        let raw = if t % 2 == 0 { Some(raw) } else { None };
                        msgs.push(Message::assistant("go", ids.iter().map(|i| call(i)).collect(), raw));
                        for i in &ids {
                            msgs.push(Message::tool(i.as_str(), "result"));
                        }
                        if t % 3 == 2 {
                            msgs.push(Message::assistant("note", vec![], None));
                            msgs.push(Message::user("continue"));
                        }
                    }
                    let tools = if with_tools { (0..20).map(|i| tool(&format!("t{i}"))).collect() } else { vec![] };
                    let b = build_body(&req(msgs, tools));
                    let n = breakpoints(&b);
                    assert!(n <= MAX_CACHE_BREAKPOINTS, "{n} breakpoints (turns={turns}, tools={with_tools}, system={with_system})");
                    let expected = usize::from(with_tools) + usize::from(with_system) + if turns == 0 { 1 } else { 2 };
                    assert_eq!(n, expected, "turns={turns}, tools={with_tools}, system={with_system}");
                    // The newest user turn is always cached.
                    let m = b["messages"].as_array().unwrap();
                    let last_user = m.iter().rev().find(|x| x["role"] == "user").unwrap();
                    assert!(cached(last_user["content"].as_array().unwrap().last().unwrap()));
                    // Assistant turns never carry one.
                    assert!(m.iter().filter(|x| x["role"] == "assistant").all(|x| breakpoints(x) == 0));
                }
            }
        }
    }

    /// A Messages API stream as sent on the wire (event lines, a ping, CRLFs).
    const RECORDED: &str = "event: message_start\r\n\
data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_01\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-opus-5\",\"content\":[],\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{\"input_tokens\":12,\"cache_creation_input_tokens\":3000,\"cache_read_input_tokens\":45000,\"cache_creation\":{\"ephemeral_5m_input_tokens\":3000,\"ephemeral_1h_input_tokens\":0},\"output_tokens\":1,\"service_tier\":\"standard\"}}}\r\n\r\n\
event: content_block_start\r\n\
data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\r\n\r\n\
event: ping\r\n\
data: {\"type\": \"ping\"}\r\n\r\n\
event: content_block_delta\r\n\
data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Reading \"}}\r\n\r\n\
event: content_block_delta\r\n\
data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"the file.\"}}\r\n\r\n\
event: content_block_stop\r\n\
data: {\"type\":\"content_block_stop\",\"index\":0}\r\n\r\n\
event: content_block_start\r\n\
data: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_01\",\"name\":\"read_file\",\"input\":{}}}\r\n\r\n\
event: content_block_delta\r\n\
data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"path\\\": \"}}\r\n\r\n\
event: content_block_delta\r\n\
data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"\\\"src/lib.rs\\\"}\"}}\r\n\r\n\
event: content_block_stop\r\n\
data: {\"type\":\"content_block_stop\",\"index\":1}\r\n\r\n\
event: message_delta\r\n\
data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\",\"stop_sequence\":null},\"usage\":{\"input_tokens\":12,\"cache_creation_input_tokens\":3000,\"cache_read_input_tokens\":45000,\"output_tokens\":87}}\r\n\r\n\
event: message_stop\r\n\
data: {\"type\":\"message_stop\"}\r\n\r\n";

    fn replay(stream: &str, chunk: usize) -> (ChatResponse, String) {
        let mut sse = SseParser::new();
        let mut acc = Accum::new();
        let t0 = Instant::now();
        let seen = std::sync::Mutex::new(String::new());
        let cb = |s: &str| seen.lock().unwrap().push_str(s);
        for part in stream.as_bytes().chunks(chunk) {
            for data in sse.push(part) {
                acc.push(&serde_json::from_str(&data).unwrap(), &t0, &cb).unwrap();
            }
        }
        let text = seen.lock().unwrap().clone();
        (acc.finish(), text)
    }

    #[test]
    fn parses_cache_usage_from_recorded_stream() {
        for chunk in [7, 64, 4096] {
            let (r, seen) = replay(RECORDED, chunk);
            assert_eq!(r.usage, Usage { input_tokens: 12, output_tokens: 87, cache_read_tokens: 45000, cache_write_tokens: 3000 }, "chunk {chunk}");
            assert_eq!(r.usage.total_tokens(), 48099);
            assert_eq!(r.text, "Reading the file.");
            assert_eq!(seen, "Reading the file.");
            assert_eq!(r.stop, "tool_use");
            assert_eq!(r.tool_calls, vec![ToolCall { id: "toolu_01".into(), name: "read_file".into(), args: json!({"path": "src/lib.rs"}) }]);
            let raw = r.raw.unwrap();
            assert_eq!(raw.as_array().unwrap().len(), 2);
            assert_eq!(raw[1]["input"]["path"], "src/lib.rs");
        }
    }

    #[test]
    fn usage_from_message_start_survives_sparse_message_delta() {
        // Older streams: message_delta reports only output_tokens.
        let stream = "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":5,\"cache_read_input_tokens\":900,\"cache_creation_input_tokens\":0,\"output_tokens\":1}}}\n\n\
data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":40}}\n\n";
        let (r, _) = replay(stream, 4096);
        assert_eq!(r.usage, Usage { input_tokens: 5, output_tokens: 40, cache_read_tokens: 900, cache_write_tokens: 0 });
        // Cache counts that only arrive on message_delta are picked up too.
        let stream = "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":5,\"output_tokens\":1}}}\n\n\
data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":3,\"cache_creation_input_tokens\":2048,\"cache_read_input_tokens\":null}}\n\n";
        let (r, _) = replay(stream, 4096);
        assert_eq!(r.usage, Usage { input_tokens: 5, output_tokens: 3, cache_read_tokens: 0, cache_write_tokens: 2048 });
    }

    #[test]
    fn stream_error_event_is_reported() {
        let mut acc = Accum::new();
        let e = acc.push(&json!({"type": "error", "error": {"type": "overloaded_error", "message": "busy"}}), &Instant::now(), &|_| {}).unwrap_err();
        assert!(e.retryable);
    }

    #[test]
    fn cache_prices_known() {
        for m in ["claude-opus-5", "claude-sonnet-4-6", "claude-haiku-4-5", "claude-opus-5-5"] {
            let p = anthropic_model_price(m).unwrap_or_else(|| panic!("{m}"));
            let (r, w) = (p.cache_read.unwrap(), p.cache_write.unwrap());
            assert!(r > 0.0 && r < p.input, "{m}: cache read {r} vs input {}", p.input);
            assert!(w >= p.input, "{m}: cache write {w} vs input {}", p.input);
        }
        assert!(anthropic_model_price("nope").is_none());
        let a = Anthropic::new(None, Some("k".into())).unwrap();
        assert_eq!(a.model_price("claude-opus-5"), anthropic_model_price("claude-opus-5"));
    }

    #[test]
    fn cost_with_cache_tokens_is_lower_than_without() {
        let p = anthropic_model_price("claude-opus-5").unwrap();
        // One request: the same 48,012-token prompt, cached vs not.
        let with_cache = Usage { input_tokens: 12, output_tokens: 87, cache_read_tokens: 45000, cache_write_tokens: 3000 };
        let without = Usage { input_tokens: with_cache.prompt_tokens(), output_tokens: 87, ..Default::default() };
        assert_eq!(with_cache.total_tokens(), without.total_tokens());
        assert!(with_cache.cost_usd(&p) < without.cost_usd(&p), "{} vs {}", with_cache.cost_usd(&p), without.cost_usd(&p));
        // A 30-step agent loop whose prompt grows 2,000 tokens a step on a
        // 20,000-token prefix: each step reads the last step's prefix and writes the rest.
        let (mut cached, mut plain) = (Usage::default(), Usage::default());
        let mut prev = 0u64;
        for step in 0..30u64 {
            let prompt = 20_000 + 2_000 * step;
            cached += &Usage { input_tokens: 0, output_tokens: 300, cache_read_tokens: prev, cache_write_tokens: prompt - prev };
            plain += &Usage { input_tokens: prompt, output_tokens: 300, ..Default::default() };
            prev = prompt;
        }
        assert_eq!(cached.total_tokens(), plain.total_tokens());
        let (c, u) = (cached.cost_usd(&p), plain.cost_usd(&p));
        assert!(c < u * 0.25, "cached loop ${c:.2} vs uncached ${u:.2}");
    }
}
