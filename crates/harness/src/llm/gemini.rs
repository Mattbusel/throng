//! Google Gemini over raw HTTP (`streamGenerateContent?alt=sse`) with native function calling.

use super::*;
use futures::StreamExt;
use serde_json::{json, Value};
use std::time::Instant;

/// A listed row of the llm-prices registry (gemini-2.5-pro is retired there).
pub const DEFAULT_MODEL: &str = "gemini-3.1-pro-preview";
const DEFAULT_BASE: &str = "https://generativelanguage.googleapis.com/v1beta";

pub struct Gemini {
    base: String,
    key: Option<String>,
    http: reqwest::Client,
}

impl Gemini {
    pub fn new(base: Option<String>, key: Option<String>) -> Result<Gemini> {
        let key = key.filter(|k| !k.is_empty()).or_else(|| std::env::var("GEMINI_API_KEY").ok().filter(|k| !k.is_empty())).or_else(|| std::env::var("GOOGLE_API_KEY").ok().filter(|k| !k.is_empty()));
        Ok(Gemini { base: base.unwrap_or_else(|| DEFAULT_BASE.into()).trim_end_matches('/').to_string(), key, http: http_client() })
    }
}

/// List prices, $ per million tokens (input, output).
pub fn gemini_price(model: &str) -> Option<(f64, f64)> {
    let m = model.trim().trim_start_matches("models/");
    let table: &[(&str, f64, f64)] =
        &[("gemini-2.5-pro", 1.25, 10.0), ("gemini-2.5-flash-lite", 0.10, 0.40), ("gemini-2.5-flash", 0.30, 2.50), ("gemini-3-pro-preview", 2.0, 12.0), ("gemini-3.5-flash-lite", 0.30, 2.50)];
    table.iter().find(|(id, _, _)| *id == m).map(|(_, i, o)| (*i, *o))
}

/// Returns (system text, contents).
fn to_wire(msgs: &[Message]) -> (String, Vec<Value>) {
    let mut system = String::new();
    let mut out: Vec<Value> = Vec::new();
    // Gemini function responses are keyed by function name, not call id.
    let mut names: std::collections::HashMap<String, String> = Default::default();
    for m in msgs {
        match m.role {
            Role::System => {
                if !system.is_empty() {
                    system.push_str("\n\n");
                }
                system.push_str(&m.content);
            }
            Role::User => out.push(json!({"role": "user", "parts": [{"text": m.content}]})),
            Role::Assistant => {
                for c in &m.tool_calls {
                    names.insert(c.id.clone(), c.name.clone());
                }
                // Replay the model's own parts when we have them: Gemini 3
                // rejects function calls whose thought signatures are missing.
                if let Some(raw) = m.raw.as_ref().and_then(|r| r.get("gemini_parts")).and_then(|p| p.as_array()).filter(|a| !a.is_empty()) {
                    out.push(json!({"role": "model", "parts": raw}));
                    continue;
                }
                let mut parts = Vec::new();
                if !m.content.is_empty() {
                    parts.push(json!({"text": m.content}));
                }
                for c in &m.tool_calls {
                    names.insert(c.id.clone(), c.name.clone());
                    parts.push(json!({"functionCall": {"name": c.name, "args": c.args}}));
                }
                if parts.is_empty() {
                    parts.push(json!({"text": ""}));
                }
                out.push(json!({"role": "model", "parts": parts}));
            }
            Role::Tool => {
                let id = m.tool_call_id.clone().unwrap_or_default();
                let name = names.get(&id).cloned().unwrap_or(id);
                let part = json!({"functionResponse": {"name": name, "response": {"content": m.content}}});
                // Consecutive tool results share one user turn.
                if let Some(last) = out.last_mut() {
                    if last["role"] == "user" && last["parts"].as_array().map(|a| !a.is_empty() && a.iter().all(|p| p.get("functionResponse").is_some())).unwrap_or(false) {
                        last["parts"].as_array_mut().unwrap().push(part);
                        continue;
                    }
                }
                out.push(json!({"role": "user", "parts": [part]}));
            }
        }
    }
    (system, out)
}

fn build_body(req: &ChatRequest) -> Value {
    let (system, contents) = to_wire(&req.messages);
    let mut gen = json!({"maxOutputTokens": req.max_tokens});
    if let Some(t) = req.temperature {
        gen["temperature"] = json!(t);
    }
    if let Some(s) = req.seed {
        gen["seed"] = json!(s);
    }
    let mut body = json!({"contents": contents, "generationConfig": gen});
    if !system.is_empty() {
        body["systemInstruction"] = json!({"parts": [{"text": system}]});
    }
    if !req.tools.is_empty() {
        let decls: Vec<Value> = req
            .tools
            .iter()
            .map(|t| {
                let mut d = json!({"name": t.name, "description": t.description});
                let has_props = t.parameters.get("properties").and_then(|p| p.as_object()).map(|o| !o.is_empty()).unwrap_or(false);
                if has_props {
                    d["parameters"] = t.parameters.clone();
                }
                d
            })
            .collect();
        body["tools"] = json!([{"functionDeclarations": decls}]);
    }
    body
}

/// Accumulates streamed `GenerateContentResponse` chunks.
#[derive(Default)]
struct Accum {
    out: ChatResponse,
    first: bool,
    /// The model's parts as sent (text merged), thought signatures kept.
    parts: Vec<Value>,
}

impl Accum {
    /// Keep a streamed part for replay: consecutive plain text parts merge;
    /// thought text is dropped unless it carries a signature.
    fn keep(&mut self, p: &Value) {
        let thought = p["thought"].as_bool().unwrap_or(false);
        let sig = p.get("thoughtSignature").is_some();
        if let Some(t) = p["text"].as_str() {
            if thought && !sig {
                return;
            }
            if !sig {
                if let Some(last) = self.parts.last_mut() {
                    if last.get("functionCall").is_none() && last.get("thoughtSignature").is_none() && !last["thought"].as_bool().unwrap_or(false) {
                        if let Some(lt) = last["text"].as_str() {
                            last["text"] = json!(format!("{lt}{t}"));
                            return;
                        }
                    }
                }
            }
        }
        self.parts.push(p.clone());
    }

    fn new() -> Accum {
        Accum { out: ChatResponse::default(), first: true, parts: Vec::new() }
    }

    fn push(&mut self, v: &Value, t0: &Instant, on_delta: Delta<'_>) -> std::result::Result<(), ProviderError> {
        if let Some(e) = v.get("error") {
            let status = e["code"].as_u64().map(|c| c as u16);
            let msg = e["message"].as_str().unwrap_or("error").to_string();
            return Err(match status {
                Some(s) => ProviderError::from_status(s, msg, None),
                None => ProviderError::fatal(msg),
            });
        }
        if let Some(u) = v.get("usageMetadata") {
            // promptTokenCount includes cachedContentTokenCount; keep them apart.
            if let Some(p) = u["promptTokenCount"].as_u64() {
                let cached = u["cachedContentTokenCount"].as_u64().unwrap_or(0).min(p);
                self.out.usage.input_tokens = p - cached;
                self.out.usage.cache_read_tokens = cached;
            }
            if let Some(c) = u["candidatesTokenCount"].as_u64() {
                // Thinking tokens are billed as output.
                self.out.usage.output_tokens = c + u["thoughtsTokenCount"].as_u64().unwrap_or(0);
            }
        }
        let Some(cand) = v["candidates"].get(0) else { return Ok(()) };
        if let Some(parts) = cand["content"]["parts"].as_array() {
            for p in parts {
                self.keep(p);
                if let Some(t) = p["text"].as_str() {
                    if p["thought"].as_bool().unwrap_or(false) || t.is_empty() {
                        continue;
                    }
                    if self.first {
                        self.out.ttft_ms = t0.elapsed().as_millis() as u64;
                        self.first = false;
                    }
                    self.out.text.push_str(t);
                    on_delta(t);
                } else if let Some(fc) = p.get("functionCall") {
                    let name = fc["name"].as_str().unwrap_or("").to_string();
                    let id = fc["id"].as_str().map(String::from).unwrap_or_else(|| format!("call_{}_{}", self.out.tool_calls.len(), name));
                    let args = fc.get("args").cloned().unwrap_or(json!({}));
                    self.out.tool_calls.push(ToolCall { id, name, args });
                }
            }
        }
        if let Some(r) = cand["finishReason"].as_str() {
            self.out.stop = r.to_string();
        }
        Ok(())
    }
}

#[async_trait::async_trait]
impl Provider for Gemini {
    fn id(&self) -> &str {
        "gemini"
    }
    fn kind(&self) -> &str {
        "gemini"
    }
    fn price(&self, model: &str) -> Option<(f64, f64)> {
        pricing::io_price("gemini", model).or_else(|| gemini_price(model))
    }
    fn model_price(&self, model: &str) -> Option<pricing::ModelPrice> {
        pricing::price_for("gemini", model).or_else(|| gemini_price(model).map(|(input, output)| pricing::ModelPrice { input, output, cache_read: None, cache_write: None }))
    }

    async fn chat(&self, req: &ChatRequest, on_delta: Delta<'_>) -> std::result::Result<ChatResponse, ProviderError> {
        let Some(key) = &self.key else {
            return Err(ProviderError {
                status: None,
                retryable: false,
                retry_after_ms: None,
                auth: true,
                message: "no Gemini API key: enter one in the app or set GEMINI_API_KEY / GOOGLE_API_KEY".into(),
            });
        };
        let t0 = Instant::now();
        let body = build_body(req);
        let model = req.model.trim().trim_start_matches("models/");
        let resp = self.http.post(format!("{}/models/{}:streamGenerateContent?alt=sse", self.base, model)).header("x-goog-api-key", key).json(&body).send().await.map_err(ProviderError::network)?;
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
                let Ok(v) = serde_json::from_str::<Value>(&data) else { continue };
                acc.push(&v, &t0, on_delta)?;
            }
        }
        let mut out = acc.out;
        if !acc.parts.is_empty() {
            out.raw = Some(json!({"gemini_parts": acc.parts}));
        }
        out.total_ms = t0.elapsed().as_millis() as u64;
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn thought_signatures_are_replayed() {
        let mut acc = Accum::new();
        let t0 = Instant::now();
        let chunk = json!({"candidates": [{"content": {"parts": [{"text": "a"}, {"text": "b"}, {"functionCall": {"name": "read", "args": {"p": 1}}, "thoughtSignature": "SIG"}]}}]});
        acc.push(&chunk, &t0, &|_| {}).unwrap();
        assert_eq!(acc.parts.len(), 2);
        assert_eq!(acc.parts[0]["text"], "ab");
        let raw = json!({"gemini_parts": acc.parts});
        let msgs = vec![Message::assistant(String::new(), acc.out.tool_calls.clone(), Some(raw))];
        let (_, wire) = to_wire(&msgs);
        assert_eq!(wire[0]["parts"][1]["thoughtSignature"], "SIG");
    }

    fn req(messages: Vec<Message>, tools: Vec<ToolSpec>) -> ChatRequest {
        ChatRequest { model: "gemini-2.5-pro".into(), messages, tools, native_tools: true, temperature: Some(0.2), seed: None, max_tokens: 100, num_ctx: None }
    }

    #[test]
    fn request_body_maps_conversation() {
        let msgs = vec![
            Message::system("be brief"),
            Message::user("read it"),
            Message::assistant("ok", vec![ToolCall { id: "c1".into(), name: "read_file".into(), args: json!({"path": "a"}) }], None),
            Message::tool("c1", "contents"),
        ];
        let tools = vec![ToolSpec { name: "read_file".into(), description: "read".into(), parameters: json!({"type": "object", "properties": {"path": {"type": "string"}}}) }];
        let b = build_body(&req(msgs, tools));
        assert_eq!(b["systemInstruction"]["parts"][0]["text"], "be brief");
        let c = b["contents"].as_array().unwrap();
        assert_eq!(c.len(), 3);
        assert_eq!(c[0]["role"], "user");
        assert_eq!(c[0]["parts"][0]["text"], "read it");
        assert_eq!(c[1]["role"], "model");
        assert_eq!(c[1]["parts"][0]["text"], "ok");
        assert_eq!(c[1]["parts"][1]["functionCall"]["name"], "read_file");
        assert_eq!(c[1]["parts"][1]["functionCall"]["args"]["path"], "a");
        assert_eq!(c[2]["role"], "user");
        assert_eq!(c[2]["parts"][0]["functionResponse"]["name"], "read_file");
        assert_eq!(c[2]["parts"][0]["functionResponse"]["response"]["content"], "contents");
        assert_eq!(b["tools"][0]["functionDeclarations"][0]["name"], "read_file");
        assert_eq!(b["generationConfig"]["maxOutputTokens"], 100);
    }

    #[test]
    fn parses_multi_chunk_stream() {
        let mut sse = SseParser::new();
        let mut acc = Accum::new();
        let t0 = Instant::now();
        let seen: Mutex<String> = Mutex::new(String::new());
        let cb = |s: &str| seen.lock().unwrap().push_str(s);
        let stream = "data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"Hel\"}]}}]}\r\n\r\n\
data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"lo\"}]}}],\"usageMetadata\":{\"promptTokenCount\":3}}\r\n\r\n\
data: {\"candidates\":[{\"content\":{\"parts\":[{\"functionCall\":{\"name\":\"search\",\"args\":{\"q\":\"x\"}}}]},\"finishReason\":\"STOP\"}],\"usageMetadata\":{\"promptTokenCount\":12,\"candidatesTokenCount\":7}}\r\n\r\n";
        // split mid-event to exercise buffering
        let (a, b) = stream.as_bytes().split_at(50);
        let mut events = sse.push(a);
        events.extend(sse.push(b));
        assert_eq!(events.len(), 3);
        for e in events {
            acc.push(&serde_json::from_str(&e).unwrap(), &t0, &cb).unwrap();
        }
        assert_eq!(*seen.lock().unwrap(), "Hello");
        assert_eq!(acc.out.text, "Hello");
        assert_eq!(acc.out.tool_calls.len(), 1);
        assert_eq!(acc.out.tool_calls[0].name, "search");
        assert_eq!(acc.out.tool_calls[0].args, json!({"q": "x"}));
        assert_eq!(acc.out.stop, "STOP");
        assert_eq!(acc.out.usage.input_tokens, 12);
        assert_eq!(acc.out.usage.output_tokens, 7);
    }

    #[test]
    fn cached_content_tokens_split_from_prompt() {
        let mut acc = Accum::new();
        acc.push(&json!({"usageMetadata": {"promptTokenCount": 1000, "cachedContentTokenCount": 750, "candidatesTokenCount": 9}}), &Instant::now(), &|_| {}).unwrap();
        assert_eq!(acc.out.usage, Usage { input_tokens: 250, output_tokens: 9, cache_read_tokens: 750, cache_write_tokens: 0 });
    }

    #[test]
    fn error_status_mapping() {
        let e = ProviderError::from_status(429, "slow down".into(), Some(2000));
        assert!(e.retryable && !e.auth);
        assert_eq!(e.retry_after_ms, Some(2000));
        let e = ProviderError::from_status(403, "bad key".into(), None);
        assert!(e.auth && !e.retryable);
        let mut acc = Accum::new();
        let err = acc.push(&json!({"error": {"code": 503, "message": "overloaded"}}), &Instant::now(), &|_| {}).unwrap_err();
        assert_eq!(err.status, Some(503));
        assert!(err.retryable);
    }

    #[test]
    fn prices_known() {
        assert_eq!(gemini_price("gemini-2.5-pro"), Some((1.25, 10.0)));
        assert_eq!(gemini_price("gemini-2.5-flash"), Some((0.30, 2.50)));
        assert_eq!(gemini_price("gemini-2.5-flash-lite"), Some((0.10, 0.40)));
        assert_eq!(gemini_price("gemini-3-pro-preview"), Some((2.0, 12.0)));
        assert_eq!(gemini_price("nope"), None);
    }
}
