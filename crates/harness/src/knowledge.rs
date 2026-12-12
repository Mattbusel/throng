//! Project knowledge: what swarms learn while working on a repository, fed
//! back into the next agents that work on it.
//!
//! Three kinds of memory, all per project, all outside the user's repo:
//! * lessons: short facts agents write when they finish ("the parser lives in
//!   src/parse.rs", "never change the public API of X, 14 tests use it");
//! * attempts: every task any agent tried, the outcome, and why it failed,
//!   taken from the engine's real test results rather than the agent's word;
//! * breakage: which tests failed when which files were edited, and which
//!   tests were flaky. Collected from the engine, no model involved.
//!
//! The mirror: a lesson is not trusted because an agent wrote it. When a
//! lesson is relevant to a task it is shown to the agent most of the time and
//! deliberately withheld at random otherwise. Its score is the difference in
//! success rate between agents that saw it and agents that did not. Lessons
//! that help rise, lessons that hurt are retired.

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Probability a relevant lesson is withheld, so its effect can be measured.
const HOLDOUT: f64 = 0.25;
/// Lessons shown per task.
const PER_TASK: usize = 8;

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct Lesson {
    pub id: String,
    pub text: String,
    #[serde(default)]
    pub files: Vec<String>,
    pub source: String,
    pub created_ms: u64,
    /// Agents that were shown this lesson / of those, how many verified.
    #[serde(default)]
    pub shown: u32,
    #[serde(default)]
    pub shown_ok: u32,
    /// Agents for whom it was relevant but withheld / of those, verified.
    #[serde(default)]
    pub held: u32,
    #[serde(default)]
    pub held_ok: u32,
    #[serde(default)]
    pub retired: bool,
    /// Times another agent independently wrote the same lesson.
    #[serde(default)]
    pub echoes: u32,
}

impl Lesson {
    /// Estimated change in success rate when this lesson is shown
    /// (Laplace-smoothed difference, so small samples stay near zero).
    pub fn effect(&self) -> f64 {
        let with = (self.shown_ok as f64 + 1.0) / (self.shown as f64 + 2.0);
        let without = (self.held_ok as f64 + 1.0) / (self.held as f64 + 2.0);
        with - without
    }

    /// Ranking score: measured effect, plus a little credit for independent
    /// agreement, plus an exploration bonus while it is still unmeasured.
    fn score(&self) -> f64 {
        let n = (self.shown + self.held) as f64;
        self.effect() + 0.03 * (self.echoes.min(5) as f64) + 0.15 / (1.0 + n / 3.0)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Attempt {
    pub ts_ms: u64,
    pub swarm: String,
    pub cycle: usize,
    pub agent: String,
    pub task: String,
    pub outcome: String,
    pub files: Vec<String>,
    pub failing: Vec<String>,
    pub reason: String,
    pub steps: usize,
    pub tokens: u64,
}

#[derive(Default, Serialize, Deserialize)]
struct Stats {
    /// file -> test -> times it failed right after that file was edited
    breaks: BTreeMap<String, BTreeMap<String, u32>>,
    /// test -> times it failed then passed on an isolated re-run
    flaky: BTreeMap<String, u32>,
    agents: u64,
    verified: u64,
    cycles: u64,
    /// task kind -> model label -> counters, for cost ladder routing.
    #[serde(default)]
    ladder: BTreeMap<String, BTreeMap<String, ModelKindStats>>,
    /// strategy name -> counters on this repo.
    #[serde(default)]
    strategies: BTreeMap<String, StrategyStats>,
}

/// What one worker strategy achieved on this repo.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct StrategyStats {
    pub attempts: u64,
    pub verified: u64,
}

/// What one model achieved on one kind of task in this repo.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct ModelKindStats {
    pub attempts: u64,
    pub verified: u64,
    pub tokens: u64,
    pub cost_usd: f64,
}

/// One verified change in cost_curve.jsonl.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct CostPoint {
    pub ts_ms: u64,
    pub model: String,
    pub kind: String,
    pub tokens: u64,
    pub cost_usd: f64,
}

/// Trend of the cost of verified changes: first 10 against last 10.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct CostCurve {
    pub verified: usize,
    pub first_median_usd: f64,
    pub last_median_usd: f64,
    /// last / first; below 1.0 means changes are getting cheaper.
    pub ratio: Option<f64>,
    pub total_usd: f64,
    pub total_tokens: u64,
}

pub fn median(v: &mut [f64]) -> f64 {
    if v.is_empty() {
        return 0.0;
    }
    v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let n = v.len();
    if n % 2 == 1 {
        v[n / 2]
    } else {
        (v[n / 2 - 1] + v[n / 2]) / 2.0
    }
}

pub fn summarize_curve(points: &[CostPoint]) -> CostCurve {
    let n = points.len();
    let k = n.min(10);
    let mut first: Vec<f64> = points.iter().take(k).map(|p| p.cost_usd).collect();
    let mut last: Vec<f64> = points.iter().skip(n - k).map(|p| p.cost_usd).collect();
    let (f, l) = (median(&mut first), median(&mut last));
    CostCurve {
        verified: n,
        first_median_usd: f,
        last_median_usd: l,
        ratio: if f > 0.0 { Some(l / f) } else { None },
        total_usd: points.iter().map(|p| p.cost_usd).sum(),
        total_tokens: points.iter().map(|p| p.tokens).sum(),
    }
}

/// Coarse label for a goal, from keywords only (no model call).
pub fn task_kind(goal: &str) -> &'static str {
    let g = goal.to_lowercase();
    let has = |ws: &[&str]| ws.iter().any(|w| g.contains(w));
    if has(&["failing test", "fix test", "fix the test", "test fail", "tests fail", "test-fix", "make the tests pass", "broken test", "flaky test"]) {
        "test-fix"
    } else if has(&["lint", "clippy", "warning", "rustfmt", "formatting", "eslint", "format the"]) {
        "lint"
    } else if has(&["readme", "docs", "documentation", "docstring", "comment", "changelog"]) {
        "docs"
    } else if has(&["refactor", "rename", "extract", "cleanup", "clean up", "simplify", "restructure", "deduplicate"]) {
        "refactor"
    } else if has(&["bug", "fix", "crash", "panic", "error", "regression", "wrong", "incorrect", "broken"]) {
        "bug"
    } else {
        "feature"
    }
}

#[derive(Default)]
struct State {
    lessons: Vec<Lesson>,
    /// Vault notes the mirror measures like lessons, keyed `vault:<path>`.
    vault_notes: BTreeMap<String, Lesson>,
    attempts: Vec<Attempt>,
    stats: Stats,
}

pub struct Knowledge {
    pub dir: PathBuf,
    pub repo: PathBuf,
    st: Mutex<State>,
    rng: Mutex<u64>,
    /// Probability a relevant note or lesson is withheld (default HOLDOUT).
    holdout: std::sync::atomic::AtomicU64,
}

/// What an agent was given, so its outcome can be credited to the lessons.
#[derive(Clone, Debug, Default)]
pub struct Briefing {
    pub text: String,
    pub shown: Vec<String>,
    pub held: Vec<String>,
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn words(s: &str) -> BTreeSet<String> {
    const STOP: &[&str] = &[
        "the", "and", "for", "that", "this", "with", "from", "are", "was", "not", "but", "you", "all", "any", "can", "has", "have", "into", "its", "use", "when", "then", "than", "them", "they",
        "will", "should", "must", "make", "sure", "file", "files", "code",
    ];
    s.to_lowercase().split(|c: char| !c.is_alphanumeric() && c != '_').filter(|w| w.len() > 2 && !STOP.contains(w)).map(String::from).collect()
}

fn similarity(a: &BTreeSet<String>, b: &BTreeSet<String>) -> f64 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let i = a.intersection(b).count() as f64;
    i / (a.len().min(b.len()) as f64)
}

/// Project key: the canonical repo path, like the snapshot and engine ids.
pub fn project_key(repo: &Path) -> String {
    let p = repo.canonicalize().map(|p| throng_engine::tree::strip_verbatim(&p)).unwrap_or_else(|_| repo.to_path_buf());
    throng_engine::tree::hex(&throng_engine::tree::hash_bytes(p.to_string_lossy().to_lowercase().as_bytes()))[..16].to_string()
}

/// A key that follows the project rather than its folder: for a git repo,
/// the hash of its first commit (the same in every clone and after a move).
/// Falls back to the folder path for non-git projects.
pub fn identity_key(repo: &Path) -> String {
    let root = std::process::Command::new("git")
        .args(["rev-list", "--max-parents=0", "HEAD"])
        .current_dir(repo)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .and_then(|s| s.lines().map(|l| l.trim().to_string()).filter(|l| l.len() >= 40).min());
    match root {
        Some(commit) => format!("git-{}", &commit[..16]),
        None => project_key(repo),
    }
}

impl Knowledge {
    pub fn open(data_dir: &Path, repo: &Path) -> Arc<Knowledge> {
        let base = data_dir.join("knowledge");
        let dir = base.join(identity_key(repo));
        // Knowledge saved before identity keys lived under the folder-path key:
        // carry it over the first time the project is opened.
        let legacy = base.join(project_key(repo));
        if !dir.exists() && legacy.is_dir() && legacy != dir {
            let _ = std::fs::rename(&legacy, &dir);
        }
        let _ = std::fs::create_dir_all(&dir);
        let mut st = State::default();
        if let Ok(t) = std::fs::read_to_string(dir.join("lessons.json")) {
            st.lessons = serde_json::from_str(&t).unwrap_or_default();
        }
        if let Ok(t) = std::fs::read_to_string(dir.join("vault_notes.json")) {
            st.vault_notes = serde_json::from_str(&t).unwrap_or_default();
        }
        if let Ok(t) = std::fs::read_to_string(dir.join("attempts.jsonl")) {
            st.attempts = t.lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
        }
        if let Ok(t) = std::fs::read_to_string(dir.join("stats.json")) {
            st.stats = serde_json::from_str(&t).unwrap_or_default();
        }
        // THRONG_KNOWLEDGE_SEED makes the lesson/note holdout reproducible (tests,
        // benchmarks); unset, it is random per process.
        let seed =
            std::env::var("THRONG_KNOWLEDGE_SEED").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or_else(|| now_ms() ^ (std::process::id() as u64).rotate_left(32) ^ 0x9E37_79B9_7F4A_7C15);
        Arc::new(Knowledge { dir, repo: repo.to_path_buf(), st: Mutex::new(st), rng: Mutex::new(seed | 1), holdout: std::sync::atomic::AtomicU64::new(HOLDOUT.to_bits()) })
    }

    /// Change the holdout probability (0 = always show, 1 = always withhold).
    pub fn set_holdout(&self, p: f64) {
        self.holdout.store(p.clamp(0.0, 1.0).to_bits(), std::sync::atomic::Ordering::Relaxed);
    }

    fn holdout(&self) -> f64 {
        f64::from_bits(self.holdout.load(std::sync::atomic::Ordering::Relaxed))
    }

    fn coin(&self) -> f64 {
        let mut x = self.rng.lock();
        *x ^= *x << 13;
        *x ^= *x >> 7;
        *x ^= *x << 17;
        (*x >> 11) as f64 / (1u64 << 53) as f64
    }

    fn save(&self, st: &State) {
        let _ = std::fs::write(self.dir.join("lessons.json"), serde_json::to_string_pretty(&st.lessons).unwrap_or_default());
        if !st.vault_notes.is_empty() || self.dir.join("vault_notes.json").exists() {
            let _ = std::fs::write(self.dir.join("vault_notes.json"), serde_json::to_string_pretty(&st.vault_notes).unwrap_or_default());
        }
        let _ = std::fs::write(self.dir.join("stats.json"), serde_json::to_string_pretty(&st.stats).unwrap_or_default());
        let _ = std::fs::write(self.dir.join("KNOWLEDGE.md"), render_markdown(&self.repo, st));
    }

    /// Store lessons an agent wrote. Near-duplicates of an existing lesson
    /// count as independent agreement instead of a new entry.
    pub fn add_lessons(&self, texts: &[String], files: &[String], source: &str) -> usize {
        let mut st = self.st.lock();
        let mut added = 0;
        for raw in texts {
            let text: String = raw.trim().trim_start_matches(['-', '*', ' ']).chars().take(400).collect();
            let w = words(&text);
            if text.len() < 24 || w.len() < 4 {
                continue;
            }
            let generic = ["tests pass", "all tests", "run check", "use check", "make small edits", "read the file"];
            if generic.iter().any(|g| text.to_lowercase().starts_with(g)) || !is_specific(&text) {
                continue;
            }
            if let Some(l) = st.lessons.iter_mut().find(|l| !l.retired && similarity(&words(&l.text), &w) > 0.75) {
                l.echoes += 1;
                continue;
            }
            let mentioned: Vec<String> =
                files.iter().filter(|f| text.contains(f.as_str()) || text.contains(Path::new(f.as_str()).file_name().and_then(|n| n.to_str()).unwrap_or("\u{0}"))).cloned().collect();
            let id = format!("L{}", st.lessons.len() + 1);
            st.lessons.push(Lesson { id, text, files: mentioned, source: source.to_string(), created_ms: now_ms(), ..Default::default() });
            added += 1;
        }
        if added > 0 {
            self.save(&st);
        }
        added
    }

    /// Build what an agent working on `task` should know, choosing lessons by
    /// relevance and measured effect, and holding some back at random.
    pub fn brief(&self, task: &str, scope: &[String]) -> Briefing {
        let st = self.st.lock();
        let mut tw = words(task);
        for f in scope {
            tw.extend(words(f));
        }
        let mut ranked: Vec<(f64, &Lesson)> = st
            .lessons
            .iter()
            .filter(|l| !l.retired && is_specific(&l.text))
            .map(|l| {
                let mut lw = words(&l.text);
                for f in &l.files {
                    lw.extend(words(f));
                }
                let rel = similarity(&tw, &lw);
                let file_hit = l.files.iter().any(|f| scope.contains(f) || task.contains(f.as_str()));
                (l.score() + rel + if file_hit { 0.5 } else { 0.0 }, l)
            })
            .collect();
        ranked.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
        let mut shown = Vec::new();
        let mut held = Vec::new();
        let mut lines = Vec::new();
        for (_, l) in ranked.into_iter().take(PER_TASK) {
            if self.coin() < self.holdout() {
                held.push(l.id.clone());
                continue;
            }
            let n = l.shown + l.held;
            let evidence = if n >= 4 { format!(" (measured: {:+.0}% success when shown, n={n})", l.effect() * 100.0) } else { String::new() };
            lines.push(format!("- {}{}", l.text, evidence));
            shown.push(l.id.clone());
        }
        let mut text = String::new();
        if !lines.is_empty() {
            text.push_str("What earlier agents learned about this project (use it, but trust the code over a lesson if they disagree):\n");
            text.push_str(&lines.join("\n"));
            text.push('\n');
        }
        // Engine facts about the files this task touches.
        let mut facts = Vec::new();
        for f in scope.iter().chain(st.stats.breaks.keys().filter(|k| task.contains(k.as_str()))) {
            if let Some(b) = st.stats.breaks.get(f) {
                let mut t: Vec<(&String, &u32)> = b.iter().collect();
                t.sort_by(|a, b| b.1.cmp(a.1));
                let names: Vec<String> = t.iter().take(5).map(|(n, c)| format!("{n} ({c}x)")).collect();
                facts.push(format!("- Editing {f} has broken these tests before: {}", names.join(", ")));
            }
        }
        if !st.stats.flaky.is_empty() {
            let names: Vec<&String> = st.stats.flaky.keys().take(8).collect();
            facts.push(format!("- Known flaky tests (the engine re-runs them): {}", names.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")));
        }
        facts.dedup();
        if !facts.is_empty() {
            text.push_str("\nFrom the verification engine's history:\n");
            text.push_str(&facts.join("\n"));
            text.push('\n');
        }
        // Earlier attempts at similar tasks, so the same mistake is not repeated.
        let mut similar: Vec<(f64, &Attempt)> = st.attempts.iter().rev().take(400).map(|a| (similarity(&tw, &words(&a.task)), a)).filter(|(s, _)| *s >= 0.5).collect();
        similar.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
        let prior: Vec<String> = similar
            .iter()
            .take(4)
            .map(|(_, a)| {
                if a.outcome == "verified" {
                    format!("- \"{}\" was done before and verified (files: {}).", clip(&a.task, 120), a.files.join(", "))
                } else {
                    format!("- \"{}\" failed before: {}", clip(&a.task, 120), clip(&a.reason, 220))
                }
            })
            .collect();
        if !prior.is_empty() {
            text.push_str("\nEarlier attempts at similar tasks:\n");
            text.push_str(&prior.join("\n"));
            text.push('\n');
        }
        Briefing { text, shown, held }
    }

    /// Mirror decision for one retrieved vault note: skip it if it was
    /// measured to hurt, otherwise show it or (with probability HOLDOUT)
    /// withhold it so its effect can be measured. The id is `vault:<path>`.
    pub fn vault_decide(&self, path: &str) -> VaultPick {
        let id = format!("vault:{path}");
        let hold = self.coin() < self.holdout();
        let mut st = self.st.lock();
        let e = st.vault_notes.entry(id.clone()).or_insert_with(|| Lesson { id: id.clone(), text: path.to_string(), source: id.clone(), created_ms: now_ms(), ..Default::default() });
        if e.retired {
            VaultPick::Skip
        } else if hold {
            VaultPick::Hold
        } else {
            VaultPick::Show
        }
    }

    /// Vault notes with their measured effect, best first.
    pub fn vault_report(&self) -> Vec<VaultNoteStat> {
        let st = self.st.lock();
        let mut v: Vec<VaultNoteStat> = st
            .vault_notes
            .values()
            .map(|l| VaultNoteStat { path: l.text.clone(), shown: l.shown, shown_ok: l.shown_ok, held: l.held, held_ok: l.held_ok, effect: l.effect(), retired: l.retired })
            .collect();
        v.sort_by(|a, b| b.effect.partial_cmp(&a.effect).unwrap_or(std::cmp::Ordering::Equal).then(a.path.cmp(&b.path)));
        v
    }

    /// Lessons the mirror has measured as helpful (enough agents, clear gain).
    pub fn helpful_lessons(&self, min_n: u32, min_effect: f64) -> Vec<Lesson> {
        self.st.lock().lessons.iter().filter(|l| !l.retired && l.shown + l.held >= min_n && l.shown >= 2 && l.held >= 1 && l.effect() >= min_effect).cloned().collect()
    }

    /// Lessons written by one agent run.
    pub fn lessons_from(&self, source: &str) -> Vec<Lesson> {
        self.st.lock().lessons.iter().filter(|l| l.source == source).cloned().collect()
    }

    /// Record an agent's outcome: credit the lessons it saw or had withheld,
    /// and learn which files break which tests.
    pub fn record(&self, a: Attempt, b: &Briefing, flaky: &[String]) {
        let ok = a.outcome == "verified";
        let mut st = self.st.lock();
        st.stats.agents += 1;
        if ok {
            st.stats.verified += 1;
        }
        for l in st.lessons.iter_mut() {
            if b.shown.contains(&l.id) {
                l.shown += 1;
                l.shown_ok += ok as u32;
            } else if b.held.contains(&l.id) {
                l.held += 1;
                l.held_ok += ok as u32;
            }
            // Retire lessons that measurably hurt once there is enough evidence.
            if !l.retired && l.shown >= 6 && l.held >= 3 && l.effect() < -0.2 {
                l.retired = true;
            }
        }
        for (id, l) in st.vault_notes.iter_mut() {
            if b.shown.contains(id) {
                l.shown += 1;
                l.shown_ok += ok as u32;
            } else if b.held.contains(id) {
                l.held += 1;
                l.held_ok += ok as u32;
            }
            if !l.retired && l.shown >= 6 && l.held >= 3 && l.effect() < -0.2 {
                l.retired = true;
            }
        }
        if !ok && !a.failing.is_empty() {
            for f in &a.files {
                let e = st.stats.breaks.entry(f.clone()).or_default();
                for t in a.failing.iter().take(12) {
                    *e.entry(t.clone()).or_default() += 1;
                }
            }
        }
        for t in flaky {
            *st.stats.flaky.entry(t.clone()).or_default() += 1;
        }
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(self.dir.join("attempts.jsonl")) {
            let _ = writeln!(f, "{}", serde_json::to_string(&a).unwrap_or_default());
        }
        st.attempts.push(a);
        if st.attempts.len() > 5000 {
            let cut = st.attempts.len() - 5000;
            st.attempts.drain(..cut);
        }
        self.save(&st);
    }

    /// Count one finished agent for (task kind, model). A verified change also
    /// appends to cost_curve.jsonl.
    pub fn note_model(&self, kind: &str, model: &str, verified: bool, tokens: u64, cost_usd: f64) {
        let mut st = self.st.lock();
        let e = st.stats.ladder.entry(kind.to_string()).or_default().entry(model.to_string()).or_default();
        e.attempts += 1;
        e.tokens += tokens;
        e.cost_usd += cost_usd;
        if verified {
            e.verified += 1;
            let pt = CostPoint { ts_ms: now_ms(), model: model.to_string(), kind: kind.to_string(), tokens, cost_usd };
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(self.dir.join("cost_curve.jsonl")) {
                let _ = writeln!(f, "{}", serde_json::to_string(&pt).unwrap_or_default());
            }
        }
        self.save(&st);
    }

    /// Count one finished worker for a strategy.
    pub fn note_strategy(&self, name: &str, verified: bool) {
        let mut st = self.st.lock();
        let e = st.stats.strategies.entry(name.to_string()).or_default();
        e.attempts += 1;
        if verified {
            e.verified += 1;
        }
        self.save(&st);
    }

    /// (attempts, verified) of a strategy on this repo.
    pub fn strategy_stats(&self, name: &str) -> (u64, u64) {
        self.st.lock().stats.strategies.get(name).map(|s| (s.attempts, s.verified)).unwrap_or((0, 0))
    }

    pub fn model_stats(&self, kind: &str, model: &str) -> ModelKindStats {
        self.st.lock().stats.ladder.get(kind).and_then(|m| m.get(model)).cloned().unwrap_or_default()
    }

    /// Has this model a recorded verified success on this kind of task here?
    pub fn has_verified(&self, kind: &str, model: &str) -> bool {
        self.model_stats(kind, model).verified > 0
    }

    pub fn cost_points(&self) -> Vec<CostPoint> {
        std::fs::read_to_string(self.dir.join("cost_curve.jsonl")).map(|t| t.lines().filter_map(|l| serde_json::from_str(l).ok()).collect()).unwrap_or_default()
    }

    pub fn cost_curve(&self) -> CostCurve {
        summarize_curve(&self.cost_points())
    }

    /// For the UI bridge (`knowledge.cost_curve`).
    pub fn cost_curve_view(&self) -> serde_json::Value {
        let pts = self.cost_points();
        let st = self.st.lock();
        serde_json::json!({
            "curve": summarize_curve(&pts),
            "points": pts.iter().rev().take(200).rev().collect::<Vec<_>>(),
            "models": st.stats.ladder,
        })
    }

    /// Did an agent of this swarm already get this exact task verified?
    pub fn verified_in(&self, swarm: &str, task: &str) -> bool {
        self.st.lock().attempts.iter().any(|a| a.swarm == swarm && a.task == task && a.outcome == "verified")
    }

    pub fn end_cycle(&self) {
        let mut st = self.st.lock();
        st.stats.cycles += 1;
        self.save(&st);
    }

    /// Recent attempts of one swarm cycle, for the reflection agent.
    pub fn cycle_digest(&self, swarm: &str, cycle: usize) -> String {
        let st = self.st.lock();
        st.attempts
            .iter()
            .filter(|a| a.swarm == swarm && a.cycle == cycle)
            .map(|a| {
                format!(
                    "- [{}] {}: \"{}\" files: {}{}",
                    a.outcome,
                    a.agent,
                    clip(&a.task, 160),
                    if a.files.is_empty() { "none".into() } else { a.files.join(", ") },
                    if a.outcome == "verified" { String::new() } else { format!("\n  why: {}", clip(&a.reason, 400)) }
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Short history for a planner: what was done, what keeps failing.
    pub fn planner_digest(&self, n: usize) -> String {
        let st = self.st.lock();
        let mut done = Vec::new();
        let mut failed = Vec::new();
        for a in st.attempts.iter().rev().take(300) {
            let line = clip(&a.task, 140);
            if a.outcome == "verified" {
                if done.len() < n && !done.contains(&line) {
                    done.push(line);
                }
            } else if failed.len() < n && !failed.iter().any(|(t, _)| t == &line) {
                failed.push((line, clip(&a.reason, 160)));
            }
        }
        let mut s = String::new();
        if !done.is_empty() {
            s.push_str("Already improved (verified) in earlier rounds; do not repeat:\n");
            for d in &done {
                s.push_str(&format!("- {d}\n"));
            }
        }
        if !failed.is_empty() {
            s.push_str("Tried and failed; only retry with a different approach:\n");
            for (t, r) in &failed {
                s.push_str(&format!("- {t} (why: {r})\n"));
            }
        }
        s
    }

    /// Everything, for the UI and MCP.
    pub fn view(&self) -> serde_json::Value {
        let st = self.st.lock();
        let mut lessons: Vec<&Lesson> = st.lessons.iter().collect();
        lessons.sort_by(|a, b| b.score().partial_cmp(&a.score()).unwrap_or(std::cmp::Ordering::Equal));
        serde_json::json!({
            "dir": self.dir,
            "agents": st.stats.agents,
            "verified": st.stats.verified,
            "cycles": st.stats.cycles,
            "lessons": lessons.iter().map(|l| serde_json::json!({
                "id": l.id, "text": l.text, "source": l.source, "files": l.files, "retired": l.retired, "echoes": l.echoes,
                "shown": l.shown, "shown_ok": l.shown_ok, "held": l.held, "held_ok": l.held_ok, "effect": l.effect(),
            })).collect::<Vec<_>>(),
            "vault_notes": vault_notes_json(&st.vault_notes),
            "attempts": st.attempts.iter().rev().take(200).collect::<Vec<_>>(),
            "breaks": st.stats.breaks,
            "flaky": st.stats.flaky,
        })
    }

    pub fn forget(&self) {
        let mut st = self.st.lock();
        *st = State::default();
        let _ = std::fs::remove_file(self.dir.join("attempts.jsonl"));
        self.save(&st);
    }
}

/// What the mirror decided for a retrieved vault note.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VaultPick {
    Show,
    Hold,
    Skip,
}

/// One vault note's measured effect.
#[derive(Clone, Debug, Serialize)]
pub struct VaultNoteStat {
    pub path: String,
    pub shown: u32,
    pub shown_ok: u32,
    pub held: u32,
    pub held_ok: u32,
    pub effect: f64,
    pub retired: bool,
}

fn vault_notes_json(m: &BTreeMap<String, Lesson>) -> Vec<serde_json::Value> {
    let mut v: Vec<&Lesson> = m.values().collect();
    v.sort_by(|a, b| b.effect().partial_cmp(&a.effect()).unwrap_or(std::cmp::Ordering::Equal).then(a.text.cmp(&b.text)));
    v.iter()
        .map(|l| serde_json::json!({"path": l.text, "source": l.source, "shown": l.shown, "shown_ok": l.shown_ok, "held": l.held, "held_ok": l.held_ok, "effect": l.effect(), "retired": l.retired, "measured": l.shown + l.held >= 4}))
        .collect()
}

/// A lesson must point at something in this codebase (a path, an
/// identifier, a quoted name); "functions should be documented" is advice
/// every model already has and teaches the next agent nothing.
fn is_specific(text: &str) -> bool {
    if text.contains('`') || text.contains("::") || text.contains('/') || text.contains('\\') {
        return true;
    }
    let exts = [".rs", ".py", ".ts", ".tsx", ".js", ".go", ".java", ".cs", ".toml", ".json", ".yaml", ".yml", ".md"];
    if exts.iter().any(|e| text.contains(e)) {
        return true;
    }
    text.split(|c: char| !c.is_alphanumeric() && c != '_').any(|w| {
        let snake = w.contains('_') && w.len() > 3;
        let camel = w.len() > 3 && w.chars().skip(1).any(|c| c.is_uppercase()) && w.chars().any(|c| c.is_lowercase());
        let call = text.contains(&format!("{w}(")) && w.len() > 2;
        snake || camel || call
    })
}

fn clip(s: &str, n: usize) -> String {
    let s = s.replace(['\n', '\r'], " ");
    if s.chars().count() <= n {
        s
    } else {
        format!("{}…", s.chars().take(n).collect::<String>())
    }
}

fn render_markdown(repo: &Path, st: &State) -> String {
    let mut s = format!("# What throng has learned about {}\n\n", repo.display());
    let rate = if st.stats.agents > 0 { st.stats.verified as f64 * 100.0 / st.stats.agents as f64 } else { 0.0 };
    s.push_str(&format!("{} agents have worked on this project over {} improvement cycles; {:.0}% produced a verified change.\n\n", st.stats.agents, st.stats.cycles, rate));
    let mut live: Vec<&Lesson> = st.lessons.iter().filter(|l| !l.retired).collect();
    live.sort_by(|a, b| b.score().partial_cmp(&a.score()).unwrap_or(std::cmp::Ordering::Equal));
    s.push_str("## Lessons\n\nEffect is the measured change in success rate for agents shown the lesson versus agents it was withheld from.\n\n");
    for l in &live {
        let n = l.shown + l.held;
        let ev = if n >= 4 { format!("{:+.0}% (shown {}/{} ok, withheld {}/{} ok)", l.effect() * 100.0, l.shown_ok, l.shown, l.held_ok, l.held) } else { format!("not measured yet (n={n})") };
        s.push_str(&format!("- {}  \n  {} · from {}{}\n", l.text, ev, l.source, if l.echoes > 0 { format!(" · written independently {} more time(s)", l.echoes) } else { String::new() }));
    }
    let retired: Vec<&Lesson> = st.lessons.iter().filter(|l| l.retired).collect();
    if !retired.is_empty() {
        s.push_str("\n## Retired (measured to hurt)\n\n");
        for l in retired {
            s.push_str(&format!("- ~~{}~~ ({:+.0}%)\n", l.text, l.effect() * 100.0));
        }
    }
    if !st.stats.breaks.is_empty() {
        s.push_str("\n## Fragile files\n\n");
        for (f, t) in &st.stats.breaks {
            let total: u32 = t.values().sum();
            s.push_str(&format!("- {f}: broke tests {total} time(s) ({})\n", t.keys().take(6).cloned().collect::<Vec<_>>().join(", ")));
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn attempt(ok: bool) -> Attempt {
        Attempt {
            ts_ms: 0,
            swarm: "s".into(),
            cycle: 0,
            agent: "w-0".into(),
            task: "fix the parser in src/parse.rs".into(),
            outcome: if ok { "verified" } else { "failed" }.into(),
            files: vec!["src/parse.rs".into()],
            failing: if ok { vec![] } else { vec!["parses_empty".into()] },
            reason: "parses_empty failed".into(),
            steps: 3,
            tokens: 10,
        }
    }

    #[test]
    fn lessons_dedupe_brief_and_measure() {
        let d = tempfile::tempdir().unwrap();
        let k = Knowledge::open(d.path(), d.path());
        assert_eq!(k.add_lessons(&["The parser lives in src/parse.rs and returns Result<Ast, ParseError>.".into()], &["src/parse.rs".into()], "w-1"), 1);
        assert_eq!(k.add_lessons(&["The parser lives in src/parse.rs and it returns Result<Ast, ParseError>".into(), "tests pass".into()], &[], "w-2"), 0);
        // Show it many times to verified agents, hold it from failing ones.
        for i in 0..40 {
            let b = k.brief("fix the parser in src/parse.rs", &["src/parse.rs".into()]);
            let ok = !b.shown.is_empty() || i % 5 == 0;
            k.record(attempt(ok), &b, &[]);
        }
        let v = k.view();
        let l = &v["lessons"][0];
        assert!(l["shown"].as_u64().unwrap() > 0 && l["held"].as_u64().unwrap() > 0, "holdout must happen: {l}");
        assert!(l["effect"].as_f64().unwrap() > 0.3, "helpful lesson should measure positive: {l}");
        assert_eq!(l["echoes"], 1);
        assert!(v["breaks"]["src/parse.rs"]["parses_empty"].as_u64().unwrap() > 0);
        let b = k.brief("fix the parser in src/parse.rs", &["src/parse.rs".into()]);
        assert!(b.text.contains("broken these tests before"));
        assert!(std::fs::read_to_string(k.dir.join("KNOWLEDGE.md")).unwrap().contains("parser lives"));
        // Reloads from disk.
        let k2 = Knowledge::open(d.path(), d.path());
        assert_eq!(k2.view()["lessons"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn knowledge_follows_the_project_across_clones() {
        if std::env::var_os("THRONG_IN_SANDBOX").is_some() {
            eprintln!("skipped: nested inside a throng sandbox (this test needs a real user environment)");
            return;
        }
        let git = |dir: &Path, args: &[&str]| {
            let ok = std::process::Command::new("git").args(args).current_dir(dir).output().map(|o| o.status.success()).unwrap_or(false);
            assert!(ok, "git {args:?}");
        };
        let a = tempfile::tempdir().unwrap();
        std::fs::write(a.path().join("f.txt"), "x").unwrap();
        git(a.path(), &["init", "-q"]);
        git(a.path(), &["add", "-A"]);
        git(a.path(), &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-qm", "first"]);
        let b = tempfile::tempdir().unwrap();
        let clone = b.path().join("elsewhere");
        git(b.path(), &["clone", "-q", a.path().to_str().unwrap(), "elsewhere"]);
        let data = tempfile::tempdir().unwrap();
        Knowledge::open(data.path(), a.path()).add_lessons(&["The entry point lives in src/main.rs and calls run().".into()], &[], "w-1");
        let there = Knowledge::open(data.path(), &clone);
        assert_eq!(there.view()["lessons"].as_array().unwrap().len(), 1, "a clone in another folder sees the same knowledge");
        assert!(identity_key(&clone).starts_with("git-"));
    }

    #[test]
    fn generic_advice_is_dropped() {
        assert!(!is_specific("Public functions in Rust should have comprehensive documentation comments."));
        assert!(is_specific("src/lib.rs and src/parse.rs are the main source files."));
        assert!(is_specific("Inventory::take panics when the SKU is missing."));
        assert!(is_specific("price_cents is computed with floating point in parse_line."));
    }

    #[test]
    fn harmful_lessons_retire() {
        let d = tempfile::tempdir().unwrap();
        let k = Knowledge::open(d.path(), d.path());
        k.add_lessons(&["Always rewrite src/parse.rs from scratch instead of editing it.".into()], &[], "w-9");
        for _ in 0..60 {
            let b = k.brief("change the parser in src/parse.rs", &[]);
            let ok = b.shown.is_empty();
            k.record(attempt(ok), &b, &[]);
        }
        assert_eq!(k.view()["lessons"][0]["retired"], true);
    }
}
