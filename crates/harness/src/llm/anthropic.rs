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
        ("claude-fable-5-1", 10.0, 50.0),
        ("claude-fable-5", 10.0, 50.0),
        ("claude-opus-5-5", 4.0, 20.0),
        ("claude-opus-5", 5.0, 25.0),
        ("claude-opus-4-8", 5.0, 25.0),
        ("claude-opus-4-7", 5.0, 25.0),
        ("claude-opus-4-6", 5.0, 25.0),
        ("claude-sonnet-5", 2.0, 10.0),
        ("claude-sonnet-4-6", 3.0, 15.0),
        ("claude-haiku-4-5", 1.0, 5.0),
    ];
    table.iter().find(|(id, _, _)| *id == m).map(|(_, i, o)| (*i, *o))
}

fn to_wire(msgs: &[Message]) -> (String, Vec<serde_json::Value>) {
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
            Role::User => out.push(json!({"role": "user", "content": [{"type": "text", "text": m.content}]})),
            Role::Assistant => {
                let content = if let Some(raw) = &m.raw {
                    raw.clone()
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
    (system, out)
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

    async fn chat(&self, req: &ChatRequest, on_delta: Delta<'_>) -> std::result::Result<ChatResponse, ProviderError> {
        let Some(key) = &self.key else {
            return Err(ProviderError { status: None, retryable: false, retry_after_ms: None, auth: true, message: "no Anthropic API key: enter one in the app or set ANTHROPIC_API_KEY".into() });
        };
        let t0 = Instant::now();
        let (system, messages) = to_wire(&req.messages);
        let mut body = json!({
            "model": req.model,
            "max_tokens": req.max_tokens.max(1024),
            "messages": messages,
            "stream": true,
        });
        if !system.is_empty() {
            body["system"] = json!(system);
        }
        if !req.tools.is_empty() {
            body["tools"] = json!(req
                .tools
                .iter()
                .map(|t| json!({"name": t.name, "description": t.description, "input_schema": t.parameters, "eager_input_streaming": true}))
                .collect::<Vec<_>>());
        }
        let resp = self
            .http
            .post(format!("{}/v1/messages", self.base))
            .header("x-api-key", key)
            .header("anthropic-version", "2023-06-01")
            .json(&body)
            .send()
            .await
            .map_err(ProviderError::network)?;
        let status = resp.status().as_u16();
        if status != 200 {
            let ra = retry_after(resp.headers());
            let text = resp.text().await.unwrap_or_default();
            return Err(ProviderError::from_status(status, text, ra));
        }
        let mut out = ChatResponse::default();
        let mut blocks: Vec<serde_json::Value> = Vec::new();
        let mut partial: Vec<String> = Vec::new();
        let mut sse = SseParser::new();
        let mut stream = resp.bytes_stream();
        let mut first = true;
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(ProviderError::network)?;
            for data in sse.push(&chunk) {
                let Ok(v) = serde_json::from_str::<serde_json::Value>(&data) else { continue };
                match v["type"].as_str().unwrap_or("") {
                    "message_start" => {
                        out.usage.input_tokens = v["message"]["usage"]["input_tokens"].as_u64().unwrap_or(0)
                            + v["message"]["usage"]["cache_read_input_tokens"].as_u64().unwrap_or(0)
                            + v["message"]["usage"]["cache_creation_input_tokens"].as_u64().unwrap_or(0);
                    }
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
                            continue;
                        }
                        let d = &v["delta"];
                        match d["type"].as_str().unwrap_or("") {
                            "text_delta" => {
                                let t = d["text"].as_str().unwrap_or("");
                                if first {
                                    out.ttft_ms = t0.elapsed().as_millis() as u64;
                                    first = false;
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
                        if let Some(o) = v["usage"]["output_tokens"].as_u64() {
                            out.usage.output_tokens = o;
                        }
                    }
                    "error" => {
                        let t = v["error"]["type"].as_str().unwrap_or("error");
                        let retryable = t == "overloaded_error" || t == "api_error" || t == "rate_limit_error";
                        return Err(ProviderError { status: None, retryable, retry_after_ms: None, auth: false, message: format!("{t}: {}", v["error"]["message"]) });
                    }
                    _ => {}
                }
            }
        }
        for b in &blocks {
            if b["type"] == "tool_use" {
                out.tool_calls.push(ToolCall { id: b["id"].as_str().unwrap_or("").into(), name: b["name"].as_str().unwrap_or("").into(), args: b["input"].clone() });
            }
        }
        if out.stop == "refusal" {
            out.text.push_str("\n[the model declined this request]");
        }
        out.raw = Some(json!(blocks.into_iter().filter(|b| !b.is_null()).collect::<Vec<_>>()));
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
        let (sys, wire) = to_wire(&msgs);
        assert_eq!(sys, "sys");
        assert_eq!(wire.len(), 3);
        assert_eq!(wire[2]["content"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn prices_known() {
        assert_eq!(anthropic_price("claude-opus-5"), Some((5.0, 25.0)));
        assert_eq!(anthropic_price("nope"), None);
    }
}
