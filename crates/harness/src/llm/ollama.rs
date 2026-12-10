//! Ollama (local, default, no keys). Streams NDJSON from /api/chat.

use super::*;
use futures::StreamExt;
use serde_json::json;
use std::time::Instant;

pub struct Ollama {
    base: String,
    http: reqwest::Client,
}

impl Ollama {
    pub fn new(base: Option<String>) -> Ollama {
        let base = base
            .or_else(|| std::env::var("OLLAMA_HOST").ok().map(|h| if h.starts_with("http") { h } else { format!("http://{h}") }))
            .unwrap_or_else(|| "http://127.0.0.1:11434".into());
        Ollama { base: base.trim_end_matches('/').to_string(), http: http_client() }
    }
    pub fn base(&self) -> &str {
        &self.base
    }
}

/// Messages for providers when tools go through the text protocol: tool
/// results become user turns, assistant tool calls stay in the text.
pub fn flatten_for_text(msgs: &[Message]) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for m in msgs {
        let (role, content) = match m.role {
            Role::System => ("system", m.content.clone()),
            Role::User => ("user", m.content.clone()),
            Role::Assistant => ("assistant", m.content.clone()),
            Role::Tool => ("user", format!("[tool result {}]\n{}", m.tool_call_id.clone().unwrap_or_default(), m.content)),
        };
        // Merge consecutive same-role turns (several tool results in a row).
        if let Some(last) = out.last_mut() {
            if last.0 == role && role == "user" {
                last.1.push_str("\n\n");
                last.1.push_str(&content);
                continue;
            }
        }
        out.push((role.to_string(), content));
    }
    out
}

#[async_trait::async_trait]
impl Provider for Ollama {
    fn id(&self) -> &str {
        "ollama"
    }
    fn kind(&self) -> &str {
        "ollama"
    }
    fn price(&self, _model: &str) -> Option<(f64, f64)> {
        Some((0.0, 0.0))
    }

    async fn chat(&self, req: &ChatRequest, on_delta: Delta<'_>) -> std::result::Result<ChatResponse, ProviderError> {
        let t0 = Instant::now();
        let messages: Vec<serde_json::Value> = if req.native_tools {
            req.messages
                .iter()
                .map(|m| match m.role {
                    Role::Tool => json!({"role": "tool", "content": m.content}),
                    Role::Assistant => json!({
                        "role": "assistant",
                        "content": m.content,
                        "tool_calls": m.tool_calls.iter().map(|c| json!({"function": {"name": c.name, "arguments": c.args}})).collect::<Vec<_>>()
                    }),
                    Role::System => json!({"role": "system", "content": m.content}),
                    Role::User => json!({"role": "user", "content": m.content}),
                })
                .collect()
        } else {
            flatten_for_text(&req.messages).into_iter().map(|(r, c)| json!({"role": r, "content": c})).collect()
        };
        let mut options = json!({"num_predict": req.max_tokens});
        if let Some(t) = req.temperature {
            options["temperature"] = json!(t);
        }
        if let Some(s) = req.seed {
            options["seed"] = json!(s);
        }
        if let Some(c) = req.num_ctx {
            options["num_ctx"] = json!(c);
        }
        let mut body = json!({"model": req.model, "messages": messages, "stream": true, "options": options, "keep_alive": "30m"});
        // Agent loops run faster without hidden reasoning (qwen3.x thinks by
        // default); THRONG_OLLAMA_THINK=1 turns it back on.
        if std::env::var("THRONG_OLLAMA_THINK").map(|v| v != "1").unwrap_or(true) {
            body["think"] = json!(false);
        }
        if req.native_tools && !req.tools.is_empty() {
            body["tools"] = json!(req
                .tools
                .iter()
                .map(|t| json!({"type": "function", "function": {"name": t.name, "description": t.description, "parameters": t.parameters}}))
                .collect::<Vec<_>>());
        }
        let resp = self.http.post(format!("{}/api/chat", self.base)).json(&body).send().await.map_err(ProviderError::network)?;
        let status = resp.status().as_u16();
        if status != 200 {
            let ra = retry_after(resp.headers());
            let text = resp.text().await.unwrap_or_default();
            return Err(ProviderError::from_status(status, text, ra));
        }
        let mut out = ChatResponse::default();
        let mut buf = Vec::<u8>::new();
        let mut stream = resp.bytes_stream();
        let mut first = true;
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(ProviderError::network)?;
            buf.extend_from_slice(&chunk);
            while let Some(i) = buf.iter().position(|&b| b == b'\n') {
                let line: Vec<u8> = buf.drain(..=i).collect();
                let line = String::from_utf8_lossy(&line);
                let line = line.trim();
                if line.is_empty() {
                    continue;
                }
                let v: serde_json::Value = match serde_json::from_str(line) {
                    Ok(v) => v,
                    Err(_) => continue,
                };
                if let Some(err) = v.get("error").and_then(|e| e.as_str()) {
                    return Err(ProviderError::fatal(format!("ollama: {err}")));
                }
                if let Some(msg) = v.get("message") {
                    if let Some(c) = msg.get("content").and_then(|c| c.as_str()) {
                        if !c.is_empty() {
                            if first {
                                out.ttft_ms = t0.elapsed().as_millis() as u64;
                                first = false;
                            }
                            out.text.push_str(c);
                            on_delta(c);
                        }
                    }
                    if let Some(calls) = msg.get("tool_calls").and_then(|c| c.as_array()) {
                        for c in calls {
                            let f = &c["function"];
                            let name = f["name"].as_str().unwrap_or_default().to_string();
                            let args = match &f["arguments"] {
                                serde_json::Value::String(s) => serde_json::from_str(s).unwrap_or(json!({})),
                                v => v.clone(),
                            };
                            let id = format!("call_{}", out.tool_calls.len() + 1);
                            out.tool_calls.push(ToolCall { id, name, args });
                        }
                    }
                }
                if v.get("done").and_then(|d| d.as_bool()) == Some(true) {
                    out.usage.input_tokens = v["prompt_eval_count"].as_u64().unwrap_or(0);
                    out.usage.output_tokens = v["eval_count"].as_u64().unwrap_or(0);
                    out.decode_ms = v["eval_duration"].as_u64().map(|ns| ns / 1_000_000);
                    out.stop = v["done_reason"].as_str().unwrap_or("stop").to_string();
                }
            }
        }
        out.total_ms = t0.elapsed().as_millis() as u64;
        Ok(out)
    }

    async fn list_models(&self) -> Result<Vec<String>> {
        let v: serde_json::Value = self.http.get(format!("{}/api/tags", self.base)).send().await?.json().await?;
        Ok(v["models"].as_array().map(|a| a.iter().filter_map(|m| m["name"].as_str().map(String::from)).collect()).unwrap_or_default())
    }
}
