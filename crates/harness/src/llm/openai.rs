//! OpenAI-compatible chat completions (OpenAI, vLLM, llama.cpp server, LM Studio, OpenRouter...).

use super::*;
use futures::StreamExt;
use serde_json::json;
use std::collections::BTreeMap;
use std::time::Instant;

pub struct OpenAi {
    base: String,
    key: Option<String>,
    price: Option<(f64, f64)>,
    http: reqwest::Client,
    name: String,
    headers: Vec<(String, String)>,
}

impl OpenAi {
    /// Preset-style constructor: no OPENAI_API_KEY fallback, custom name and extra headers.
    pub fn with_options(name: &str, base: String, key: Option<String>, price: Option<(f64, f64)>, headers: Vec<(String, String)>) -> OpenAi {
        OpenAi { base: base.trim_end_matches('/').to_string(), key, price, http: http_client(), name: name.to_string(), headers }
    }

    pub fn new(base: Option<String>, key: Option<String>, price: Option<(f64, f64)>) -> Result<OpenAi> {
        let base = base.unwrap_or_else(|| "https://api.openai.com/v1".into());
        let key = key.filter(|k| !k.is_empty()).or_else(|| std::env::var("OPENAI_API_KEY").ok());
        Ok(OpenAi { base: base.trim_end_matches('/').to_string(), key, price, http: http_client(), name: "openai".into(), headers: vec![] })
    }
}

#[async_trait::async_trait]
impl Provider for OpenAi {
    fn id(&self) -> &str {
        &self.name
    }
    fn kind(&self) -> &str {
        &self.name
    }
    fn price(&self, model: &str) -> Option<(f64, f64)> {
        self.price.or_else(|| super::pricing::io_price(&self.name, model))
    }
    fn model_price(&self, model: &str) -> Option<pricing::ModelPrice> {
        match self.price {
            Some((input, output)) => Some(pricing::ModelPrice { input, output, cache_read: None, cache_write: None }),
            None => pricing::price_for(&self.name, model),
        }
    }

    async fn chat(&self, req: &ChatRequest, on_delta: Delta<'_>) -> std::result::Result<ChatResponse, ProviderError> {
        let t0 = Instant::now();
        let messages: Vec<serde_json::Value> = if req.native_tools {
            req.messages
                .iter()
                .map(|m| match m.role {
                    Role::Tool => json!({"role": "tool", "tool_call_id": m.tool_call_id, "content": m.content}),
                    Role::Assistant if !m.tool_calls.is_empty() => json!({
                        "role": "assistant",
                        "content": if m.content.is_empty() { serde_json::Value::Null } else { json!(m.content) },
                        "tool_calls": m.tool_calls.iter().map(|c| json!({"id": c.id, "type": "function", "function": {"name": c.name, "arguments": c.args.to_string()}})).collect::<Vec<_>>()
                    }),
                    Role::Assistant => json!({"role": "assistant", "content": m.content}),
                    Role::System => json!({"role": "system", "content": m.content}),
                    Role::User => json!({"role": "user", "content": m.content}),
                })
                .collect()
        } else {
            super::ollama::flatten_for_text(&req.messages).into_iter().map(|(r, c)| json!({"role": r, "content": c})).collect()
        };
        let mut body = json!({
            "model": req.model,
            "messages": messages,
            "stream": true,
            "stream_options": {"include_usage": true},
            "max_tokens": req.max_tokens,
        });
        if let Some(t) = req.temperature {
            body["temperature"] = json!(t);
        }
        if let Some(s) = req.seed {
            body["seed"] = json!(s);
        }
        if req.native_tools && !req.tools.is_empty() {
            body["tools"] = json!(req
                .tools
                .iter()
                .map(|t| json!({"type": "function", "function": {"name": t.name, "description": t.description, "parameters": t.parameters}}))
                .collect::<Vec<_>>());
        }
        let mut rb = self.http.post(format!("{}/chat/completions", self.base)).json(&body);
        for (n, v) in &self.headers {
            rb = rb.header(n.as_str(), v.as_str());
        }
        if let Some(k) = &self.key {
            rb = rb.bearer_auth(k);
        }
        let resp = rb.send().await.map_err(ProviderError::network)?;
        let status = resp.status().as_u16();
        if status != 200 {
            let ra = retry_after(resp.headers());
            let text = resp.text().await.unwrap_or_default();
            return Err(ProviderError::from_status(status, text, ra));
        }
        let mut out = ChatResponse::default();
        let mut calls: BTreeMap<u64, (String, String, String)> = BTreeMap::new();
        let mut sse = SseParser::new();
        let mut stream = resp.bytes_stream();
        let mut first = true;
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(ProviderError::network)?;
            for data in sse.push(&chunk) {
                if data == "[DONE]" {
                    continue;
                }
                let Ok(v) = serde_json::from_str::<serde_json::Value>(&data) else { continue };
                if let Some(u) = v.get("usage").filter(|u| !u.is_null()) {
                    out.usage = parse_usage(u);
                }
                let Some(choice) = v["choices"].get(0) else { continue };
                let d = &choice["delta"];
                if let Some(c) = d["content"].as_str() {
                    if !c.is_empty() {
                        if first {
                            out.ttft_ms = t0.elapsed().as_millis() as u64;
                            first = false;
                        }
                        out.text.push_str(c);
                        on_delta(c);
                    }
                }
                if let Some(tc) = d["tool_calls"].as_array() {
                    for c in tc {
                        let idx = c["index"].as_u64().unwrap_or(0);
                        let e = calls.entry(idx).or_default();
                        if let Some(id) = c["id"].as_str() {
                            e.0 = id.to_string();
                        }
                        if let Some(n) = c["function"]["name"].as_str() {
                            e.1.push_str(n);
                        }
                        if let Some(a) = c["function"]["arguments"].as_str() {
                            e.2.push_str(a);
                        }
                    }
                }
                if let Some(r) = choice["finish_reason"].as_str() {
                    out.stop = r.to_string();
                }
            }
        }
        for (i, (id, name, args)) in calls {
            let args = serde_json::from_str(&args).unwrap_or(json!({"_raw": args}));
            out.tool_calls.push(ToolCall { id: if id.is_empty() { format!("call_{i}") } else { id }, name, args });
        }
        out.total_ms = t0.elapsed().as_millis() as u64;
        Ok(out)
    }

    async fn list_models(&self) -> Result<Vec<String>> {
        let mut rb = self.http.get(format!("{}/models", self.base));
        for (n, v) in &self.headers {
            rb = rb.header(n.as_str(), v.as_str());
        }
        if let Some(k) = &self.key {
            rb = rb.bearer_auth(k);
        }
        let v: serde_json::Value = rb.send().await?.json().await?;
        Ok(v["data"].as_array().map(|a| a.iter().filter_map(|m| m["id"].as_str().map(String::from)).collect()).unwrap_or_default())
    }
}

/// Map an OpenAI-style `usage` object to [`Usage`]. `prompt_tokens` includes
/// cached tokens, reported as `prompt_tokens_details.cached_tokens` (OpenAI,
/// OpenRouter) or `prompt_cache_hit_tokens` (DeepSeek); they are split out so
/// `input_tokens` is only the uncached part.
pub(crate) fn parse_usage(u: &serde_json::Value) -> Usage {
    let prompt = u["prompt_tokens"].as_u64().unwrap_or(0);
    let d = &u["prompt_tokens_details"];
    let read = d["cached_tokens"].as_u64().or_else(|| u["prompt_cache_hit_tokens"].as_u64()).unwrap_or(0).min(prompt);
    let write = d["cache_write_tokens"].as_u64().unwrap_or(0).min(prompt - read);
    Usage { input_tokens: prompt - read - write, output_tokens: u["completion_tokens"].as_u64().unwrap_or(0), cache_read_tokens: read, cache_write_tokens: write }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_splits_cached_prompt_tokens() {
        let u = parse_usage(&json!({"prompt_tokens": 1000, "completion_tokens": 50, "prompt_tokens_details": {"cached_tokens": 800}}));
        assert_eq!(u, Usage { input_tokens: 200, output_tokens: 50, cache_read_tokens: 800, cache_write_tokens: 0 });
        let u = parse_usage(&json!({"prompt_tokens": 100, "completion_tokens": 5, "prompt_cache_hit_tokens": 60, "prompt_cache_miss_tokens": 40}));
        assert_eq!(u, Usage { input_tokens: 40, output_tokens: 5, cache_read_tokens: 60, cache_write_tokens: 0 });
        let u = parse_usage(&json!({"prompt_tokens": 100, "completion_tokens": 5, "prompt_tokens_details": {"cached_tokens": 0, "cache_write_tokens": 70}}));
        assert_eq!(u, Usage { input_tokens: 30, output_tokens: 5, cache_read_tokens: 0, cache_write_tokens: 70 });
        let u = parse_usage(&json!({"prompt_tokens": 7, "completion_tokens": 2}));
        assert_eq!(u, Usage { input_tokens: 7, output_tokens: 2, ..Default::default() });
    }

    #[test]
    fn user_prices_have_no_cache_rates() {
        let o = OpenAi::new(None, Some("k".into()), Some((1.0, 2.0))).unwrap();
        assert_eq!(o.model_price("gpt-4o"), Some(pricing::ModelPrice { input: 1.0, output: 2.0, cache_read: None, cache_write: None }));
    }
}
