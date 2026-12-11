//! Calibration: a small fixed suite of verified tasks (shipped in
//! `crates/harness/calib/`) run on a model through its route. Edit tasks are
//! verified by the engine (the model's file is built and tested in a scratch
//! project); code-reading tasks by an exact answer. Every result is appended
//! to `<home>/outcomes.jsonl`.

use super::router::{append_outcome, read_outcomes, Outcome};
use super::{ModelEntry, Registry, Route};
use crate::llm::{ChatRequest, Message, Provider};
use anyhow::{Context, Result};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

#[derive(Clone, Debug)]
pub struct Task {
    pub id: String,
    /// "bug", "evolve" or "read".
    pub kind: String,
    pub prompt: String,
    /// File the model must rewrite (edit tasks).
    pub target: Option<String>,
    /// Exact answer (read tasks).
    pub answer: Option<String>,
    /// Files of the scratch project, relative path -> content.
    pub files: Vec<(String, String)>,
}

#[derive(Clone, Debug)]
pub struct Suite {
    pub version: u32,
    pub tasks: Vec<Task>,
}

struct Raw {
    id: &'static str,
    task: &'static str,
    files: &'static [(&'static str, &'static str)],
}

macro_rules! raw {
    ($id:literal, [$($f:literal),*]) => {
        Raw {
            id: $id,
            task: include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/calib/", $id, "/task.json")),
            files: &[$(($f, include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/calib/", $id, "/", $f)))),*],
        }
    };
}

const SUITE_JSON: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/calib/suite.json"));

fn raw_tasks() -> Vec<Raw> {
    vec![
        raw!("bug-rs-clamp", ["src/lib.rs", "tests/t.rs"]),
        raw!("bug-rs-sum", ["src/lib.rs", "tests/t.rs"]),
        raw!("bug-rs-words", ["src/lib.rs", "tests/t.rs"]),
        raw!("bug-py-fizz", ["sol.py", "test_sol.py"]),
        raw!("bug-py-dedupe", ["sol.py", "test_sol.py"]),
        raw!("bug-py-mean", ["sol.py", "test_sol.py"]),
        raw!("evolve-py-maxsub", ["sol.py", "test_sol.py"]),
        raw!("evolve-py-primes", ["sol.py", "test_sol.py"]),
        raw!("evolve-rs-collatz", ["src/lib.rs", "tests/t.rs"]),
        raw!("read-py-squares", []),
        raw!("read-rs-split", []),
        raw!("read-py-filter", []),
    ]
}

fn task_from(id: &str, json: &str, files: Vec<(String, String)>) -> Result<Task> {
    let v: serde_json::Value = serde_json::from_str(json).with_context(|| format!("task {id}"))?;
    Ok(Task {
        id: id.to_string(),
        kind: v["kind"].as_str().context("task kind")?.to_string(),
        prompt: v["prompt"].as_str().context("task prompt")?.to_string(),
        target: v["target"].as_str().map(String::from),
        answer: v["answer"].as_str().map(String::from),
        files,
    })
}

impl Suite {
    /// The suite shipped in the repo.
    pub fn builtin() -> Suite {
        let version = serde_json::from_str::<serde_json::Value>(SUITE_JSON).ok().and_then(|v| v["version"].as_u64()).unwrap_or(1) as u32;
        let tasks = raw_tasks().into_iter().map(|r| task_from(r.id, r.task, r.files.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect()).expect("built-in calibration task")).collect();
        Suite { version, tasks }
    }

    /// A suite from a directory laid out like `calib/` (suite.json + one folder per task).
    pub fn from_dir(dir: &Path) -> Result<Suite> {
        let version = std::fs::read_to_string(dir.join("suite.json")).ok().and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok()).and_then(|v| v["version"].as_u64()).unwrap_or(1) as u32;
        let mut tasks = vec![];
        let mut dirs: Vec<_> = std::fs::read_dir(dir)?.flatten().filter(|e| e.path().join("task.json").is_file()).collect();
        dirs.sort_by_key(|e| e.file_name());
        for d in dirs {
            let mut files = vec![];
            collect(&d.path(), &d.path(), &mut files)?;
            let id = d.file_name().to_string_lossy().to_string();
            tasks.push(task_from(&id, &std::fs::read_to_string(d.path().join("task.json"))?, files)?);
        }
        Ok(Suite { version, tasks })
    }

    pub fn only(mut self, ids: &[&str]) -> Suite {
        self.tasks.retain(|t| ids.contains(&t.id.as_str()));
        self
    }
}

fn collect(root: &Path, dir: &Path, out: &mut Vec<(String, String)>) -> Result<()> {
    for e in std::fs::read_dir(dir)?.flatten() {
        let p = e.path();
        if p.is_dir() {
            collect(root, &p, out)?;
        } else if p.file_name().map(|n| n != "task.json").unwrap_or(false) {
            out.push((p.strip_prefix(root)?.to_string_lossy().replace('\\', "/"), std::fs::read_to_string(&p)?));
        }
    }
    Ok(())
}

/// The first fenced code block of a reply (or the whole reply when unfenced code is all there is).
pub fn extract_code(reply: &str) -> Option<String> {
    let start = reply.find("```")?;
    let after = &reply[start + 3..];
    let body = after.split_once('\n').map(|x| x.1).unwrap_or("");
    let end = body.find("```").unwrap_or(body.len());
    let code = &body[..end];
    (!code.trim().is_empty()).then(|| if code.ends_with('\n') { code.to_string() } else { format!("{code}\n") })
}

/// Does a reply give exactly this answer (last non-empty line, quotes and trailing dot ignored)?
pub fn answer_matches(reply: &str, answer: &str) -> bool {
    let line = reply.lines().map(|l| l.trim()).filter(|l| !l.is_empty()).last().unwrap_or("");
    let clean = line.trim_matches(|c: char| c == '`' || c == '*' || c == '"' || c == '\'').trim_end_matches('.').trim();
    clean == answer.trim()
}

fn task_prompt(t: &Task) -> String {
    let Some(target) = &t.target else { return t.prompt.clone() };
    let mut s = format!("{}\n\n", t.prompt);
    for (name, body) in &t.files {
        if name == target {
            s.push_str(&format!("`{name}` currently contains:\n```\n{body}```\n\n"));
        } else {
            s.push_str(&format!("`{name}` (read only, do not change):\n```\n{body}```\n\n"));
        }
    }
    s.push_str(&format!("Reply with the complete corrected content of `{target}` in a single fenced code block and nothing else."));
    s
}

/// Decides whether a model's rewrite of a task's target file passes.
#[async_trait::async_trait]
pub trait Verifier: Send + Sync {
    async fn verify_edit(&self, task: &Task, new_content: &str) -> Result<bool>;
}

/// Verifies through the shared engine: the files go to a scratch project that
/// is built and tested like any repo.
pub struct EngineVerifier {
    engine: Arc<throng_engine::Engine>,
    work: PathBuf,
}

impl EngineVerifier {
    pub fn new(data_dir: &Path) -> EngineVerifier {
        let engine = Arc::new(throng_engine::Engine::new(throng_engine::EngineConfig::default_in(data_dir.to_path_buf())));
        EngineVerifier { engine, work: data_dir.join("calib-work") }
    }
}

#[async_trait::async_trait]
impl Verifier for EngineVerifier {
    async fn verify_edit(&self, task: &Task, new_content: &str) -> Result<bool> {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = self.work.join(format!("{}-{}-{}", std::process::id(), N.fetch_add(1, std::sync::atomic::Ordering::Relaxed), task.id));
        let _ = std::fs::remove_dir_all(&dir);
        let r = self.run(task, new_content, &dir).await;
        let _ = std::fs::remove_dir_all(&dir);
        r
    }
}

impl EngineVerifier {
    async fn run(&self, task: &Task, content: &str, dir: &Path) -> Result<bool> {
        let target = task.target.as_deref().context("edit task without target")?;
        for (name, body) in &task.files {
            let p = dir.join(name);
            std::fs::create_dir_all(p.parent().unwrap())?;
            std::fs::write(p, if name == target { content } else { body })?;
        }
        if task.files.iter().any(|(n, _)| n.ends_with(".rs")) {
            std::fs::write(dir.join("Cargo.toml"), "[package]\nname = \"calib\"\nversion = \"0.0.0\"\nedition = \"2021\"\n\n[dependencies]\n\n[workspace]\n")?;
        } else {
            let py = if cfg!(windows) { "python" } else { "python3" };
            std::fs::write(dir.join("throng.toml"), format!("[check.test]\nrun = \"{py} test_sol.py\"\ninputs = [\"**/*.py\"]\n"))?;
        }
        let base = crate::repo::snapshot(dir, &self.engine.instance_dir())?;
        let project = self.engine.open_project(&base, &task.id)?;
        self.engine.ensure_ready(&project).await?;
        let st = throng_engine::tree::WorkspaceState::new(project.base.clone());
        let prof = project.default_profile().to_string();
        let r = self.engine.check(&project, &st, &prof, "calibrate", throng_engine::Priority::Blocking, false).await?;
        Ok(r.ok)
    }
}

#[derive(Clone, Debug, Default)]
pub struct CalibrateOptions {
    /// Registry ids (or `provider/model` labels) to calibrate.
    pub models: Vec<String>,
    /// The models the last sync found new.
    pub new_only: bool,
    pub max_usd: Option<f64>,
}

#[derive(Clone, Debug, Default)]
pub struct CalibrateReport {
    /// (model id, task id, passed) for every task run now.
    pub ran: Vec<(String, String, bool)>,
    /// Pairs skipped because this suite version already calibrated them.
    pub skipped_done: usize,
    /// Models with no usable route, or unknown ids, with why.
    pub skipped_models: Vec<(String, String)>,
    pub spent_usd: f64,
    pub stopped_by_budget: bool,
    pub errors: Vec<String>,
}

/// Is a key (or a local server) available for this route, judging by the environment?
pub fn route_usable(r: &Route) -> bool {
    if r.is_local() {
        return true;
    }
    let env = |k: &str| std::env::var(k).ok();
    crate::llm::presets::detect_with(&env).contains(&r.provider.as_str())
}

fn pick_route(e: &ModelEntry, usable: &dyn Fn(&Route) -> bool) -> Option<Route> {
    e.routes.iter().filter(|r| usable(r)).min_by_key(|r| (!r.is_direct(), r.label())).cloned()
}

/// Rough cost of one task, to stay under `--max-usd` before spending it.
fn estimate_usd(r: &Route) -> f64 {
    (1500.0 * r.price_in.unwrap_or(0.0) + 700.0 * r.price_out.unwrap_or(0.0)) / 1e6
}

/// Run the suite on the chosen models, recording outcomes. `make_provider`
/// builds the provider for a route; `usable` filters routes (keys present).
pub async fn calibrate(
    home: &Path,
    opts: &CalibrateOptions,
    suite: &Suite,
    make_provider: &dyn Fn(&Route) -> Result<Arc<dyn Provider>>,
    usable: &dyn Fn(&Route) -> bool,
    verifier: &dyn Verifier,
) -> Result<CalibrateReport> {
    let reg = Registry::load(home);
    let mut rep = CalibrateReport::default();
    let mut ids: Vec<String> = opts.models.clone();
    if opts.new_only {
        ids.extend(reg.new_ids.iter().cloned());
    }
    anyhow::ensure!(!ids.is_empty(), "nothing to calibrate: pass --models <ids> or --new (after `throng models sync`)");
    let mut seen = BTreeSet::new();
    ids.retain(|i| seen.insert(i.clone()));

    let done: BTreeSet<(String, String)> = read_outcomes(home).into_iter().filter(|o| o.source == "calibration" && o.suite == suite.version).map(|o| (o.model, o.task)).collect();

    'models: for want in ids {
        let Some(entry) = reg.get(&want).or_else(|| reg.resolve_label(&want)) else {
            rep.skipped_models.push((want, "not in the registry (run `throng models sync`)".into()));
            continue;
        };
        let Some(route) = pick_route(entry, usable) else {
            rep.skipped_models.push((entry.id.clone(), "no usable route (set the provider's API key)".into()));
            continue;
        };
        let provider = match make_provider(&route) {
            Ok(p) => p,
            Err(e) => {
                rep.skipped_models.push((entry.id.clone(), format!("{e:#}")));
                continue;
            }
        };
        for task in &suite.tasks {
            if done.contains(&(entry.id.clone(), task.id.clone())) {
                rep.skipped_done += 1;
                continue;
            }
            if let Some(max) = opts.max_usd {
                if rep.spent_usd + estimate_usd(&route) > max {
                    rep.stopped_by_budget = true;
                    break 'models;
                }
            }
            let req = ChatRequest {
                model: route.model.clone(),
                messages: vec![
                    Message::system(format!("throng calibration {}. You are a careful programmer answering a small verified task. Follow the requested reply format exactly.", task.id)),
                    Message::user(task_prompt(task)),
                ],
                tools: vec![],
                native_tools: false,
                temperature: Some(0.0),
                seed: Some(1),
                max_tokens: 4096,
                num_ctx: Some(8192),
            };
            let t0 = Instant::now();
            let resp = match provider.chat(&req, &|_| {}).await {
                Ok(r) => r,
                Err(e) => {
                    rep.errors.push(format!("{} on {}: {e}", entry.id, task.id));
                    continue 'models;
                }
            };
            let latency_ms = t0.elapsed().as_millis() as u64;
            let passed = match (&task.answer, &task.target) {
                (Some(a), _) => answer_matches(&resp.text, a),
                (None, Some(_)) => match extract_code(&resp.text) {
                    Some(code) => verifier.verify_edit(task, &code).await.unwrap_or_else(|e| {
                        rep.errors.push(format!("verify {}: {e:#}", task.id));
                        false
                    }),
                    None => false,
                },
                _ => false,
            };
            let price = route.model_price().or_else(|| provider.model_price(&route.model));
            let cost = price.map(|p| resp.usage.cost_usd(&p)).unwrap_or(0.0);
            rep.spent_usd += cost;
            let o = Outcome {
                ts_ms: std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0),
                model: entry.id.clone(),
                route: route.label(),
                kind: task.kind.clone(),
                task: task.id.clone(),
                suite: suite.version,
                passed,
                tokens: resp.usage.total_tokens(),
                cost_usd: cost,
                latency_ms,
                source: "calibration".into(),
            };
            append_outcome(home, &o).context("write outcomes.jsonl")?;
            rep.ran.push((entry.id.clone(), task.id.clone(), passed));
        }
    }
    Ok(rep)
}
