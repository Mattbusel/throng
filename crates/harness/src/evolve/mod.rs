//! `throng evolve`: verified evolutionary search for any problem with a
//! machine-checkable score (AlphaEvolve / OpenEvolve style) on throng's
//! shared engine.
//!
//! * `evaluator`  the evaluator contract, run through the engine, cached by content
//! * `archive`    islands of MAP-Elites grids, global top-K, content dedupe
//! * `select`     Thompson-sampling choice of the model for every child
//! * `ledger`     `ledger.jsonl`, run settings, the summary
//!
//! Every child is one LLM call (not an agent loop): the model replies with
//! SEARCH/REPLACE blocks (or a whole file when it is under 200 lines), the
//! edit is applied, and only well-formed, new programs reach the evaluator.

pub mod archive;
pub mod evaluator;
pub mod ledger;
pub mod select;

use crate::knowledge::Knowledge;
use crate::llm::sched::{Budget, BudgetState, LlmScheduler};
use crate::llm::{pricing, ChatRequest, Message, ProviderConfig};
use anyhow::{bail, Context, Result};
use archive::{norm_hash, Archive, Candidate, Direction, Files};
use evaluator::{EvalResult, Evaluator};
use futures::future::BoxFuture;
use futures::stream::{FuturesUnordered, StreamExt};
use ledger::{status, Line};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use throng_engine::Engine;

/// Files shorter than this many lines may be replaced whole.
pub const FULL_FILE_LINES: usize = 200;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EvolveConfig {
    pub evaluator: String,
    pub seeds: Vec<String>,
    /// Extra files the evaluator needs (files named in its command are found automatically).
    #[serde(default)]
    pub support: Vec<String>,
    #[serde(default)]
    pub direction: Direction,
    #[serde(default = "d_islands")]
    pub islands: usize,
    /// Two descriptor names: `length`, `score`, or evaluator metric names.
    #[serde(default)]
    pub features: Vec<String>,
    #[serde(default = "d_migrate")]
    pub migrate_every: u64,
    /// The problem statement text.
    #[serde(default)]
    pub problem: String,
    pub models: Vec<ProviderConfig>,
    #[serde(default = "d_parallel")]
    pub parallel: usize,
    #[serde(default = "d_timeout")]
    pub eval_timeout_secs: u64,
    #[serde(default = "d_topk")]
    pub top_k: usize,
    /// Price floor in dollars per call, so local models are not free.
    #[serde(default = "d_eps")]
    pub local_epsilon_usd: f64,
    #[serde(default)]
    pub max_samples: Option<u64>,
    #[serde(default)]
    pub max_usd: Option<f64>,
    #[serde(default)]
    pub generations: Option<u64>,
    #[serde(default)]
    pub rng_seed: Option<u64>,
    #[serde(default = "d_max_tokens")]
    pub max_tokens: u32,
}

fn d_islands() -> usize {
    3
}
fn d_migrate() -> u64 {
    5
}
fn d_parallel() -> usize {
    4
}
fn d_timeout() -> u64 {
    60
}
fn d_topk() -> usize {
    8
}
fn d_eps() -> f64 {
    select::DEFAULT_EPSILON_USD
}
fn d_max_tokens() -> u32 {
    8192
}

impl EvolveConfig {
    pub fn new(evaluator: &str, seeds: Vec<String>, models: Vec<ProviderConfig>) -> EvolveConfig {
        EvolveConfig {
            evaluator: evaluator.into(),
            seeds,
            support: vec![],
            direction: Direction::Max,
            islands: d_islands(),
            features: vec![],
            migrate_every: d_migrate(),
            problem: String::new(),
            models,
            parallel: d_parallel(),
            eval_timeout_secs: d_timeout(),
            top_k: d_topk(),
            local_epsilon_usd: d_eps(),
            max_samples: None,
            max_usd: None,
            generations: None,
            rng_seed: None,
            max_tokens: d_max_tokens(),
        }
    }

    fn feature_pair(&self) -> (String, String) {
        let f = |i: usize, d: &str| self.features.get(i).map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).unwrap_or_else(|| d.to_string());
        (f(0, "length"), f(1, "score"))
    }
}

/// The `[evolve]` table of `throng.toml`.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct TomlEvolve {
    pub evaluator: Option<String>,
    #[serde(default)]
    pub seeds: Vec<String>,
    pub direction: Option<String>,
}

pub fn read_toml(repo: &Path) -> Option<TomlEvolve> {
    #[derive(Deserialize)]
    struct Doc {
        evolve: Option<TomlEvolve>,
    }
    let txt = std::fs::read_to_string(repo.join("throng.toml")).ok()?;
    toml::from_str::<Doc>(&txt).ok()?.evolve
}

/// Limits that can be changed when a run is resumed.
#[derive(Clone, Debug, Default)]
pub struct Limits {
    pub max_samples: Option<u64>,
    pub max_usd: Option<f64>,
    pub generations: Option<u64>,
    pub parallel: Option<usize>,
}

#[derive(Serialize, Deserialize)]
struct RunFile {
    run: String,
    config: EvolveConfig,
}

// ---------------------------------------------------------------- edits

fn file_marker(t: &str) -> Option<String> {
    let t = t.trim().trim_start_matches('#').trim().trim_matches('*').trim();
    let lower = t.to_ascii_lowercase();
    let rest = lower.strip_prefix("file:").or_else(|| lower.strip_prefix("path:"))?;
    let off = t.len() - rest.len();
    let p = t[off..].trim().trim_matches(|c| c == '`' || c == '"' || c == '\'' || c == '*').trim();
    if p.is_empty() {
        None
    } else {
        Some(p.replace('\\', "/"))
    }
}

/// Apply a model reply to the parent's files. Any malformed or unmatched
/// edit rejects the whole reply (nothing is evaluated).
pub fn apply_reply(parent: &Files, reply: &str) -> std::result::Result<Files, String> {
    let mut out = parent.clone();
    let lines: Vec<&str> = reply.lines().collect();
    let mut cur: Option<String> = if parent.len() == 1 { parent.keys().next().cloned() } else { None };
    let mut blocks = 0;
    let mut i = 0;
    while i < lines.len() {
        let t = lines[i].trim();
        if t.starts_with("<<<<<<<") && t.contains("SEARCH") {
            let file = cur.clone().ok_or("SEARCH block with no `FILE: path` line before it")?;
            i += 1;
            let mut search = vec![];
            let mut closed = false;
            while i < lines.len() {
                if is_divider(lines[i]) {
                    closed = true;
                    i += 1;
                    break;
                }
                search.push(lines[i]);
                i += 1;
            }
            if !closed {
                return Err("SEARCH block has no ======= divider".into());
            }
            let mut rep = vec![];
            closed = false;
            while i < lines.len() {
                if lines[i].trim().starts_with(">>>>>>>") {
                    closed = true;
                    i += 1;
                    break;
                }
                rep.push(lines[i]);
                i += 1;
            }
            if !closed {
                return Err("REPLACE block is not closed with >>>>>>> REPLACE".into());
            }
            let search = search.join("\n");
            if search.trim().is_empty() {
                return Err("empty SEARCH block".into());
            }
            let content = out.get(&file).ok_or_else(|| format!("unknown file {file}"))?;
            let replaced = replace_unique(content, &search, &rep.join("\n")).map_err(|e| format!("{e} in {file}"))?;
            out.insert(file, replaced);
            blocks += 1;
            continue;
        }
        if let Some(p) = file_marker(t) {
            if !out.contains_key(&p) {
                return Err(format!("unknown file {p}"));
            }
            cur = Some(p.clone());
            // A fenced block right after the marker is a whole-file reply.
            let mut j = i + 1;
            while j < lines.len() && lines[j].trim().is_empty() {
                j += 1;
            }
            if j < lines.len() && lines[j].trim_start().starts_with("```") {
                let mut body = vec![];
                let mut k = j + 1;
                let mut closed = false;
                while k < lines.len() {
                    if lines[k].trim() == "```" {
                        closed = true;
                        break;
                    }
                    body.push(lines[k]);
                    k += 1;
                }
                if !closed {
                    return Err("whole-file block is not closed".into());
                }
                if parent[&p].lines().count() >= FULL_FILE_LINES {
                    return Err(format!("{p} has {FULL_FILE_LINES}+ lines: whole-file replies are only allowed for shorter files; use SEARCH/REPLACE"));
                }
                let mut text = body.join("\n");
                if parent[&p].ends_with('\n') {
                    text.push('\n');
                }
                out.insert(p, text);
                blocks += 1;
                i = k + 1;
                continue;
            }
        }
        i += 1;
    }
    if blocks == 0 {
        // A single-file candidate answered with one bare fenced program (no
        // FILE: line): take it as the whole file when it is plausibly the
        // program, not a snippet.
        if parent.len() == 1 {
            let (p, old) = parent.iter().next().unwrap();
            if let Some(body) = largest_fence(&lines) {
                let (n_old, n_new) = (old.lines().count(), body.lines().count());
                if n_old < FULL_FILE_LINES && n_new * 2 >= n_old && n_new > 0 {
                    let mut text = body;
                    if old.ends_with('\n') && !text.ends_with('\n') {
                        text.push('\n');
                    }
                    if old.contains("\r\n") {
                        text = text.replace("\r\n", "\n").replace('\n', "\r\n");
                    }
                    out.insert(p.clone(), text);
                    return Ok(out);
                }
            }
        }
        return Err("no SEARCH/REPLACE block or whole file found in the reply".into());
    }
    Ok(out)
}

/// `=======` and the usual model variants (a run of 5 or more `=`).
fn is_divider(line: &str) -> bool {
    let t = line.trim();
    t.len() >= 5 && t.chars().all(|c| c == '=')
}

/// The biggest ```-fenced block in a reply, without its fence lines.
fn largest_fence(lines: &[&str]) -> Option<String> {
    let mut best: Option<Vec<&str>> = None;
    let mut i = 0;
    while i < lines.len() {
        if lines[i].trim_start().starts_with("```") {
            let mut body = vec![];
            let mut k = i + 1;
            while k < lines.len() && lines[k].trim() != "```" {
                body.push(lines[k]);
                k += 1;
            }
            if k < lines.len() && best.as_ref().map_or(true, |b| body.len() > b.len()) {
                best = Some(body);
            }
            i = k + 1;
            continue;
        }
        i += 1;
    }
    best.map(|b| b.join("\n"))
}

fn indent_of(l: &str) -> &str {
    &l[..l.len() - l.trim_start().len()]
}

/// Replace the one place `search` occurs in `content`. Matching tries, in
/// order: exact text; the same lines ignoring line endings and trailing
/// spaces; the same lines ignoring indentation (the replacement is then
/// re-indented by the difference). A search that matches nowhere or in more
/// than one place is an error. The file keeps its line ending style.
pub fn replace_unique(content: &str, search: &str, replacement: &str) -> std::result::Result<String, String> {
    let crlf = content.contains("\r\n");
    let body = content.replace("\r\n", "\n");
    let search = search.replace("\r\n", "\n");
    let replacement = replacement.replace("\r\n", "\n");
    let restore = |s: String| if crlf { s.replace('\n', "\r\n") } else { s };
    match body.matches(search.as_str()).count() {
        1 => return Ok(restore(body.replacen(search.as_str(), &replacement, 1))),
        n if n > 1 => return Err(format!("SEARCH text matches {n} places; it must be unique")),
        _ => {}
    }
    let file: Vec<&str> = body.split('\n').collect();
    let mut want: Vec<&str> = search.split('\n').collect();
    while want.first().is_some_and(|l| l.trim().is_empty()) {
        want.remove(0);
    }
    while want.last().is_some_and(|l| l.trim().is_empty()) {
        want.pop();
    }
    if want.is_empty() || want.len() > file.len() {
        return Err("SEARCH text not found".into());
    }
    for loose in [false, true] {
        let same = |a: &str, b: &str| if loose { a.trim() == b.trim() } else { a.trim_end() == b.trim_end() };
        let hits: Vec<usize> = (0..=file.len() - want.len()).filter(|&s| want.iter().enumerate().all(|(k, w)| same(file[s + k], w))).collect();
        match hits.len() {
            0 => continue,
            1 => {}
            n => return Err(format!("SEARCH text matches {n} places; it must be unique")),
        }
        let s = hits[0];
        let mut rep: Vec<String> = replacement.split('\n').map(String::from).collect();
        if loose {
            // Shift the replacement by the indentation difference of the first non-blank line.
            if let Some(k) = want.iter().position(|l| !l.trim().is_empty()) {
                let (have, had) = (indent_of(file[s + k]), indent_of(want[k]));
                if have != had {
                    rep = rep
                        .into_iter()
                        .map(|l| {
                            if l.trim().is_empty() {
                                l
                            } else if let Some(rest) = l.strip_prefix(had) {
                                format!("{have}{rest}")
                            } else {
                                format!("{have}{}", l.trim_start())
                            }
                        })
                        .collect();
                }
            }
        }
        let mut lines: Vec<String> = file[..s].iter().map(|l| l.to_string()).collect();
        lines.extend(rep);
        lines.extend(file[s + want.len()..].iter().map(|l| l.to_string()));
        return Ok(restore(lines.join("\n")));
    }
    Err("SEARCH text not found".into())
}

// ---------------------------------------------------------------- prompts

/// The shared prefix: identical bytes in every call of every run.
pub const SYSTEM_PROMPT: &str = "You are one mutation operator in an evolutionary search. You are given a problem, a parent program (a set of files) that an automatic evaluator has scored, the evaluator's feedback on it, and two other programs for inspiration. Write an improved child of the parent.\n\nReply with edits only, no prose beyond a line or two of reasoning. Each edit is a SEARCH/REPLACE block, preceded by a line `FILE: <path>` when the program has more than one file:\n\nFILE: path/to/file\n<<<<<<< SEARCH\nexact existing text, unique in the file\n=======\nnew text\n>>>>>>> REPLACE\n\nThe SEARCH text must match the parent byte for byte and occur exactly once. For a file under 200 lines you may instead reply with `FILE: <path>` followed by the complete new file in one fenced code block. Only edit the files shown. Make a real change that you expect to raise the score; do not repeat the parent or the inspirations.";

fn problem_message(cfg: &EvolveConfig) -> String {
    let goal = if cfg.direction == Direction::Max { "higher is better" } else { "lower is better" };
    format!(
        "# Problem\n{}\n\n# Evaluator\nA program is scored by running `{}` in its workspace; the score is a number ({goal}). A program that fails, times out or prints invalid output is discarded.",
        cfg.problem.trim(),
        cfg.evaluator
    )
}

fn show_files(files: &Files, cap: usize) -> String {
    let mut o = String::new();
    for (p, t) in files {
        let body: String = if t.chars().count() > cap { format!("{}\n... (truncated)", t.chars().take(cap).collect::<String>()) } else { t.clone() };
        o.push_str(&format!("FILE: {p}\n```\n{}\n```\n", body.trim_end_matches('\n')));
    }
    o
}

fn describe(c: &Candidate) -> String {
    let m: Vec<String> = c.metrics.iter().map(|(k, v)| format!("{k}={v}")).collect();
    format!("score {}{}", c.score, if m.is_empty() { String::new() } else { format!(" ({})", m.join(", ")) })
}

fn child_prompt(parent: &Candidate, top: Option<&Candidate>, diverse: Option<&Candidate>, lessons: &str) -> String {
    let mut o = String::new();
    o.push_str(&format!("# Parent: {}\n{}\n", describe(parent), show_files(&parent.files, 20_000)));
    if parent.feedback.trim().is_empty() {
        o.push_str("Evaluator feedback on the parent: none.\n\n");
    } else {
        o.push_str(&format!("Evaluator feedback on the parent: {}\n\n", parent.feedback.trim()));
    }
    if let Some(t) = top {
        o.push_str(&format!("# Inspiration 1 (a top program): {}\n{}\n", describe(t), show_files(&t.files, 6_000)));
    }
    if let Some(d) = diverse {
        o.push_str(&format!("# Inspiration 2 (a different kind of program): {}\n{}\n", describe(d), show_files(&d.files, 6_000)));
    }
    if !lessons.trim().is_empty() {
        o.push_str(&format!("# Lessons from earlier work\n{}\n\n", lessons.trim()));
    }
    o.push_str("Write the improved child now, as SEARCH/REPLACE blocks against the parent.");
    o
}

// ---------------------------------------------------------------- the run

struct ModelLane {
    label: String,
    lane: String,
    cfg: ProviderConfig,
    price: Option<pricing::ModelPrice>,
}

struct State {
    archive: Archive,
    bandit: select::Bandit,
    rng: fastrand::Rng,
    seen: HashSet<String>,
    next_id: u64,
    launched: u64,
    last_gen: u64,
    cost: f64,
    best_util: f64,
}

struct Ctx {
    cfg: EvolveConfig,
    run_dir: PathBuf,
    evaluator: Evaluator,
    sched: Arc<LlmScheduler>,
    budget: BudgetState,
    lanes: Vec<ModelLane>,
    problem_msg: String,
    knowledge: Option<Arc<Knowledge>>,
    st: Mutex<State>,
}

struct Plan {
    id: u64,
    island: usize,
    gen: u64,
    model: usize,
    parent: Arc<Candidate>,
    top: Option<Arc<Candidate>>,
    diverse: Option<Arc<Candidate>>,
}

struct Done {
    id: u64,
    parent: u64,
    parent_util: f64,
    island: usize,
    gen: u64,
    model: String,
    tokens: u64,
    cost: f64,
    status: &'static str,
    files: Option<Files>,
    norm: Option<String>,
    eval: Option<EvalResult>,
    cached: bool,
    note: String,
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn is_local_kind(k: &str) -> bool {
    matches!(k, "ollama" | "lmstudio" | "vllm") || k.starts_with("mock")
}

pub fn model_label(p: &ProviderConfig) -> String {
    format!("{}/{}", p.kind, p.model)
}

impl Ctx {
    fn plan(&self) -> Option<Plan> {
        let mut guard = self.st.lock();
        let st = &mut *guard;
        let par = self.cfg.parallel.max(1) as u64;
        let gen = st.launched / par;
        while st.last_gen < gen {
            st.last_gen += 1;
            if self.cfg.migrate_every > 0 && st.last_gen % self.cfg.migrate_every == 0 {
                st.archive.migrate();
            }
        }
        let island = (st.launched as usize) % st.archive.islands.len();
        let model = st.bandit.pick(&mut st.rng);
        let parent = st.archive.pick_parent(island, &mut st.rng)?;
        let (top, diverse) = st.archive.inspirations(island, parent.id, &mut st.rng);
        let id = st.next_id;
        st.next_id += 1;
        st.launched += 1;
        Some(Plan { id, island, gen, model, parent, top, diverse })
    }

    async fn child(self: Arc<Self>, p: Plan) -> Done {
        let lane = &self.lanes[p.model];
        let mut d = Done {
            id: p.id,
            parent: p.parent.id,
            parent_util: self.cfg.direction.util(p.parent.score),
            island: p.island,
            gen: p.gen,
            model: lane.label.clone(),
            tokens: 0,
            cost: 0.0,
            status: status::LLM_ERROR,
            files: None,
            norm: None,
            eval: None,
            cached: false,
            note: String::new(),
        };
        let lessons = match &self.knowledge {
            Some(k) => k.brief(&self.cfg.problem, &self.cfg.seeds).text,
            None => String::new(),
        };
        // Shared prefix first (system + problem), per-child text last.
        let messages = vec![Message::system(SYSTEM_PROMPT), Message::user(self.problem_msg.clone()).cached(), Message::user(child_prompt(&p.parent, p.top.as_deref(), p.diverse.as_deref(), &lessons))];
        let num_ctx = Some(context_for(&messages, self.cfg.max_tokens));
        let req = ChatRequest { model: lane.cfg.model.clone(), messages, tools: vec![], native_tools: false, temperature: Some(0.8), seed: None, max_tokens: self.cfg.max_tokens, num_ctx };
        let agent = format!("evolve-{}", p.id);
        let resp = match self.sched.chat(&lane.lane, &req, &agent, &self.budget, &|_s: &str| {}).await {
            Ok(r) => r,
            Err(e) => {
                d.note = format!("model call failed: {e}");
                return d;
            }
        };
        d.tokens = resp.usage.total_tokens();
        d.cost = lane.price.as_ref().map(|pr| resp.usage.cost_usd(pr)).unwrap_or(0.0);
        let files = match apply_reply(&p.parent.files, &resp.text) {
            Ok(f) => f,
            Err(e) => {
                // Keep the reply so format failures can be studied and fixed.
                let dir = self.run_dir.join("rejects");
                let _ = std::fs::create_dir_all(&dir);
                let text: String = resp.text.chars().take(200_000).collect();
                let _ = std::fs::write(dir.join(format!("{}.txt", p.id)), format!("model: {}\nerror: {e}\n\n{text}", lane.label));
                d.status = status::MALFORMED;
                d.note = e;
                return d;
            }
        };
        let norm = norm_hash(&files);
        d.norm = Some(norm.clone());
        let fresh = self.st.lock().seen.insert(norm);
        if !fresh {
            d.status = status::DUPLICATE;
            d.note = "identical to a program already seen (after stripping whitespace and comments)".into();
            return d;
        }
        let (eval, cached) = match self.evaluator.evaluate(&files, &agent).await {
            Ok(x) => x,
            Err(e) => (EvalResult::invalid(format!("{e:#}")), false),
        };
        d.status = if eval.valid { status::OK } else { status::INVALID };
        d.cached = cached;
        d.files = Some(files);
        d.eval = Some(eval);
        d
    }

    /// Fold a finished child into the archive, bandit, best/ and ledger.
    fn finish(&self, d: Done) {
        let util_of = |s: f64| self.cfg.direction.util(s);
        let valid = d.eval.as_ref().map(|e| e.valid).unwrap_or(false);
        let gain = match (&d.eval, valid) {
            (Some(e), true) => util_of(e.score) - d.parent_util,
            _ => 0.0,
        };
        let mut cell = None;
        let mut kept = false;
        {
            let mut st = self.st.lock();
            st.cost += d.cost;
            st.bandit.record(&d.model, valid, gain, d.cost, d.tokens);
            if let (true, Some(e), Some(files), Some(norm)) = (valid, &d.eval, &d.files, &d.norm) {
                let c = Arc::new(Candidate {
                    id: d.id,
                    parent: Some(d.parent),
                    island: d.island,
                    model: d.model.clone(),
                    files: files.clone(),
                    score: e.score,
                    metrics: e.metrics.clone(),
                    feedback: e.feedback.clone(),
                    norm: norm.clone(),
                    gen: d.gen,
                });
                cell = Some(st.archive.cell_of(&c));
                kept = st.archive.insert(d.island, c.clone()).kept;
                let _ = std::fs::write(self.run_dir.join("cands").join(format!("{}.json", d.id)), serde_json::to_string(&*c).unwrap_or_default());
                if util_of(c.score) > st.best_util {
                    st.best_util = util_of(c.score);
                    write_best(&self.run_dir, &c);
                }
            }
        }
        if let Some(k) = &self.knowledge {
            k.note_model("evolve", &d.model, gain > 0.0, d.tokens, d.cost);
        }
        let e = d.eval.as_ref();
        let line = Line {
            id: d.id,
            parent: Some(d.parent),
            island: d.island,
            model: d.model.clone(),
            tokens: d.tokens,
            cost: d.cost,
            score: e.filter(|e| e.valid).map(|e| e.score),
            valid,
            cell,
            status: d.status.to_string(),
            gen: d.gen,
            gain,
            cached: d.cached,
            kept,
            norm: d.norm.clone(),
            metrics: e.map(|e| e.metrics.clone()).unwrap_or_default(),
            feedback: e.map(|e| e.feedback.clone()).filter(|f| !f.is_empty()).unwrap_or(d.note),
            ts_ms: now_ms(),
        };
        let _ = ledger::append(&self.run_dir, &line);
    }
}

/// Context window to ask local models for: the prompt (about 3 characters a
/// token) plus the reply budget and headroom, in 2k steps, between 8k and 64k.
/// Ollama's default window is far smaller than evolve's prompts, and a prompt
/// that does not fit is rejected outright. Hosted providers ignore it.
pub fn context_for(messages: &[Message], max_tokens: u32) -> u32 {
    let chars: usize = messages.iter().map(|m| m.content.len()).sum();
    let want = (chars / 3) as u32 + max_tokens + 1024;
    want.div_ceil(2048).saturating_mul(2048).clamp(8192, 65536)
}

fn write_best(run_dir: &Path, c: &Candidate) {
    let dir = run_dir.join("best");
    let _ = std::fs::remove_dir_all(&dir);
    for (p, t) in &c.files {
        let dest = dir.join(p);
        if let Some(parent) = dest.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(dest, t);
    }
    let _ = std::fs::write(run_dir.join("best.json"), serde_json::to_string_pretty(&serde_json::json!({"id": c.id, "score": c.score, "metrics": c.metrics, "model": c.model})).unwrap_or_default());
}

/// Start a new run in `<repo>/.throng/evolve/<name or generated id>`.
pub async fn run_new(repo: &Path, mut cfg: EvolveConfig, name: Option<&str>, engine: Engine, sched: Arc<LlmScheduler>, knowledge: Option<Arc<Knowledge>>) -> Result<ledger::Summary> {
    if cfg.evaluator.trim().is_empty() {
        bail!("no evaluator command (--evaluator or [evolve] evaluator in throng.toml)");
    }
    if cfg.seeds.is_empty() {
        bail!("no seed files (--seed or [evolve] seeds in throng.toml)");
    }
    if cfg.models.is_empty() {
        bail!("no models (--models a,b,c)");
    }
    cfg.islands = cfg.islands.max(1);
    cfg.parallel = cfg.parallel.max(1);
    let root = ledger::evolve_root(repo);
    let run = match name {
        Some(n) => n.to_string(),
        None => format!("r{}", now_ms()),
    };
    let dir = root.join(&run);
    if dir.join("run.json").exists() {
        bail!("run {run} already exists; use --resume {run}");
    }
    std::fs::create_dir_all(&dir)?;
    std::fs::write(dir.join("run.json"), serde_json::to_string_pretty(&RunFile { run: run.clone(), config: cfg.clone() })?)?;
    drive(repo, run, cfg, engine, sched, knowledge).await
}

/// Continue a run from its ledger; `limits` replace the saved ones.
pub async fn run_resume(repo: &Path, run: &str, limits: Limits, engine: Engine, sched: Arc<LlmScheduler>, knowledge: Option<Arc<Knowledge>>) -> Result<ledger::Summary> {
    let dir = ledger::run_dir(repo, run);
    let txt = std::fs::read_to_string(dir.join("run.json")).with_context(|| format!("no run {run} under {}", ledger::evolve_root(repo).display()))?;
    let mut rf: RunFile = serde_json::from_str(&txt)?;
    if limits.max_samples.is_some() {
        rf.config.max_samples = limits.max_samples;
    }
    if limits.max_usd.is_some() {
        rf.config.max_usd = limits.max_usd;
    }
    if limits.generations.is_some() {
        rf.config.generations = limits.generations;
    }
    if let Some(p) = limits.parallel {
        rf.config.parallel = p.max(1);
    }
    std::fs::write(dir.join("run.json"), serde_json::to_string_pretty(&rf)?)?;
    drive(repo, run.to_string(), rf.config, engine, sched, knowledge).await
}

/// `throng evolve status`: summary of a run from its ledger.
pub fn status_of(repo: &Path, run: &str) -> Result<ledger::Summary> {
    let dir = ledger::run_dir(repo, run);
    let txt = std::fs::read_to_string(dir.join("run.json")).with_context(|| format!("no run {run} under {}", ledger::evolve_root(repo).display()))?;
    let rf: RunFile = serde_json::from_str(&txt)?;
    let direction = if rf.config.direction == Direction::Min { "min" } else { "max" };
    Ok(ledger::summarize(run, direction, &ledger::read(&dir), "status"))
}

fn load_cand(run_dir: &Path, id: u64) -> Option<Arc<Candidate>> {
    let t = std::fs::read_to_string(run_dir.join("cands").join(format!("{id}.json"))).ok()?;
    serde_json::from_str::<Candidate>(&t).ok().map(Arc::new)
}

async fn drive(repo: &Path, run: String, cfg: EvolveConfig, engine: Engine, sched: Arc<LlmScheduler>, knowledge: Option<Arc<Knowledge>>) -> Result<ledger::Summary> {
    let run_dir = ledger::run_dir(repo, &run);
    std::fs::create_dir_all(run_dir.join("cands"))?;
    let cache_dir = ledger::evolve_root(repo).join("cache");
    let (evaluator, seed_files) = Evaluator::open(&engine, repo, &run_dir, &cache_dir, &cfg.evaluator, &cfg.seeds, &cfg.support, Duration::from_secs(cfg.eval_timeout_secs.max(1)))?;

    let mut lanes = Vec::new();
    for p in &cfg.models {
        let lane = crate::swarm::ensure_lane(&sched, p, false)?;
        let price = sched.lane(&lane).and_then(|l| l.provider.model_price(&p.model)).or_else(|| if is_local_kind(&p.kind) { None } else { pricing::price_for(&p.kind, &p.model) });
        lanes.push(ModelLane { label: model_label(p), lane, cfg: p.clone(), price });
    }
    let labels: Vec<String> = lanes.iter().map(|l| l.label.clone()).collect();
    let mut archive = Archive::new(cfg.direction, cfg.feature_pair(), cfg.islands, cfg.top_k);
    let mut bandit = select::Bandit::new(labels, cfg.local_epsilon_usd);
    let mut seen = HashSet::new();
    let mut next_id = 1;
    let mut launched = 0;
    let mut cost = 0.0;
    let mut best_util = f64::NEG_INFINITY;

    let old = ledger::read(&run_dir);
    if old.is_empty() {
        // Generation 0: the seeds, scored by the evaluator.
        let norm = norm_hash(&seed_files);
        let (r, cached) = evaluator.evaluate(&seed_files, "evolve-seed").await?;
        if !r.valid {
            bail!("the seed program is invalid: {}", r.feedback);
        }
        let c = Arc::new(Candidate {
            id: 0,
            parent: None,
            island: 0,
            model: "seed".into(),
            files: seed_files.clone(),
            score: r.score,
            metrics: r.metrics.clone(),
            feedback: r.feedback.clone(),
            norm: norm.clone(),
            gen: 0,
        });
        for i in 0..archive.islands.len() {
            archive.insert(i, c.clone());
        }
        let cell = Some(archive.cell_of(&c));
        seen.insert(norm.clone());
        best_util = cfg.direction.util(r.score);
        std::fs::write(run_dir.join("cands").join("0.json"), serde_json::to_string(&*c)?)?;
        write_best(&run_dir, &c);
        ledger::append(
            &run_dir,
            &Line {
                id: 0,
                parent: None,
                island: 0,
                model: "seed".into(),
                tokens: 0,
                cost: 0.0,
                score: Some(r.score),
                valid: true,
                cell,
                status: status::SEED.into(),
                gen: 0,
                gain: 0.0,
                cached,
                kept: true,
                norm: Some(norm),
                metrics: r.metrics,
                feedback: r.feedback,
                ts_ms: now_ms(),
            },
        )?;
    } else {
        // Resume: rebuild the archive, bandit and dedupe set from the ledger.
        for l in &old {
            next_id = next_id.max(l.id + 1);
            cost += l.cost;
            if let Some(n) = &l.norm {
                seen.insert(n.clone());
            }
            if l.status == status::SEED {
                if let Some(c) = load_cand(&run_dir, l.id) {
                    best_util = best_util.max(cfg.direction.util(c.score));
                    for i in 0..archive.islands.len() {
                        archive.insert(i, c.clone());
                    }
                }
                continue;
            }
            launched += 1;
            bandit.record(&l.model, l.valid, l.gain, l.cost, l.tokens);
            if l.valid {
                if let Some(c) = load_cand(&run_dir, l.id) {
                    best_util = best_util.max(cfg.direction.util(c.score));
                    archive.insert(l.island, c);
                }
            }
        }
        if archive.best().is_none() {
            bail!("run {run} has no valid candidate to continue from");
        }
    }

    let rng = match cfg.rng_seed {
        Some(s) => fastrand::Rng::with_seed(s.wrapping_add(launched)),
        None => fastrand::Rng::new(),
    };
    let par = cfg.parallel.max(1) as u64;
    let direction = if cfg.direction == Direction::Min { "min" } else { "max" };
    let ctx = Arc::new(Ctx {
        problem_msg: problem_message(&cfg),
        cfg,
        run_dir: run_dir.clone(),
        evaluator,
        sched,
        budget: BudgetState::new(Budget::default()),
        lanes,
        knowledge,
        st: Mutex::new(State { archive, bandit, rng, seen, next_id, launched, last_gen: launched / par, cost, best_util }),
    });

    let mut inflight: FuturesUnordered<BoxFuture<'static, Done>> = FuturesUnordered::new();
    let mut stopped = "done";
    loop {
        // Keep `parallel` children in flight until a limit is reached.
        while inflight.len() < ctx.cfg.parallel.max(1) {
            let reason = {
                let st = ctx.st.lock();
                if ctx.cfg.max_samples.map(|m| st.launched >= m).unwrap_or(false) {
                    Some("max-samples")
                } else if ctx.cfg.max_usd.map(|m| st.cost >= m).unwrap_or(false) {
                    Some("max-usd")
                } else if ctx.cfg.generations.map(|g| st.launched >= g.saturating_mul(par)).unwrap_or(false) {
                    Some("generations")
                } else {
                    None
                }
            };
            if let Some(r) = reason {
                stopped = r;
                break;
            }
            let Some(plan) = ctx.plan() else {
                stopped = "no parent";
                break;
            };
            inflight.push(Box::pin(ctx.clone().child(plan)));
        }
        match inflight.next().await {
            Some(d) => ctx.finish(d),
            None => break,
        }
    }
    let lines = ledger::read(&ctx.run_dir);
    Ok(ledger::summarize(&run, direction, &lines, stopped))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(t: &str) -> Files {
        [("a.py".to_string(), t.to_string())].into()
    }

    #[test]
    fn applies_search_replace() {
        let r = apply_reply(&one("x = 1\ny = 2\n"), "ok\n<<<<<<< SEARCH\nx = 1\n=======\nx = 5\n>>>>>>> REPLACE\n").unwrap();
        assert_eq!(r["a.py"], "x = 5\ny = 2\n");
    }

    #[test]
    fn rejects_bad_edits() {
        let p = one("x = 1\nx = 1\n");
        assert!(apply_reply(&p, "nothing here").is_err());
        assert!(apply_reply(&p, "<<<<<<< SEARCH\nzzz\n=======\nq\n>>>>>>> REPLACE").unwrap_err().contains("not found"));
        assert!(apply_reply(&p, "<<<<<<< SEARCH\nx = 1\n=======\nq\n>>>>>>> REPLACE").unwrap_err().contains("unique"));
        assert!(apply_reply(&p, "<<<<<<< SEARCH\nx = 1\n=======\nq").is_err());
        let two: Files = [("a".to_string(), "1".to_string()), ("b".to_string(), "2".to_string())].into();
        assert!(apply_reply(&two, "<<<<<<< SEARCH\n1\n=======\n3\n>>>>>>> REPLACE").is_err());
        assert_eq!(apply_reply(&two, "FILE: b\n<<<<<<< SEARCH\n2\n=======\n3\n>>>>>>> REPLACE").unwrap()["b"], "3");
    }

    #[test]
    fn whole_file_only_when_short() {
        let r = apply_reply(&one("x = 1\n"), "FILE: a.py\n```python\nx = 9\n```\n").unwrap();
        assert_eq!(r["a.py"], "x = 9\n");
        let long = "l\n".repeat(250);
        assert!(apply_reply(&one(&long), "FILE: a.py\n```\nx\n```").is_err());
    }
}
