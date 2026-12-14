//! Arms: strategies that answer a task within a budget. Later arms register
//! themselves with [`register_arm`]; the runner does not change.

use super::checkers;
use super::suite::{Suite, Task};
use crate::llm::sched::{Budget, BudgetState, LlmScheduler};
use crate::llm::{ChatRequest, ChatResponse, Message, Usage};
use anyhow::{bail, Result};
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

/// A model reachable on a scheduler lane.
#[derive(Clone, Debug)]
pub struct ModelRef {
    /// `provider/model`, as results report it.
    pub label: String,
    pub lane: String,
    pub model: String,
    /// Context window hint for local models.
    pub num_ctx: Option<u32>,
}

/// Per task and trial; identical for every arm.
#[derive(Clone, Copy, Debug, Default)]
pub struct Limits {
    pub calls: Option<u64>,
    pub tokens: Option<u64>,
    /// Output cap of one request (0: 8192).
    pub max_output_tokens: u32,
    /// List-price dollars. No call or session starts once this much is spent.
    pub cost_usd: Option<f64>,
}

#[derive(Debug, Default)]
pub struct Spent {
    pub calls: u64,
    pub errors: u64,
    pub usage: Usage,
    pub cost_usd: f64,
    /// (call number, record), in call order; notes come last.
    pub transcript: Vec<(u64, Value)>,
    /// Scripts of agent sessions that hit the memory cap.
    pub script_killed_mem: u64,
}

#[derive(Debug)]
pub enum CallError {
    /// The call would exceed the budget; nothing was sent.
    Budget(String),
    Model(String),
}

impl std::fmt::Display for CallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CallError::Budget(s) => write!(f, "budget: {s}"),
            CallError::Model(s) => write!(f, "{s}"),
        }
    }
}

impl std::error::Error for CallError {}

/// Counts everything an arm spends on one task and enforces its budget.
pub(super) struct Meter {
    sched: Arc<LlmScheduler>,
    limits: Limits,
    state: BudgetState,
    spent: Mutex<Spent>,
}

impl Meter {
    fn check(&self, s: &Spent) -> std::result::Result<(), CallError> {
        let l = &self.limits;
        if let Some(k) = l.calls.filter(|k| s.calls >= *k) {
            return Err(CallError::Budget(format!("call budget of {k} used")));
        }
        if let Some(t) = l.tokens.filter(|t| s.usage.total_tokens() >= *t) {
            return Err(CallError::Budget(format!("token budget of {t} used")));
        }
        if let Some(x) = l.cost_usd.filter(|x| s.cost_usd >= *x) {
            return Err(CallError::Budget(format!("dollar budget of {x} used")));
        }
        Ok(())
    }

    /// Whether another call or session may start.
    pub fn open(&self) -> std::result::Result<(), CallError> {
        self.check(&self.spent.lock())
    }

    /// `usage` at `m`'s list price; unpriced (local) models cost 0.
    pub fn list_cost(&self, m: &ModelRef, usage: &Usage) -> f64 {
        self.sched.lane(&m.lane).and_then(|l| l.provider.model_price(&m.model)).map_or(0.0, |p| usage.cost_usd(&p))
    }

    pub fn sched(&self) -> &LlmScheduler {
        &self.sched
    }

    /// Scripts that hit the memory cap in a contained session.
    pub fn add_script_killed_mem(&self, n: u64) {
        self.spent.lock().script_killed_mem += n;
    }

    /// Spending that did not go through [`Meter::chat`] (a Claude Code session).
    pub fn record_external(&self, calls: u64, usage: &Usage, cost_usd: f64, error: bool, mut record: Value) {
        let mut s = self.spent.lock();
        s.calls += calls;
        s.errors += error as u64;
        s.usage += usage;
        s.cost_usd += cost_usd;
        let seq = s.calls;
        record["call"] = json!(seq);
        s.transcript.push((seq, record));
    }

    /// One request to `m`, counted against the budget. The transcript gets the
    /// messages from `log_from` on and the fields of `tag`.
    pub async fn chat(&self, m: &ModelRef, mut req: ChatRequest, log_from: usize, tag: Value) -> std::result::Result<ChatResponse, CallError> {
        let seq = {
            let mut s = self.spent.lock();
            self.check(&s)?;
            if let Some(t) = self.limits.tokens {
                req.max_tokens = req.max_tokens.min((t - s.usage.total_tokens()).min(u32::MAX as u64) as u32);
            }
            s.calls += 1;
            s.calls
        };
        let r = self.sched.chat(&m.lane, &req, "eval", &self.state, &|_| {}).await;
        let messages = &req.messages[log_from.min(req.messages.len())..];
        let mut record = json!({"call": seq, "model": m.label, "seed": req.seed, "messages": messages});
        if let (Some(to), Some(from)) = (record.as_object_mut(), tag.as_object()) {
            to.extend(from.clone());
        }
        let mut s = self.spent.lock();
        match r {
            Ok(resp) => {
                // The claude lane reports its own cost; others are priced by the list.
                let cost = resp.raw.as_ref().and_then(|v| v.get("total_cost_usd")).and_then(Value::as_f64).unwrap_or_else(|| self.list_cost(m, &resp.usage));
                s.usage += &resp.usage;
                s.cost_usd += cost;
                record["output"] = json!(resp.text);
                record["usage"] = json!(resp.usage);
                record["cost_usd"] = json!(cost);
                record["total_ms"] = json!(resp.total_ms);
                if !resp.tool_calls.is_empty() {
                    record["tool_calls"] = json!(resp.tool_calls);
                }
                s.transcript.push((seq, record));
                Ok(resp)
            }
            Err(e) => {
                s.errors += 1;
                record["error"] = json!(e.to_string());
                s.transcript.push((seq, record));
                Err(CallError::Model(e.to_string()))
            }
        }
    }
}

/// What an arm may use: the models, the budget and the public tests.
pub struct ArmCtx {
    pub suite: Arc<Suite>,
    pub models: Vec<ModelRef>,
    pub limits: Limits,
    /// Seed of this task and trial (the same for every arm).
    pub seed: u64,
    /// Judges answer equivalence; `None`: the cheapest of `models`.
    pub cluster_model: Option<ModelRef>,
    /// Wall-clock cap of one agent session.
    pub session_timeout: Duration,
    pub(super) meter: Arc<Meter>,
    /// Refused sessions so far and the last refusal's text.
    refusals: Mutex<(u64, Option<String>)>,
}

impl ArmCtx {
    pub fn new(suite: Arc<Suite>, sched: Arc<LlmScheduler>, models: Vec<ModelRef>, limits: Limits, seed: u64) -> ArmCtx {
        let meter = Arc::new(Meter { sched, limits, state: BudgetState::new(Budget::default()), spent: Mutex::default() });
        ArmCtx { suite, models, limits, seed, cluster_model: None, session_timeout: Duration::from_secs(super::agent::SESSION_TIMEOUT_S), meter, refusals: Mutex::default() }
    }

    pub fn prompt(&self, task: &Task) -> String {
        self.suite.prompt(task)
    }

    /// Calls still allowed, `None` when unlimited.
    pub fn calls_left(&self) -> Option<u64> {
        self.limits.calls.map(|k| k.saturating_sub(self.meter.spent.lock().calls))
    }

    /// Whether the budget still allows a new call or session.
    pub fn budget_open(&self) -> std::result::Result<(), CallError> {
        self.meter.open()
    }

    /// One call to `models[model % len]`, counted against the budget.
    pub async fn call(&self, model: usize, messages: Vec<Message>, sample: u64) -> std::result::Result<String, CallError> {
        self.call_model(&self.models[model % self.models.len()], messages, sample).await
    }

    /// [`ArmCtx::call`] to a model that need not be one of `models`.
    pub async fn call_model(&self, m: &ModelRef, messages: Vec<Message>, sample: u64) -> std::result::Result<String, CallError> {
        let seed = self.seed.wrapping_add(sample);
        let req = ChatRequest { model: m.model.clone(), messages, tools: vec![], native_tools: false, temperature: None, seed: Some(seed), max_tokens: self.max_output_tokens(), num_ctx: m.num_ctx };
        self.meter.chat(m, req, 0, Value::Null).await.map(|r| r.text)
    }

    /// The output cap of one request.
    pub(super) fn max_output_tokens(&self) -> u32 {
        if self.limits.max_output_tokens == 0 {
            8192
        } else {
            self.limits.max_output_tokens
        }
    }

    /// Run the task's public tests on an answer. `None` when the task is not
    /// code or has no public tests.
    pub async fn run_public_tests(&self, task: &Task, answer: &str) -> Option<bool> {
        self.public_verdict(task, answer).await.map(|v| v.pass)
    }

    /// [`ArmCtx::run_public_tests`] with the checker's detail (the first
    /// failing test's input, expected and actual output).
    pub async fn public_verdict(&self, task: &Task, answer: &str) -> Option<checkers::Verdict> {
        let checker = self.suite.meta.checker;
        let tests = task.public_tests.as_ref()?;
        if !checker.is_code() || tests.as_array().is_some_and(|a| a.is_empty()) || tests.as_str().is_some_and(|s| s.trim().is_empty()) {
            return None;
        }
        let timeout = Duration::from_secs(self.suite.meta.timeout_s.max(1));
        checkers::run_tests(checker, task, tests, answer, timeout).await.ok()
    }

    /// A session was refused: the arm goes on with the others.
    pub fn record_refusal(&self, message: &str) {
        let mut r = self.refusals.lock();
        r.0 += 1;
        r.1 = Some(message.to_string());
    }

    /// (refused sessions, the last refusal).
    pub fn refusals(&self) -> (u64, Option<String>) {
        self.refusals.lock().clone()
    }

    /// Add a record to the transcript.
    pub fn note(&self, note: Value) {
        self.meter.spent.lock().transcript.push((u64::MAX, note));
    }

    /// What has been spent so far.
    pub fn spent(&self) -> Spent {
        let s = self.meter.spent.lock();
        let mut transcript = s.transcript.clone();
        transcript.sort_by_key(|t| t.0);
        Spent { calls: s.calls, errors: s.errors, usage: s.usage.clone(), cost_usd: s.cost_usd, transcript, script_killed_mem: s.script_killed_mem }
    }

    /// An [`ArmOutput`] for `answer_text` with everything spent so far.
    pub fn output(&self, answer_text: String) -> ArmOutput {
        let s = self.spent();
        ArmOutput { answer_text, calls: s.calls, usage: s.usage, transcript: s.transcript.into_iter().map(|t| t.1).collect() }
    }
}

pub struct ArmOutput {
    pub answer_text: String,
    pub calls: u64,
    pub usage: Usage,
    pub transcript: Vec<Value>,
}

#[async_trait::async_trait]
pub trait Arm: Send + Sync {
    /// As written on the command line, e.g. `sc:5`.
    fn name(&self) -> String;
    /// `task` carries no answer and no hidden tests.
    async fn solve(&self, task: &Task, ctx: &ArmCtx) -> Result<ArmOutput>;
}

/// Builds an arm from the text after `name:` (empty without a colon).
pub type Factory = Arc<dyn Fn(&str) -> Result<Arc<dyn Arm>> + Send + Sync>;

static REGISTRY: LazyLock<Mutex<BTreeMap<String, Factory>>> = LazyLock::new(|| {
    let mut m: BTreeMap<String, Factory> = BTreeMap::new();
    m.insert(
        "single".into(),
        Arc::new(|p: &str| {
            if !p.is_empty() {
                bail!("single takes no parameter");
            }
            Ok(Arc::new(Single) as Arc<dyn Arm>)
        }),
    );
    m.insert("sc".into(), Arc::new(|p: &str| Ok(Arc::new(Samples { k: count(p)?, best_of: false }) as Arc<dyn Arm>)));
    m.insert("bon".into(), Arc::new(|p: &str| Ok(Arc::new(Samples { k: count(p)?, best_of: true }) as Arc<dyn Arm>)));
    m.insert("agent".into(), Arc::new(super::agent::agent_arm));
    m.insert("sc-agent".into(), Arc::new(super::agent::sc_agent_arm));
    m.insert("refute".into(), Arc::new(|p: &str| Ok(super::collective::refute_arm(count(p)?))));
    m.insert("claims".into(), Arc::new(|p: &str| Ok(super::collective::claims_arm(count(p)?))));
    m.insert("collective".into(), Arc::new(|p: &str| Ok(super::collective::collective_arm(count(p)?, crate::models::home_dir(), throng_engine::default_data_dir()))));
    m.insert("then".into(), Arc::new(then_arm));
    m.insert("ladder".into(), Arc::new(super::ladder::ladder_arm));
    m.insert("ladder-stress".into(), Arc::new(super::ladder::ladder_stress_arm));
    m.insert("fsamp".into(), Arc::new(|p: &str| super::formula::arm(p, false)));
    m.insert("fsamp-eg".into(), Arc::new(|p: &str| super::formula::arm(p, true)));
    Mutex::new(m)
});

fn count(p: &str) -> Result<u64> {
    match p.parse::<u64>() {
        Ok(k) if (1..=1000).contains(&k) => Ok(k),
        _ => bail!("expected a sample count, as in sc:5 or bon:8 (got '{p}')"),
    }
}

pub fn register_arm(name: &str, factory: Factory) {
    REGISTRY.lock().insert(name.to_string(), factory);
}

/// Look an arm up by its command-line form.
pub fn arm(spec: &str) -> Result<Arc<dyn Arm>> {
    let (name, param) = spec.split_once(':').unwrap_or((spec, ""));
    let found = REGISTRY.lock().get(name).cloned();
    match found {
        Some(f) => f(param),
        None => bail!("unknown arm '{spec}' (known: {})", REGISTRY.lock().keys().cloned().collect::<Vec<_>>().join(", ")),
    }
}

struct Single;

#[async_trait::async_trait]
impl Arm for Single {
    fn name(&self) -> String {
        "single".into()
    }
    async fn solve(&self, task: &Task, ctx: &ArmCtx) -> Result<ArmOutput> {
        match ctx.call(0, vec![Message::user(ctx.prompt(task))], 0).await {
            Ok(text) => Ok(ctx.output(text)),
            Err(CallError::Budget(_)) => Ok(ctx.output(String::new())),
            Err(e) => Err(e.into()),
        }
    }
}

/// `sc:k` (majority vote) and `bon:k` (first sample passing the public tests).
struct Samples {
    k: u64,
    best_of: bool,
}

/// The index of the earliest sample of the largest group; samples with no
/// extractable answer do not vote. Ties go to the earliest sample.
pub fn majority(keys: &[Option<String>]) -> Option<usize> {
    let mut best: Option<(usize, usize)> = None;
    for (i, key) in keys.iter().enumerate() {
        if key.is_none() || keys[..i].contains(key) {
            continue;
        }
        let n = keys.iter().filter(|k| *k == key).count();
        if best.map_or(true, |b| n > b.1) {
            best = Some((i, n));
        }
    }
    best.map(|b| b.0).or((!keys.is_empty()).then_some(0))
}

#[async_trait::async_trait]
impl Arm for Samples {
    fn name(&self) -> String {
        format!("{}:{}", if self.best_of { "bon" } else { "sc" }, self.k)
    }

    async fn solve(&self, task: &Task, ctx: &ArmCtx) -> Result<ArmOutput> {
        let prompt = ctx.prompt(task);
        let k = ctx.calls_left().map_or(self.k, |left| self.k.min(left));
        let one = |i: u64| ctx.call(i as usize, vec![Message::user(prompt.clone())], i);
        // Token and dollar budgets are only enforceable one call at a time.
        let results = if ctx.limits.tokens.is_some() || ctx.limits.cost_usd.is_some() {
            let mut v = Vec::new();
            for i in 0..k {
                v.push(one(i).await);
            }
            v
        } else {
            futures::future::join_all((0..k).map(one)).await
        };
        let mut samples = Vec::new();
        let mut failure = None;
        for r in results {
            match r {
                Ok(t) => samples.push(t),
                Err(CallError::Budget(_)) => {}
                Err(e) => failure = Some(e),
            }
        }
        if samples.is_empty() {
            return match failure {
                Some(e) => Err(e.into()),
                None => Ok(ctx.output(String::new())),
            };
        }
        if self.best_of {
            for (i, s) in samples.iter().enumerate() {
                if ctx.run_public_tests(task, s).await == Some(true) {
                    ctx.note(json!({"picked": i, "why": "passes the public tests"}));
                    return Ok(ctx.output(s.clone()));
                }
            }
        }
        let keys: Vec<_> = samples.iter().map(|s| checkers::normalize(ctx.suite.meta.checker, s)).collect();
        let i = majority(&keys).unwrap_or(0);
        ctx.note(json!({"picked": i, "why": "majority", "answers": keys}));
        Ok(ctx.output(samples.swap_remove(i)))
    }
}

/// `then:<stage>+<generator>`, e.g. `then:refute:3+sc:5`: the generator arm
/// answers, then the stage arm runs on the same task with that answer shown as
/// an earlier attempt to check. One budget covers both; the stage's answer is
/// the result. Built by `throng decide compose`.
fn then_arm(p: &str) -> Result<Arc<dyn Arm>> {
    let (stage, generator) = p.split_once('+').ok_or_else(|| anyhow::anyhow!("expected then:<stage>+<generator>, as in then:refute:3+sc:5 (got 'then:{p}')"))?;
    if stage.starts_with("then:") || generator.starts_with("then:") {
        bail!("then does not nest");
    }
    Ok(Arc::new(Then { stage: arm(stage)?, generator: arm(generator)?, name: format!("then:{p}") }))
}

struct Then {
    stage: Arc<dyn Arm>,
    generator: Arc<dyn Arm>,
    name: String,
}

#[async_trait::async_trait]
impl Arm for Then {
    fn name(&self) -> String {
        self.name.clone()
    }

    async fn solve(&self, task: &Task, ctx: &ArmCtx) -> Result<ArmOutput> {
        let first = self.generator.solve(task, ctx).await?;
        if first.answer_text.trim().is_empty() {
            return Ok(first);
        }
        let mut second = task.clone();
        second.prompt = format!("{}\n\nAn earlier attempt answered:\n{}\n\nCheck that attempt independently and give your own final answer.", task.prompt, first.answer_text);
        ctx.note(json!({"then": self.name, "generator_answer": first.answer_text}));
        self.stage.solve(&second, ctx).await
    }
}
