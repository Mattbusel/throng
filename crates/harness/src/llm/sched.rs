//! Global scheduler for model requests.
//!
//! Every agent's model call goes through here: per-provider concurrency
//! limits, a requests-per-minute token bucket, in-flight request dedup,
//! retries with exponential backoff and full jitter (honouring Retry-After),
//! a circuit breaker, and token/cost budgets per agent and per swarm with
//! hard stops.

use super::*;
use parking_lot::Mutex;
use serde::Serialize;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::{watch, Semaphore};

#[derive(Clone, Debug, Default, Serialize, serde::Deserialize)]
pub struct Budget {
    pub max_tokens: Option<u64>,
    pub max_cost_usd: Option<f64>,
    pub per_agent_tokens: Option<u64>,
}

pub struct BudgetState {
    pub cfg: Budget,
    tokens: AtomicU64,
    cost_micro: AtomicU64,
    usage_input: AtomicU64,
    usage_cache_read: AtomicU64,
    per_agent: Mutex<HashMap<String, u64>>,
    per_model: Mutex<HashMap<String, (u64, u64)>>,
    stopped: AtomicBool,
    reason: Mutex<Option<String>>,
}

impl BudgetState {
    pub fn new(cfg: Budget) -> BudgetState {
        BudgetState {
            cfg,
            tokens: AtomicU64::new(0),
            cost_micro: AtomicU64::new(0),
            usage_input: AtomicU64::new(0),
            usage_cache_read: AtomicU64::new(0),
            per_agent: Mutex::new(HashMap::new()),
            per_model: Mutex::new(HashMap::new()),
            stopped: AtomicBool::new(false),
            reason: Mutex::new(None),
        }
    }
    pub fn tokens(&self) -> u64 {
        self.tokens.load(Ordering::Relaxed)
    }
    /// Uncached prompt tokens and prompt tokens read from the provider's
    /// cache, summed over every agent so far.
    pub fn prompt_usage(&self) -> (u64, u64) {
        (self.usage_input.load(Ordering::Relaxed), self.usage_cache_read.load(Ordering::Relaxed))
    }
    pub fn cost_usd(&self) -> f64 {
        self.cost_micro.load(Ordering::Relaxed) as f64 / 1e6
    }
    /// Tokens attributed to one model (as named in requests).
    pub fn model_tokens(&self, model: &str) -> u64 {
        self.per_model.lock().get(model).map(|m| m.0).unwrap_or(0)
    }
    /// Cost in dollars attributed to one model.
    pub fn model_cost_usd(&self, model: &str) -> f64 {
        self.per_model.lock().get(model).map(|m| m.1 as f64 / 1e6).unwrap_or(0.0)
    }
    /// Per-model (tokens, cost) totals.
    pub fn models(&self) -> std::collections::BTreeMap<String, (u64, f64)> {
        self.per_model.lock().iter().map(|(k, v)| (k.clone(), (v.0, v.1 as f64 / 1e6))).collect()
    }
    fn note_model(&self, model: &str, tokens: u64, micro: u64) {
        let mut m = self.per_model.lock();
        let e = m.entry(model.to_string()).or_default();
        e.0 += tokens;
        e.1 += micro;
    }
    pub fn agent_tokens(&self, agent: &str) -> u64 {
        self.per_agent.lock().get(agent).copied().unwrap_or(0)
    }
    pub fn stopped(&self) -> Option<String> {
        if self.stopped.load(Ordering::SeqCst) {
            self.reason.lock().clone()
        } else {
            None
        }
    }
    pub fn stop(&self, why: &str) {
        let mut r = self.reason.lock();
        if r.is_none() {
            *r = Some(why.to_string());
        }
        self.stopped.store(true, Ordering::SeqCst);
    }
    fn precheck(&self, agent: &str) -> std::result::Result<(), String> {
        if let Some(r) = self.stopped() {
            return Err(r);
        }
        if let Some(max) = self.cfg.per_agent_tokens {
            if self.agent_tokens(agent) >= max {
                return Err(format!("agent token budget of {max} reached"));
            }
        }
        Ok(())
    }
    /// Usage reported by a worker that talks to its model itself (Claude
    /// Code): tokens as counted, cost in dollars as the worker reports it.
    pub fn record_external(&self, agent: &str, tokens: u64, cost_usd: f64) {
        let total = self.tokens.fetch_add(tokens, Ordering::Relaxed) + tokens;
        *self.per_agent.lock().entry(agent.to_string()).or_default() += tokens;
        let micro = (cost_usd * 1e6).round() as u64;
        let c = self.cost_micro.fetch_add(micro, Ordering::Relaxed) + micro;
        if let Some(max) = self.cfg.max_cost_usd {
            if c as f64 / 1e6 >= max {
                self.stop(&format!("swarm cost budget of ${max:.2} reached"));
            }
        }
        if let Some(max) = self.cfg.max_tokens {
            if total >= max {
                self.stop(&format!("swarm token budget of {max} reached"));
            }
        }
    }

    /// Count one response against the budgets. Tokens include cache reads and
    /// writes; cost bills those at the model's cache rates when it has them.
    fn record(&self, agent: &str, model: &str, u: &Usage, price: Option<pricing::ModelPrice>) {
        let t = u.total_tokens();
        self.usage_input.fetch_add(u.input_tokens, Ordering::Relaxed);
        self.usage_cache_read.fetch_add(u.cache_read_tokens, Ordering::Relaxed);
        self.note_model(model, t, price.as_ref().map(|p| (u.cost_usd(p) * 1e6).round() as u64).unwrap_or(0));
        let total = self.tokens.fetch_add(t, Ordering::Relaxed) + t;
        *self.per_agent.lock().entry(agent.to_string()).or_default() += t;
        if let Some(p) = price {
            let micro = (u.cost_usd(&p) * 1e6).round() as u64;
            let c = self.cost_micro.fetch_add(micro, Ordering::Relaxed) + micro;
            if let Some(max) = self.cfg.max_cost_usd {
                if c as f64 / 1e6 >= max {
                    self.stop(&format!("swarm cost budget of ${max:.2} reached"));
                }
            }
        }
        if let Some(max) = self.cfg.max_tokens {
            if total >= max {
                self.stop(&format!("swarm token budget of {max} reached"));
            }
        }
    }
}

#[derive(Debug)]
pub enum LlmError {
    Budget(String),
    Auth(String),
    Provider(String),
    Cancelled,
}

impl std::fmt::Display for LlmError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LlmError::Budget(s) => write!(f, "budget stop: {s}"),
            LlmError::Auth(s) => write!(f, "authentication error: {s}"),
            LlmError::Provider(s) => write!(f, "provider error: {s}"),
            LlmError::Cancelled => write!(f, "cancelled"),
        }
    }
}

impl std::error::Error for LlmError {}

struct Bucket {
    tokens: f64,
    last: Instant,
    rate: f64,
    cap: f64,
}

struct Breaker {
    fails: u32,
    open_until: Option<Instant>,
}

pub struct Lane {
    pub provider: Arc<dyn Provider>,
    sem: Arc<Semaphore>,
    pub concurrency: usize,
    bucket: Option<Mutex<Bucket>>,
    breaker: Mutex<Breaker>,
    inflight: AtomicUsize,
    waiting: AtomicUsize,
}

#[derive(Default)]
struct Counters {
    requests: AtomicU64,
    retries: AtomicU64,
    dedup_hits: AtomicU64,
    breaker_trips: AtomicU64,
    errors: AtomicU64,
    input_tokens: AtomicU64,
    output_tokens: AtomicU64,
    cache_read_tokens: AtomicU64,
    cache_write_tokens: AtomicU64,
    stream_chunks: AtomicU64,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct LlmMetrics {
    pub requests: u64,
    pub retries: u64,
    pub dedup_hits: u64,
    pub breaker_trips: u64,
    pub errors: u64,
    /// Uncached prompt tokens.
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// Prompt tokens served from a provider's prompt cache.
    pub cache_read_tokens: u64,
    /// Prompt tokens written to a provider's prompt cache.
    pub cache_write_tokens: u64,
    pub inflight: usize,
    pub waiting: usize,
    /// Output tokens per second over the last 5 seconds (from streamed chunks).
    pub tokens_per_sec: f64,
}

type Shared = watch::Sender<Option<std::result::Result<ChatResponse, String>>>;

impl Lane {
    /// Hold one of the lane's slots, for work that reaches the provider
    /// outside [`LlmScheduler::chat`] (a whole Claude Code session).
    pub async fn slot(&self) -> Option<tokio::sync::OwnedSemaphorePermit> {
        self.sem.clone().acquire_owned().await.ok()
    }
}

pub struct LlmScheduler {
    lanes: Mutex<HashMap<String, Arc<Lane>>>,
    dedup: Mutex<HashMap<[u8; 32], Shared>>,
    c: Counters,
    window: Mutex<VecDeque<(Instant, u64)>>,
    /// The arena's fault hook for model calls (see throng_engine::faults).
    #[cfg(feature = "arena")]
    faults: parking_lot::RwLock<Option<Arc<dyn throng_engine::faults::FaultHook>>>,
}

impl Default for LlmScheduler {
    fn default() -> Self {
        Self::new()
    }
}

impl LlmScheduler {
    pub fn new() -> LlmScheduler {
        LlmScheduler {
            lanes: Mutex::new(HashMap::new()),
            dedup: Mutex::new(HashMap::new()),
            c: Counters::default(),
            window: Mutex::new(VecDeque::new()),
            #[cfg(feature = "arena")]
            faults: parking_lot::RwLock::new(None),
        }
    }

    /// Arena: route every model call through `hook`.
    #[cfg(feature = "arena")]
    pub fn set_faults(&self, hook: Option<Arc<dyn throng_engine::faults::FaultHook>>) {
        *self.faults.write() = hook;
    }

    /// One provider call, through the arena's fault hook when one is set.
    async fn provider_call(&self, lane: &Lane, req: &ChatRequest, _agent: &str, on_delta: Delta<'_>) -> std::result::Result<ChatResponse, ProviderError> {
        #[cfg(feature = "arena")]
        {
            use throng_engine::faults::ModelFault;
            let fault = self.faults.read().clone().and_then(|h| h.model_call(_agent));
            match fault {
                Some(ModelFault::Status { code, message }) => return Err(ProviderError::from_status(code, message, None)),
                Some(ModelFault::Delay { ms }) => tokio::time::sleep(Duration::from_millis(ms)).await,
                Some(ModelFault::Truncate { keep_chars }) => {
                    let mut r = lane.provider.chat(req, on_delta).await?;
                    r.text = r.text.chars().take(keep_chars).collect();
                    r.tool_calls.clear();
                    r.stop = "max_tokens".into();
                    return Ok(r);
                }
                Some(ModelFault::MalformedToolCall) => {
                    let mut r = lane.provider.chat(req, on_delta).await?;
                    match r.tool_calls.first_mut() {
                        Some(c) => {
                            let raw: String = c.args.to_string().chars().take(40).collect();
                            c.args = serde_json::json!({ "_malformed": format!("{raw}\u{0}{{\"") });
                        }
                        None => r.text = r.text.replace("}</tool>", "</tool>"),
                    }
                    return Ok(r);
                }
                None => {}
            }
        }
        lane.provider.chat(req, on_delta).await
    }

    /// Register (or replace) a provider lane.
    pub fn add_lane(&self, id: &str, provider: Arc<dyn Provider>, concurrency: usize, rpm: Option<u32>) -> Arc<Lane> {
        let bucket = rpm.filter(|r| *r > 0).map(|r| {
            let rate = r as f64 / 60.0;
            Mutex::new(Bucket { tokens: rate.max(1.0), last: Instant::now(), rate, cap: rate.max(1.0) })
        });
        let lane = Arc::new(Lane {
            provider,
            sem: Arc::new(Semaphore::new(concurrency.max(1))),
            concurrency: concurrency.max(1),
            bucket,
            breaker: Mutex::new(Breaker { fails: 0, open_until: None }),
            inflight: AtomicUsize::new(0),
            waiting: AtomicUsize::new(0),
        });
        self.lanes.lock().insert(id.to_string(), lane.clone());
        lane
    }

    pub fn lane(&self, id: &str) -> Option<Arc<Lane>> {
        self.lanes.lock().get(id).cloned()
    }

    pub fn metrics(&self) -> LlmMetrics {
        let lanes = self.lanes.lock();
        let (inflight, waiting) = lanes.values().fold((0, 0), |a, l| (a.0 + l.inflight.load(Ordering::Relaxed), a.1 + l.waiting.load(Ordering::Relaxed)));
        let tps = {
            let mut w = self.window.lock();
            let cut = Instant::now() - Duration::from_secs(5);
            while w.front().map(|x| x.0 < cut).unwrap_or(false) {
                w.pop_front();
            }
            w.iter().map(|x| x.1).sum::<u64>() as f64 / 5.0
        };
        LlmMetrics {
            requests: self.c.requests.load(Ordering::Relaxed),
            retries: self.c.retries.load(Ordering::Relaxed),
            dedup_hits: self.c.dedup_hits.load(Ordering::Relaxed),
            breaker_trips: self.c.breaker_trips.load(Ordering::Relaxed),
            errors: self.c.errors.load(Ordering::Relaxed),
            input_tokens: self.c.input_tokens.load(Ordering::Relaxed),
            output_tokens: self.c.output_tokens.load(Ordering::Relaxed),
            cache_read_tokens: self.c.cache_read_tokens.load(Ordering::Relaxed),
            cache_write_tokens: self.c.cache_write_tokens.load(Ordering::Relaxed),
            inflight,
            waiting,
            tokens_per_sec: tps,
        }
    }

    fn note_chunk(&self) {
        self.c.stream_chunks.fetch_add(1, Ordering::Relaxed);
        let now = Instant::now();
        let mut w = self.window.lock();
        match w.back_mut() {
            Some(b) if now.duration_since(b.0) < Duration::from_millis(100) => b.1 += 1,
            _ => w.push_back((now, 1)),
        }
        if w.len() > 200 {
            w.pop_front();
        }
    }

    async fn rate_wait(lane: &Lane) {
        let Some(b) = &lane.bucket else { return };
        loop {
            let wait = {
                let mut b = b.lock();
                let now = Instant::now();
                let dt = now.duration_since(b.last).as_secs_f64();
                b.tokens = (b.tokens + dt * b.rate).min(b.cap);
                b.last = now;
                if b.tokens >= 1.0 {
                    b.tokens -= 1.0;
                    return;
                }
                Duration::from_secs_f64((1.0 - b.tokens) / b.rate)
            };
            tokio::time::sleep(wait).await;
        }
    }

    /// Send one chat request through the lane with all protections applied.
    pub async fn chat(&self, lane_id: &str, req: &ChatRequest, agent: &str, budget: &BudgetState, on_delta: Delta<'_>) -> std::result::Result<ChatResponse, LlmError> {
        budget.precheck(agent).map_err(LlmError::Budget)?;
        let lane = self.lane(lane_id).ok_or_else(|| LlmError::Provider(format!("no provider lane '{lane_id}'")))?;
        // In-flight dedup for deterministic requests only.
        let dedup_key = if req.temperature == Some(0.0) {
            let mut h = blake3::Hasher::new();
            h.update(lane_id.as_bytes());
            h.update(serde_json::to_string(req).unwrap_or_default().as_bytes());
            Some(*h.finalize().as_bytes())
        } else {
            None
        };
        if let Some(k) = dedup_key {
            let follower = {
                let mut d = self.dedup.lock();
                match d.get(&k) {
                    Some(c) => Some(c.subscribe()),
                    None => {
                        let (tx, _) = watch::channel(None);
                        d.insert(k, tx);
                        None
                    }
                }
            };
            if let Some(mut rx) = follower {
                self.c.dedup_hits.fetch_add(1, Ordering::Relaxed);
                let r = match rx.wait_for(|v| v.is_some()).await {
                    Ok(v) => v.clone().unwrap_or_else(|| Err("dedup leader vanished".into())),
                    Err(_) => Err("dedup leader vanished".to_string()),
                };
                return match r {
                    Ok(resp) => {
                        on_delta(&resp.text);
                        Ok(resp)
                    }
                    Err(e) => Err(LlmError::Provider(e)),
                };
            }
            let r = self.chat_inner(&lane, req, agent, budget, on_delta).await;
            let shared = match &r {
                Ok(x) => Ok(x.clone()),
                Err(e) => Err(e.to_string()),
            };
            if let Some(tx) = self.dedup.lock().remove(&k) {
                let _ = tx.send(Some(shared));
            }
            return r;
        }
        self.chat_inner(&lane, req, agent, budget, on_delta).await
    }

    async fn chat_inner(&self, lane: &Lane, req: &ChatRequest, agent: &str, budget: &BudgetState, on_delta: Delta<'_>) -> std::result::Result<ChatResponse, LlmError> {
        let mut attempt = 0u32;
        loop {
            // Circuit breaker: wait out an open circuit (then half-open probe).
            let open_for = {
                let b = lane.breaker.lock();
                b.open_until.map(|t| t.saturating_duration_since(Instant::now()))
            };
            if let Some(d) = open_for {
                if !d.is_zero() {
                    tokio::time::sleep(d).await;
                }
            }
            let permit = {
                let _w = Gauge::up(&lane.waiting);
                lane.sem.clone().acquire_owned().await
            };
            let _permit = permit.map_err(|_| LlmError::Cancelled)?;
            Self::rate_wait(lane).await;
            budget.precheck(agent).map_err(LlmError::Budget)?;
            let inflight = Gauge::up(&lane.inflight);
            self.c.requests.fetch_add(1, Ordering::Relaxed);
            let wrapped = |s: &str| {
                self.note_chunk();
                on_delta(s);
            };
            let r = self.provider_call(lane, req, agent, &wrapped).await;
            drop(inflight);
            match r {
                Ok(resp) => {
                    {
                        let mut b = lane.breaker.lock();
                        b.fails = 0;
                        b.open_until = None;
                    }
                    self.c.input_tokens.fetch_add(resp.usage.input_tokens, Ordering::Relaxed);
                    self.c.output_tokens.fetch_add(resp.usage.output_tokens, Ordering::Relaxed);
                    self.c.cache_read_tokens.fetch_add(resp.usage.cache_read_tokens, Ordering::Relaxed);
                    self.c.cache_write_tokens.fetch_add(resp.usage.cache_write_tokens, Ordering::Relaxed);
                    budget.record(agent, &req.model, &resp.usage, lane.provider.model_price(&req.model));
                    return Ok(resp);
                }
                Err(e) => {
                    self.c.errors.fetch_add(1, Ordering::Relaxed);
                    if e.auth {
                        return Err(LlmError::Auth(e.message));
                    }
                    if !e.retryable || super::model_retries(std::env::var("THRONG_MODEL_RETRIES").ok().as_deref()).is_some_and(|max| attempt >= max) {
                        return Err(LlmError::Provider(e.to_string()));
                    }
                    {
                        let mut b = lane.breaker.lock();
                        b.fails += 1;
                        if b.fails >= 5 && b.open_until.is_none() {
                            b.open_until = Some(Instant::now() + Duration::from_secs(20));
                            self.c.breaker_trips.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    self.c.retries.fetch_add(1, Ordering::Relaxed);
                    let base = 500u64.saturating_mul(1 << attempt.min(6)).min(30_000);
                    let delay = e.retry_after_ms.unwrap_or_else(|| fastrand::u64(0..=base));
                    tokio::time::sleep(Duration::from_millis(delay.max(50))).await;
                    attempt += 1;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU32;

    #[test]
    fn model_call_limits_come_from_the_environment_values() {
        use std::time::Duration;
        assert_eq!(crate::llm::model_call_timeout(None), Some(Duration::from_secs(900)));
        assert_eq!(crate::llm::model_call_timeout(Some("0")), None, "0: no limit (router worker sessions)");
        assert_eq!(crate::llm::model_call_timeout(Some(" 120 ")), Some(Duration::from_secs(120)));
        assert_eq!(crate::llm::model_call_timeout(Some("x")), Some(Duration::from_secs(900)));
        assert_eq!(crate::llm::model_retries(None), Some(5));
        assert_eq!(crate::llm::model_retries(Some("0")), None, "0: retry transient failures for as long as the session runs");
        assert_eq!(crate::llm::model_retries(Some("8")), Some(8));
    }

    struct Flaky {
        calls: AtomicU32,
        fail_first: u32,
    }

    #[async_trait::async_trait]
    impl Provider for Flaky {
        fn id(&self) -> &str {
            "flaky"
        }
        fn kind(&self) -> &str {
            "test"
        }
        fn price(&self, _m: &str) -> Option<(f64, f64)> {
            Some((1.0, 2.0))
        }
        async fn chat(&self, _r: &ChatRequest, d: Delta<'_>) -> std::result::Result<ChatResponse, ProviderError> {
            let n = self.calls.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(30)).await;
            if n < self.fail_first {
                return Err(ProviderError::from_status(503, "busy".into(), Some(10)));
            }
            d("ok");
            Ok(ChatResponse { text: "ok".into(), usage: Usage { input_tokens: 100, output_tokens: 50, ..Default::default() }, ..Default::default() })
        }
    }

    fn req(t: Option<f32>) -> ChatRequest {
        ChatRequest { model: "m".into(), messages: vec![Message::user("x")], tools: vec![], native_tools: false, temperature: t, seed: None, max_tokens: 10, num_ctx: None }
    }

    #[tokio::test]
    async fn retries_then_succeeds_and_budgets() {
        let s = LlmScheduler::new();
        s.add_lane("p", Arc::new(Flaky { calls: AtomicU32::new(0), fail_first: 2 }), 2, None);
        let b = BudgetState::new(Budget { max_tokens: Some(400), ..Default::default() });
        let r = s.chat("p", &req(Some(0.5)), "a", &b, &|_| {}).await.unwrap();
        assert_eq!(r.text, "ok");
        assert_eq!(s.metrics().retries, 2);
        assert_eq!(b.tokens(), 150);
        assert!((b.cost_usd() - 0.0002).abs() < 1e-9);
        s.chat("p", &req(Some(0.5)), "a", &b, &|_| {}).await.unwrap();
        s.chat("p", &req(Some(0.5)), "a", &b, &|_| {}).await.unwrap();
        // 450 tokens >= 400: hard stop
        let e = s.chat("p", &req(Some(0.5)), "a", &b, &|_| {}).await.unwrap_err();
        assert!(matches!(e, LlmError::Budget(_)));
    }

    /// Answers with a fixed usage and has Anthropic-style cache prices.
    struct Cached(Usage);

    #[async_trait::async_trait]
    impl Provider for Cached {
        fn id(&self) -> &str {
            "cached"
        }
        fn kind(&self) -> &str {
            "test"
        }
        fn price(&self, _m: &str) -> Option<(f64, f64)> {
            Some((3.0, 15.0))
        }
        fn model_price(&self, _m: &str) -> Option<pricing::ModelPrice> {
            Some(pricing::ModelPrice { input: 3.0, output: 15.0, cache_read: Some(0.3), cache_write: Some(3.75) })
        }
        async fn chat(&self, _r: &ChatRequest, _d: Delta<'_>) -> std::result::Result<ChatResponse, ProviderError> {
            Ok(ChatResponse { text: "ok".into(), usage: self.0.clone(), ..Default::default() })
        }
    }

    #[tokio::test]
    async fn cache_tokens_counted_and_billed_at_cache_rates() {
        let s = LlmScheduler::new();
        let cached = Usage { input_tokens: 1_000, output_tokens: 500, cache_read_tokens: 90_000, cache_write_tokens: 9_000 };
        s.add_lane("p", Arc::new(Cached(cached.clone())), 2, None);
        let b = BudgetState::new(Budget::default());
        s.chat("p", &req(Some(0.5)), "a", &b, &|_| {}).await.unwrap();
        // Totals include cache reads and writes.
        assert_eq!(b.tokens(), 100_500);
        assert_eq!(b.agent_tokens("a"), 100_500);
        let m = s.metrics();
        assert_eq!((m.input_tokens, m.output_tokens, m.cache_read_tokens, m.cache_write_tokens), (1_000, 500, 90_000, 9_000));
        // 1k*3 + 500*15 + 90k*0.3 + 9k*3.75 = 3000 + 7500 + 27000 + 33750 micro-dollars
        assert!((b.cost_usd() - 0.07125).abs() < 1e-9, "{}", b.cost_usd());

        // The same prompt sent uncached costs more.
        let s2 = LlmScheduler::new();
        let plain = Usage { input_tokens: 100_000, output_tokens: 500, ..Default::default() };
        s2.add_lane("p", Arc::new(Cached(plain)), 2, None);
        let b2 = BudgetState::new(Budget::default());
        s2.chat("p", &req(Some(0.5)), "a", &b2, &|_| {}).await.unwrap();
        assert_eq!(b2.tokens(), b.tokens());
        assert!(b.cost_usd() < b2.cost_usd(), "cached {} vs uncached {}", b.cost_usd(), b2.cost_usd());
    }

    #[tokio::test]
    async fn cost_budget_stops_on_cache_cost() {
        let s = LlmScheduler::new();
        // Only cache writes: 1M tokens at $3.75/M.
        s.add_lane("p", Arc::new(Cached(Usage { cache_write_tokens: 1_000_000, ..Default::default() })), 2, None);
        let b = BudgetState::new(Budget { max_cost_usd: Some(3.5), ..Default::default() });
        s.chat("p", &req(Some(0.5)), "a", &b, &|_| {}).await.unwrap();
        assert!((b.cost_usd() - 3.75).abs() < 1e-9);
        assert!(matches!(s.chat("p", &req(Some(0.5)), "a", &b, &|_| {}).await.unwrap_err(), LlmError::Budget(_)));
    }

    #[tokio::test]
    async fn dedups_identical_deterministic_requests() {
        let s = Arc::new(LlmScheduler::new());
        let p = Arc::new(Flaky { calls: AtomicU32::new(0), fail_first: 0 });
        s.add_lane("p", p.clone(), 8, None);
        let b = Arc::new(BudgetState::new(Budget::default()));
        let mut hs = Vec::new();
        for _ in 0..6 {
            let s = s.clone();
            let b = b.clone();
            hs.push(tokio::spawn(async move { s.chat("p", &req(Some(0.0)), "a", &b, &|_| {}).await.unwrap() }));
        }
        for h in hs {
            h.await.unwrap();
        }
        assert_eq!(p.calls.load(Ordering::SeqCst), 1);
        assert_eq!(s.metrics().dedup_hits, 5);
    }

    #[tokio::test]
    async fn concurrency_limit_holds() {
        struct Slow(AtomicUsize, AtomicUsize);
        #[async_trait::async_trait]
        impl Provider for Slow {
            fn id(&self) -> &str {
                "slow"
            }
            fn kind(&self) -> &str {
                "test"
            }
            fn price(&self, _m: &str) -> Option<(f64, f64)> {
                None
            }
            async fn chat(&self, _r: &ChatRequest, _d: Delta<'_>) -> std::result::Result<ChatResponse, ProviderError> {
                let now = self.0.fetch_add(1, Ordering::SeqCst) + 1;
                self.1.fetch_max(now, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(20)).await;
                self.0.fetch_sub(1, Ordering::SeqCst);
                Ok(ChatResponse::default())
            }
        }
        let s = Arc::new(LlmScheduler::new());
        let p = Arc::new(Slow(AtomicUsize::new(0), AtomicUsize::new(0)));
        s.add_lane("p", p.clone(), 3, None);
        let b = Arc::new(BudgetState::new(Budget::default()));
        let hs: Vec<_> = (0..20)
            .map(|_| {
                let (s, b) = (s.clone(), b.clone());
                tokio::spawn(async move { s.chat("p", &req(Some(0.7)), "a", &b, &|_| {}).await.unwrap() })
            })
            .collect();
        for h in hs {
            h.await.unwrap();
        }
        assert_eq!(p.1.load(Ordering::SeqCst), 3);
    }
}

/// Counts something while it exists. Agents are cancelled by dropping their
/// future mid-request, so a gauge must come back down on drop, not on return.
struct Gauge<'a>(&'a AtomicUsize);

impl<'a> Gauge<'a> {
    fn up(a: &'a AtomicUsize) -> Gauge<'a> {
        a.fetch_add(1, Ordering::Relaxed);
        Gauge(a)
    }
}

impl Drop for Gauge<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}
