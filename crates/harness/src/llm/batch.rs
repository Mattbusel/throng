//! Batch mode: non-interactive agents send their requests through the
//! Anthropic Message Batches API or the OpenAI Batch API (50% price), and
//! poll with backoff until the batch ends. `BatchProvider` wraps a provider
//! kind that supports it; every other kind is used as is.
//!
//! Requests made within a short window are coalesced into one batch, so a
//! swarm's agents share a submission. Costs are computed at batch prices
//! (`pricing::batch_price_for`) when the price table lists them.

use super::*;
use serde_json::json;
use std::time::Duration;

/// Does this provider kind have a batch API?
pub fn supports_batch(kind: &str) -> bool {
    matches!(kind, "anthropic" | "openai")
}

// ---------------------------------------------------------------- shapes

/// One entry of an Anthropic batch: `{custom_id, params}` where params is the
/// Messages API body without streaming.
pub fn anthropic_entry(custom_id: &str, req: &ChatRequest) -> serde_json::Value {
    let mut params = anthropic::build_body(req);
    if let Some(o) = params.as_object_mut() {
        o.remove("stream");
    }
    json!({"custom_id": custom_id, "params": params})
}

/// Body for `POST /v1/messages/batches`.
pub fn anthropic_batch_body(reqs: &[(String, ChatRequest)]) -> serde_json::Value {
    json!({"requests": reqs.iter().map(|(id, r)| anthropic_entry(id, r)).collect::<Vec<_>>()})
}

/// One line of an OpenAI batch input file.
pub fn openai_line(custom_id: &str, req: &ChatRequest) -> serde_json::Value {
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
    let mut body = json!({"model": req.model, "messages": messages, "max_tokens": req.max_tokens});
    if let Some(t) = req.temperature {
        body["temperature"] = json!(t);
    }
    if let Some(s) = req.seed {
        body["seed"] = json!(s);
    }
    if req.native_tools && !req.tools.is_empty() {
        body["tools"] = json!(req.tools.iter().map(|t| json!({"type": "function", "function": {"name": t.name, "description": t.description, "parameters": t.parameters}})).collect::<Vec<_>>());
    }
    json!({"custom_id": custom_id, "method": "POST", "url": "/v1/chat/completions", "body": body})
}

/// The JSONL input file for an OpenAI batch.
pub fn openai_jsonl(reqs: &[(String, ChatRequest)]) -> String {
    reqs.iter().map(|(id, r)| openai_line(id, r).to_string()).collect::<Vec<_>>().join("\n") + "\n"
}

/// Body for `POST /v1/batches` once the input file is uploaded.
pub fn openai_create_body(file_id: &str) -> serde_json::Value {
    json!({"input_file_id": file_id, "endpoint": "/v1/chat/completions", "completion_window": "24h"})
}

// --------------------------------------------------------------- results

fn err(msg: impl Into<String>, retryable: bool) -> ProviderError {
    ProviderError { status: None, retryable, retry_after_ms: None, auth: false, message: msg.into() }
}

/// One line of an Anthropic results file -> (custom_id, response).
pub fn parse_anthropic_result(line: &str) -> Option<(String, std::result::Result<ChatResponse, ProviderError>)> {
    let v: serde_json::Value = serde_json::from_str(line).ok()?;
    let id = v["custom_id"].as_str()?.to_string();
    let r = &v["result"];
    if r["type"] != "succeeded" {
        let m = r["error"]["error"]["message"].as_str().or_else(|| r["error"]["message"].as_str()).unwrap_or("");
        return Some((id, Err(err(format!("batch request {}: {m}", r["type"].as_str().unwrap_or("failed")), false))));
    }
    let msg = &r["message"];
    let mut out = ChatResponse::default();
    for b in msg["content"].as_array().into_iter().flatten() {
        match b["type"].as_str() {
            Some("text") => out.text.push_str(b["text"].as_str().unwrap_or("")),
            Some("tool_use") => out.tool_calls.push(ToolCall { id: b["id"].as_str().unwrap_or("").to_string(), name: b["name"].as_str().unwrap_or("").to_string(), args: b["input"].clone() }),
            _ => {}
        }
    }
    let u = &msg["usage"];
    out.usage = Usage {
        input_tokens: u["input_tokens"].as_u64().unwrap_or(0),
        output_tokens: u["output_tokens"].as_u64().unwrap_or(0),
        cache_read_tokens: u["cache_read_input_tokens"].as_u64().unwrap_or(0),
        cache_write_tokens: u["cache_creation_input_tokens"].as_u64().unwrap_or(0),
    };
    out.stop = msg["stop_reason"].as_str().unwrap_or("").to_string();
    Some((id, Ok(out)))
}

/// One line of an OpenAI batch output (or error) file.
pub fn parse_openai_result(line: &str) -> Option<(String, std::result::Result<ChatResponse, ProviderError>)> {
    let v: serde_json::Value = serde_json::from_str(line).ok()?;
    let id = v["custom_id"].as_str()?.to_string();
    let status = v["response"]["status_code"].as_u64().unwrap_or(0);
    if status != 200 {
        let m = v["response"]["body"]["error"]["message"].as_str().or_else(|| v["error"]["message"].as_str()).unwrap_or("request failed");
        return Some((id, Err(err(format!("batch request: {m}"), false))));
    }
    let body = &v["response"]["body"];
    let choice = &body["choices"][0];
    let mut out = ChatResponse { text: choice["message"]["content"].as_str().unwrap_or("").to_string(), ..Default::default() };
    for (i, c) in choice["message"]["tool_calls"].as_array().into_iter().flatten().enumerate() {
        let raw = c["function"]["arguments"].as_str().unwrap_or("{}");
        let args = serde_json::from_str(raw).unwrap_or(json!({"_raw": raw}));
        out.tool_calls.push(ToolCall { id: c["id"].as_str().map(String::from).unwrap_or_else(|| format!("call_{i}")), name: c["function"]["name"].as_str().unwrap_or("").to_string(), args });
    }
    let u = &body["usage"];
    let cached = u["prompt_tokens_details"]["cached_tokens"].as_u64().unwrap_or(0);
    out.usage = Usage {
        input_tokens: u["prompt_tokens"].as_u64().unwrap_or(0).saturating_sub(cached),
        output_tokens: u["completion_tokens"].as_u64().unwrap_or(0),
        cache_read_tokens: cached,
        cache_write_tokens: 0,
    };
    out.stop = choice["finish_reason"].as_str().unwrap_or("").to_string();
    Some((id, Ok(out)))
}

// --------------------------------------------------------------- polling

/// Poll delays: start, doubling, capped.
#[derive(Clone, Debug)]
pub struct Backoff {
    next: Duration,
    max: Duration,
}

impl Backoff {
    pub fn new(start: Duration, max: Duration) -> Backoff {
        Backoff { next: start, max }
    }
    pub fn next_delay(&mut self) -> Duration {
        let d = self.next;
        self.next = (self.next * 2).min(self.max);
        d
    }
}

impl Default for Backoff {
    fn default() -> Self {
        Backoff::new(Duration::from_secs(5), Duration::from_secs(120))
    }
}

// ---------------------------------------------------------------- client

type Waiter = tokio::sync::oneshot::Sender<std::result::Result<ChatResponse, ProviderError>>;

struct Pending {
    id: String,
    req: ChatRequest,
    tx: Waiter,
}

struct Inner {
    kind: String,
    base: String,
    key: Option<String>,
    http: reqwest::Client,
    window: Duration,
    backoff: Backoff,
    queue: parking_lot::Mutex<Vec<Pending>>,
    seq: std::sync::atomic::AtomicU64,
}

/// A provider that sends every chat request through the batch API.
pub struct BatchProvider {
    inner: Arc<Inner>,
    name: String,
}

impl BatchProvider {
    pub fn new(cfg: &ProviderConfig) -> Result<BatchProvider> {
        let (base, key) = match cfg.kind.as_str() {
            "anthropic" => {
                (cfg.base_url.clone().unwrap_or_else(|| "https://api.anthropic.com".into()), cfg.api_key.clone().filter(|k| !k.is_empty()).or_else(|| std::env::var("ANTHROPIC_API_KEY").ok()))
            }
            "openai" => (cfg.base_url.clone().unwrap_or_else(|| "https://api.openai.com/v1".into()), cfg.api_key.clone().filter(|k| !k.is_empty()).or_else(|| std::env::var("OPENAI_API_KEY").ok())),
            k => anyhow::bail!("provider '{k}' has no batch API"),
        };
        Ok(BatchProvider {
            name: format!("{}-batch", cfg.kind),
            inner: Arc::new(Inner {
                kind: cfg.kind.clone(),
                base: base.trim_end_matches('/').to_string(),
                key,
                http: http_client(),
                window: Duration::from_secs(2),
                backoff: Backoff::default(),
                queue: Default::default(),
                seq: Default::default(),
            }),
        })
    }
}

impl Inner {
    fn auth(&self, rb: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match self.kind.as_str() {
            "anthropic" => rb.header("x-api-key", self.key.clone().unwrap_or_default()).header("anthropic-version", "2023-06-01"),
            _ => rb.bearer_auth(self.key.clone().unwrap_or_default()),
        }
    }

    async fn send(&self, rb: reqwest::RequestBuilder) -> std::result::Result<reqwest::Response, ProviderError> {
        let resp = self.auth(rb).send().await.map_err(ProviderError::network)?;
        let status = resp.status().as_u16();
        if status >= 300 {
            let ra = retry_after(resp.headers());
            let text = resp.text().await.unwrap_or_default();
            return Err(ProviderError::from_status(status, text, ra));
        }
        Ok(resp)
    }

    async fn json(&self, rb: reqwest::RequestBuilder) -> std::result::Result<serde_json::Value, ProviderError> {
        self.send(rb).await?.json().await.map_err(ProviderError::network)
    }

    async fn text(&self, rb: reqwest::RequestBuilder) -> std::result::Result<String, ProviderError> {
        self.send(rb).await?.text().await.map_err(ProviderError::network)
    }

    /// Submit, poll until the batch ends, return the result lines.
    async fn run_batch(&self, reqs: &[(String, ChatRequest)]) -> std::result::Result<Vec<String>, ProviderError> {
        let mut backoff = self.backoff.clone();
        if self.kind == "anthropic" {
            let created = self.json(self.http.post(format!("{}/v1/messages/batches", self.base)).json(&anthropic_batch_body(reqs))).await?;
            let id = created["id"].as_str().ok_or_else(|| err("batch create returned no id", false))?.to_string();
            loop {
                tokio::time::sleep(backoff.next_delay()).await;
                let st = self.json(self.http.get(format!("{}/v1/messages/batches/{id}", self.base))).await?;
                match st["processing_status"].as_str() {
                    Some("ended") => {
                        let url = st["results_url"].as_str().map(String::from).unwrap_or_else(|| format!("{}/v1/messages/batches/{id}/results", self.base));
                        let t = self.text(self.http.get(url)).await?;
                        return Ok(t.lines().map(String::from).collect());
                    }
                    Some("canceling") | Some("in_progress") | None => {}
                    Some(o) => return Err(err(format!("batch {id} status {o}"), false)),
                }
            }
        } else {
            let boundary = "----throngbatch";
            let mut body = Vec::new();
            body.extend(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"purpose\"\r\n\r\nbatch\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"batch.jsonl\"\r\nContent-Type: application/jsonl\r\n\r\n").into_bytes());
            body.extend(openai_jsonl(reqs).into_bytes());
            body.extend(format!("\r\n--{boundary}--\r\n").into_bytes());
            let file = self.json(self.http.post(format!("{}/files", self.base)).header("content-type", format!("multipart/form-data; boundary={boundary}")).body(body)).await?;
            let fid = file["id"].as_str().ok_or_else(|| err("file upload returned no id", false))?.to_string();
            let created = self.json(self.http.post(format!("{}/batches", self.base)).json(&openai_create_body(&fid))).await?;
            let id = created["id"].as_str().ok_or_else(|| err("batch create returned no id", false))?.to_string();
            loop {
                tokio::time::sleep(backoff.next_delay()).await;
                let st = self.json(self.http.get(format!("{}/batches/{id}", self.base))).await?;
                match st["status"].as_str() {
                    Some("completed") => {
                        let mut lines = Vec::new();
                        for f in ["output_file_id", "error_file_id"] {
                            if let Some(fid) = st[f].as_str() {
                                lines.extend(self.text(self.http.get(format!("{}/files/{fid}/content", self.base))).await?.lines().map(String::from));
                            }
                        }
                        return Ok(lines);
                    }
                    Some("failed") | Some("expired") | Some("cancelled") => return Err(err(format!("batch {id} {}", st["status"]), false)),
                    _ => {}
                }
            }
        }
    }

    async fn flush(self: Arc<Self>) {
        tokio::time::sleep(self.window).await;
        let pending: Vec<Pending> = std::mem::take(&mut *self.queue.lock());
        if pending.is_empty() {
            return;
        }
        let reqs: Vec<(String, ChatRequest)> = pending.iter().map(|p| (p.id.clone(), p.req.clone())).collect();
        let parse = if self.kind == "anthropic" { parse_anthropic_result } else { parse_openai_result };
        match self.run_batch(&reqs).await {
            Ok(lines) => {
                let mut by_id: std::collections::HashMap<String, std::result::Result<ChatResponse, ProviderError>> = lines.iter().filter_map(|l| parse(l)).collect();
                for p in pending {
                    let r = by_id.remove(&p.id).unwrap_or_else(|| Err(err("batch returned no result for this request", true)));
                    let _ = p.tx.send(r);
                }
            }
            Err(e) => {
                for p in pending {
                    let _ = p.tx.send(Err(ProviderError { status: e.status, retryable: e.retryable, retry_after_ms: e.retry_after_ms, auth: e.auth, message: e.message.clone() }));
                }
            }
        }
    }
}

#[async_trait::async_trait]
impl Provider for BatchProvider {
    fn id(&self) -> &str {
        &self.name
    }
    fn kind(&self) -> &str {
        &self.inner.kind
    }
    fn price(&self, model: &str) -> Option<(f64, f64)> {
        self.model_price(model).map(|p| (p.input, p.output))
    }
    /// Batch prices when listed; otherwise half the standard price.
    fn model_price(&self, model: &str) -> Option<pricing::ModelPrice> {
        pricing::batch_price_for(&self.inner.kind, model).or_else(|| {
            pricing::price_for(&self.inner.kind, model).map(|p| pricing::ModelPrice {
                input: p.input / 2.0,
                output: p.output / 2.0,
                cache_read: p.cache_read.map(|c| c / 2.0),
                cache_write: p.cache_write.map(|c| c / 2.0),
            })
        })
    }
    async fn chat(&self, req: &ChatRequest, on_delta: Delta<'_>) -> std::result::Result<ChatResponse, ProviderError> {
        let t0 = std::time::Instant::now();
        if self.inner.key.is_none() {
            return Err(ProviderError { status: None, retryable: false, retry_after_ms: None, auth: true, message: format!("no API key for {}", self.inner.kind) });
        }
        let (tx, rx) = tokio::sync::oneshot::channel();
        let id = format!("req-{}", self.inner.seq.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
        let first = {
            let mut q = self.inner.queue.lock();
            q.push(Pending { id, req: req.clone(), tx });
            q.len() == 1
        };
        if first {
            tokio::spawn(self.inner.clone().flush());
        }
        let mut out = rx.await.map_err(|_| err("batch worker dropped the request", true))??;
        if !out.text.is_empty() {
            on_delta(&out.text);
        }
        out.total_ms = t0.elapsed().as_millis() as u64;
        Ok(out)
    }
}

/// `build_provider`, but through the batch API when `batch` is set and the
/// kind supports it.
pub fn build_provider_batch(cfg: &ProviderConfig, batch: bool) -> Result<Arc<dyn Provider>> {
    if batch && supports_batch(&cfg.kind) {
        return Ok(Arc::new(BatchProvider::new(cfg)?));
    }
    build_provider(cfg)
}
