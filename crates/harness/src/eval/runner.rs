//! Run every arm on every task and trial, with resume and provenance.

use super::arms::{self, ArmCtx, Limits, ModelRef};
use super::checkers::{self, Verdict};
use super::failure::{self, Failure, Kind};
use super::heldout;
use super::report;
use super::suite::{Split, Suite, Task};
use crate::llm::sched::LlmScheduler;
use anyhow::{bail, Context, Result};
use futures::StreamExt;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::HashSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Clone, Debug)]
pub struct RunConfig {
    pub suite: PathBuf,
    pub arms: Vec<String>,
    pub trials: u64,
    pub budget_calls: Option<u64>,
    pub budget_tokens: Option<u64>,
    pub limit: Option<usize>,
    pub tasks: Vec<String>,
    /// Arm x task x trial runs in flight.
    pub parallel: usize,
    pub out: PathBuf,
    pub seed: u64,
    pub max_output_tokens: u32,
    /// List-price dollars per arm, task and trial.
    pub budget_usd: Option<f64>,
    /// Judge of answer equivalence; its lane must be registered. `None`: the
    /// cheapest of the models.
    pub cluster_model: Option<ModelRef>,
    /// Wall-clock cap of one agent session.
    pub session_timeout_s: u64,
    /// Project folder holding `.throng/decide`, for the held-out lock.
    pub root: PathBuf,
    /// Decision record and slug that unlock a `split = "test"` suite.
    pub decision: Option<String>,
    pub decide_slug: Option<String>,
    /// Continue the run in `out`; a test suite takes `tasks` and `limit` only then.
    pub resume: bool,
}

impl RunConfig {
    pub fn new(suite: impl Into<PathBuf>, out: impl Into<PathBuf>, arms: &[&str]) -> RunConfig {
        RunConfig {
            suite: suite.into(),
            arms: arms.iter().map(|s| s.to_string()).collect(),
            trials: 1,
            budget_calls: None,
            budget_tokens: None,
            limit: None,
            tasks: vec![],
            parallel: 1,
            out: out.into(),
            seed: 0,
            max_output_tokens: 8192,
            budget_usd: None,
            cluster_model: None,
            session_timeout_s: super::agent::SESSION_TIMEOUT_S,
            root: ".".into(),
            decision: None,
            decide_slug: None,
            resume: false,
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Metrics {
    /// 0 or 1.
    pub pass: u8,
    pub score: f64,
    pub calls: u64,
    /// Prompt tokens, cache reads and writes included.
    pub tokens_in: u64,
    pub tokens_out: u64,
    pub cost_usd: f64,
    pub latency_s: f64,
    /// 1 when the run ended in a refusal or safeguard block, else 0.
    #[serde(default)]
    pub refused: u8,
    /// Sessions of a multi-session arm that were refused.
    #[serde(default)]
    pub refused_sessions: u64,
    /// Scripts of the arm's sessions that hit the per-process or per-job
    /// memory cap (THRONG_SCRIPT_MEM_GB).
    #[serde(default)]
    pub script_killed_mem: u64,
    /// 1 when the arm handed back an answer the checker can read (for code,
    /// a python block): the arm said "done". `answered` and `pass` 0 is a
    /// false "done".
    #[serde(default)]
    pub answered: u8,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Row {
    pub run_id: String,
    pub suite: String,
    pub task: String,
    pub arm: String,
    pub trial: u64,
    pub models: Vec<String>,
    pub metrics: Metrics,
    pub output_file: String,
    pub output_blake3: String,
    pub rescore_command: String,
    pub commit: String,
    /// Set when the run ended in a terminal failure; its metrics are pass 0.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<Failure>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RunInfo {
    pub run_id: String,
    pub suite: String,
    pub suite_version: String,
    pub suite_hash: String,
    pub arms: Vec<String>,
    pub models: Vec<String>,
    pub trials: u64,
    pub budget_calls: Option<u64>,
    pub budget_tokens: Option<u64>,
    #[serde(default)]
    pub budget_usd: Option<f64>,
    #[serde(default)]
    pub cluster_model: Option<String>,
    #[serde(default = "default_session_timeout")]
    pub session_timeout_s: u64,
    pub max_output_tokens: u32,
    pub parallel: usize,
    pub seed: u64,
    pub throng_version: String,
    pub commit: String,
    /// Unix seconds.
    pub start: u64,
    pub end: Option<u64>,
    /// The record that unlocked a held-out suite.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decide_slug: Option<String>,
}

fn default_session_timeout() -> u64 {
    super::agent::SESSION_TIMEOUT_S
}

#[derive(Clone, Debug, Default)]
pub struct RunReport {
    /// Rows written by this invocation.
    pub written: usize,
    /// Already in results.jsonl.
    pub skipped: usize,
    /// Runs that failed (no row; the next run retries them).
    pub errors: Vec<String>,
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// The commit this build or checkout is at.
fn commit() -> String {
    if let Some(c) = option_env!("THRONG_COMMIT") {
        return c.to_string();
    }
    let mut c = std::process::Command::new("git");
    c.args(["rev-parse", "HEAD"]).stdin(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000);
    }
    c.output().ok().filter(|o| o.status.success()).map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_else(|| "unknown".into())
}

/// A task id or arm name as a file name; a hash keeps changed names apart.
fn file_name(s: &str) -> String {
    let clean: String = s.chars().map(|c| if c.is_ascii_alphanumeric() || "-_.".contains(c) { c } else { '-' }).take(80).collect();
    if clean == s && !clean.starts_with('.') {
        clean
    } else {
        format!("{}-{}", clean.trim_start_matches('.'), &blake3::hash(s.as_bytes()).to_hex()[..8])
    }
}

fn quoted(s: &str) -> String {
    if !s.is_empty() && s.chars().all(|c| c.is_alphanumeric() || "-_./\\:".contains(c)) {
        s.to_string()
    } else {
        format!("\"{}\"", s.replace('"', "\\\""))
    }
}

/// Rows of results.jsonl; a line cut short by a crash is ignored.
pub fn read_rows(out: &Path) -> Result<Vec<Row>> {
    let path = out.join("results.jsonl");
    match std::fs::read_to_string(&path) {
        Ok(s) => Ok(s.lines().filter_map(|l| serde_json::from_str(l).ok()).collect()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(vec![]),
        Err(e) => Err(e).with_context(|| path.display().to_string()),
    }
}

/// Re-run the checker on a stored output.
pub async fn rescore(suite: &Path, task: &str, output: &Path) -> Result<Verdict> {
    let suite = Suite::load(suite)?;
    let t = suite.task(task).with_context(|| format!("suite {} has no task '{task}'", suite.meta.name))?;
    checkers::check(&suite, t, output).await
}

struct Job {
    arm: Arc<dyn arms::Arm>,
    task: Task,
    trial: u64,
}

struct Shared {
    suite: Arc<Suite>,
    sched: Arc<LlmScheduler>,
    models: Vec<ModelRef>,
    limits: Limits,
    cluster_model: Option<ModelRef>,
    info: RunInfo,
    out: PathBuf,
    results: Mutex<std::fs::File>,
}

/// Solve one job, store its output, score it and append its row.
async fn one(sh: &Shared, job: &Job) -> Result<()> {
    let info = &sh.info;
    let name = job.arm.name();
    // Every arm gets the same seed for a task and trial.
    let h = blake3::hash(format!("{}\0{}\0{}", info.seed, job.task.id, job.trial).as_bytes());
    let mut first = [0u8; 8];
    first.copy_from_slice(&h.as_bytes()[..8]);
    let seed = u64::from_le_bytes(first) >> 16;
    let mut ctx = ArmCtx::new(sh.suite.clone(), sh.sched.clone(), sh.models.clone(), sh.limits, seed);
    ctx.cluster_model = sh.cluster_model.clone();
    ctx.session_timeout = Duration::from_secs(info.session_timeout_s.max(1));
    let t0 = Instant::now();
    let solved = job.arm.solve(&job.task.public(), &ctx).await;
    let latency_s = t0.elapsed().as_secs_f64();
    // The context's counts, not the arm's own report.
    let spent = ctx.spent();
    let (refused_sessions, _) = ctx.refusals();
    let mut fail: Option<Failure> = None;
    let mut answer = String::new();
    let mut transcript: Vec<serde_json::Value> = spent.transcript.iter().map(|t| t.1.clone()).collect();
    match solved {
        Ok(o) => {
            answer = o.answer_text;
            transcript = o.transcript;
            if answer.trim().is_empty() {
                let out_of_turns = transcript.iter().any(|t| t["subtype"] == "error_max_turns");
                if out_of_turns || (spent.calls > 0 && ctx.budget_open().is_err()) {
                    fail = Some(Failure::new(Kind::Budget, "the session exhausted its budget without an answer"));
                }
            }
        }
        Err(e) => {
            let msg = format!("{e:#}");
            match failure::classify(&msg) {
                Some(f) => {
                    transcript.push(json!({"error": msg}));
                    fail = Some(f);
                }
                None => return Err(e),
            }
        }
    }
    let dir = sh.out.join("outputs").join(file_name(&name));
    std::fs::create_dir_all(&dir)?;
    let file = dir.join(format!("{}-{}.json", file_name(&job.task.id), job.trial));
    let mut body = json!({
        "run_id": info.run_id, "suite": info.suite, "task": job.task.id, "arm": name, "trial": job.trial,
        "answer_text": answer, "calls": spent.calls, "call_errors": spent.errors,
        "usage": spent.usage, "cost_usd": spent.cost_usd, "latency_s": latency_s, "transcript": transcript,
    });
    if let Some(f) = &fail {
        body["failure"] = json!(f);
        body["error"] = json!(f.message);
    }
    let body = serde_json::to_string_pretty(&body)?;
    std::fs::write(&file, &body)?;
    let full = sh.suite.task(&job.task.id).context("task vanished")?;
    let verdict = if fail.is_some() {
        checkers::Verdict { pass: false, score: 0.0, detail: String::new() }
    } else {
        match checkers::check(&sh.suite, full, &file).await {
            Ok(v) => v,
            Err(e) => {
                // A checker that crashes on a well-formed output will crash again.
                let f = Failure::new(Kind::Arm, &format!("checker failed: {e:#}"));
                let mut v: serde_json::Value = serde_json::from_str(&body)?;
                v["failure"] = json!(f);
                v["error"] = json!(f.message);
                std::fs::write(&file, serde_json::to_string_pretty(&v)?)?;
                fail = Some(f);
                checkers::Verdict { pass: false, score: 0.0, detail: String::new() }
            }
        }
    };
    let body = std::fs::read_to_string(&file)?;
    let output_file = file.to_string_lossy().into_owned();
    let refused = fail.as_ref().is_some_and(|f| f.refused()) as u8;
    let row = Row {
        run_id: info.run_id.clone(),
        suite: info.suite.clone(),
        task: job.task.id.clone(),
        arm: name,
        trial: job.trial,
        models: info.models.clone(),
        metrics: Metrics {
            pass: verdict.pass as u8,
            score: verdict.score,
            calls: spent.calls,
            tokens_in: spent.usage.prompt_tokens(),
            tokens_out: spent.usage.output_tokens,
            cost_usd: spent.cost_usd,
            latency_s,
            refused,
            refused_sessions,
            script_killed_mem: spent.script_killed_mem,
            answered: (fail.is_none() && checkers::normalize(sh.suite.meta.checker, &answer).is_some()) as u8,
        },
        rescore_command: format!("throng eval rescore --suite {} --task {} --output {}", quoted(&sh.suite.dir.to_string_lossy()), quoted(&job.task.id), quoted(&output_file)),
        output_file,
        output_blake3: blake3::hash(body.as_bytes()).to_hex().to_string(),
        commit: info.commit.clone(),
        failure: fail,
    };
    let line = format!("{}\n", serde_json::to_string(&row)?);
    sh.results.lock().write_all(line.as_bytes())?;
    Ok(())
}

pub async fn run(cfg: RunConfig, sched: Arc<LlmScheduler>, models: Vec<ModelRef>) -> Result<RunReport> {
    let suite = Arc::new(Suite::load(&cfg.suite)?);
    if models.is_empty() {
        bail!("no models");
    }
    if cfg.budget_usd.is_some_and(|x| !x.is_finite() || x < 0.0) {
        bail!("the dollar budget must be a number of at least 0");
    }
    let mut arm_list: Vec<Arc<dyn arms::Arm>> = Vec::new();
    for a in &cfg.arms {
        let a = arms::arm(a)?;
        if !arm_list.iter().any(|b| b.name() == a.name()) {
            arm_list.push(a);
        }
    }
    if arm_list.is_empty() {
        bail!("no arms: pass --arm single");
    }
    let held_out = suite.meta.split == Split::Test;
    if held_out {
        let names: Vec<String> = arm_list.iter().map(|a| a.name()).collect();
        heldout::authorize(&suite, &cfg.root, cfg.decision.as_deref(), cfg.decide_slug.as_deref(), &names)?;
        heldout::whole_suite(&suite, &cfg)?;
    }
    if let Some(id) = cfg.tasks.iter().find(|id| suite.task(id).is_none()) {
        bail!("suite {} has no task '{id}'", suite.meta.name);
    }
    let tasks: Vec<&Task> = suite.tasks.iter().filter(|t| cfg.tasks.is_empty() || cfg.tasks.contains(&t.id)).take(cfg.limit.unwrap_or(usize::MAX)).collect();
    if suite.meta.checker.is_code() && super::python::find().is_none() {
        bail!("this suite runs python, and python was not found on PATH");
    }

    let out = std::path::absolute(&cfg.out)?;
    std::fs::create_dir_all(out.join("outputs"))?;
    let mut info = RunInfo {
        run_id: format!("{}-{:06x}", now(), fastrand::u32(..0x100_0000)),
        suite: suite.meta.name.clone(),
        suite_version: suite.meta.version.clone(),
        suite_hash: suite.hash.clone(),
        arms: vec![],
        models: models.iter().map(|m| m.label.clone()).collect(),
        trials: cfg.trials.max(1),
        budget_calls: cfg.budget_calls,
        budget_tokens: cfg.budget_tokens,
        budget_usd: cfg.budget_usd,
        cluster_model: cfg.cluster_model.as_ref().map(|m| m.label.clone()),
        session_timeout_s: cfg.session_timeout_s,
        max_output_tokens: cfg.max_output_tokens,
        parallel: cfg.parallel.max(1),
        seed: cfg.seed,
        throng_version: env!("CARGO_PKG_VERSION").into(),
        commit: commit(),
        start: now(),
        end: None,
        decision: cfg.decision.clone().filter(|_| held_out),
        decide_slug: cfg.decide_slug.clone().filter(|_| held_out),
    };
    if let Ok(s) = std::fs::read_to_string(out.join("run.json")) {
        let old: RunInfo = serde_json::from_str(&s).context("existing run.json")?;
        // Rows of one output folder must have been produced under the same resources.
        let same = old.suite_hash == info.suite_hash
            && old.models == info.models
            && old.budget_calls == info.budget_calls
            && old.budget_tokens == info.budget_tokens
            && old.budget_usd == info.budget_usd
            && old.cluster_model == info.cluster_model
            && old.session_timeout_s == info.session_timeout_s
            && old.max_output_tokens == info.max_output_tokens
            && old.seed == info.seed
            && old.decision == info.decision
            && old.decide_slug == info.decide_slug;
        if !same {
            bail!("{} holds a run with a different suite, models, budgets, seed or decision; use another --out", out.display());
        }
        info.run_id = old.run_id;
        info.start = old.start;
        info.arms = old.arms;
        info.trials = info.trials.max(old.trials);
    }
    for a in &arm_list {
        if !info.arms.contains(&a.name()) {
            info.arms.push(a.name());
        }
    }
    let info_path = out.join("run.json");
    std::fs::write(&info_path, serde_json::to_string_pretty(&info)?)?;

    let done: HashSet<(String, String, u64)> = read_rows(&out)?.into_iter().map(|r| (r.arm, r.task, r.trial)).collect();
    let mut summary = RunReport::default();
    let mut jobs = Vec::new();
    // Arms take turns, so drift over the run hits them alike.
    for trial in 0..cfg.trials.max(1) {
        for task in &tasks {
            for arm in &arm_list {
                if done.contains(&(arm.name(), task.id.clone(), trial)) {
                    summary.skipped += 1;
                } else {
                    jobs.push(Job { arm: arm.clone(), task: (*task).clone(), trial });
                }
            }
        }
    }

    let results_path = out.join("results.jsonl");
    let torn = std::fs::read(&results_path).is_ok_and(|b| !b.is_empty() && !b.ends_with(b"\n"));
    let mut results = std::fs::OpenOptions::new().create(true).append(true).open(&results_path)?;
    if torn {
        results.write_all(b"\n")?;
    }
    let limits = Limits { calls: cfg.budget_calls, tokens: cfg.budget_tokens, max_output_tokens: cfg.max_output_tokens, cost_usd: cfg.budget_usd };
    let shared = Arc::new(Shared { suite: suite.clone(), sched, models, limits, cluster_model: cfg.cluster_model.clone(), info: info.clone(), out: out.clone(), results: Mutex::new(results) });
    let mut stream = futures::stream::iter(jobs.into_iter().map(|job| {
        let sh = shared.clone();
        async move { one(&sh, &job).await.map_err(|e| format!("{} {} trial {}: {e:#}", job.arm.name(), job.task.id, job.trial)) }
    }))
    .buffer_unordered(cfg.parallel.max(1));
    while let Some(r) = stream.next().await {
        match r {
            Ok(()) => summary.written += 1,
            Err(e) => {
                tracing::warn!("eval: {e}");
                summary.errors.push(e);
            }
        }
    }
    if !summary.errors.is_empty() {
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(out.join("errors.jsonl"))?;
        for e in &summary.errors {
            writeln!(f, "{}", json!({"time": now(), "error": e}))?;
        }
    }
    info.end = Some(now());
    std::fs::write(&info_path, serde_json::to_string_pretty(&info)?)?;
    report::write(&out)?;
    Ok(summary)
}
