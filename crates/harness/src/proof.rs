//! The independent proof gate: acceptance tests written by a separate model
//! call (the examiner) from the goal alone, kept only when they fail on the
//! untouched repository by a real assertion, then run against the change.
//!
//! 1. **Examiner.** One model call in its own context. It sees the goal, the
//!    repository map of the BASE (signatures, `crate::repomap`) and the
//!    existing tests. It never sees the worker's diff or transcript. It writes
//!    K test files (default 2) from a per-language template: pytest for
//!    Python, `cargo test` integration tests for Rust. (JS and Go: not yet.)
//! 2. **Keep rule.** A test is kept if and only if it fails on the base by an
//!    assertion: in pytest the test's own call raised `AssertionError` or
//!    pytest's `Failed` (`pytest.fail`, `pytest.raises` that saw nothing);
//!    collection errors, import and syntax errors, fixture errors and any
//!    other exception type do not count. In Rust the test compiled, ran and
//!    panicked; a compile error does not count. The rule never looks at a
//!    candidate, so a candidate cannot talk a test out of the gate.
//! 3. **Gate.** Every kept test runs against the candidate in the engine's
//!    build slot (never in the user's working tree). Any kept test failing
//!    means the change is not verified.
//!
//! Python proof runs use `python -B` and `PYTHONDONTWRITEBYTECODE=1`, so no
//! bytecode from one state can grade another.

use crate::llm::Message;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;
use throng_engine::tree::WorkspaceState;
use throng_engine::{Engine, Priority, Project, ProjectKind};

/// The examiner's system prompt starts with this (scripted test providers
/// match on it). It never contains the lead's "You are throng".
pub const EXAMINER_ROLE: &str = "You are the examiner";

/// Acceptance tests the examiner writes by default.
pub const DEFAULT_TESTS: usize = 2;

/// Per test-file run limit in the build slot.
const RUN_TIMEOUT: Duration = Duration::from_secs(180);

/// Marker line the pytest runner prints its per-test records on.
const MARK: &str = "THRONG_PROOF_RECORDS ";

/// Runs pytest with a plugin that records, per test, the phase that failed,
/// the exception type and whether the exception left the test through a
/// `with pytest.raises(...)` block (a raises mismatch: the code raised the
/// wrong exception), then prints the records on one marker line. Passed to
/// `python -B -c`; pytest's own arguments follow.
pub const PYTEST_RUNNER: &str = r#"import ast, json, os, sys
import pytest
R = []
S = {}
def norm(p):
    return os.path.normcase(os.path.abspath(str(p)))
def spans(path):
    if path not in S:
        out = []
        try:
            for n in ast.walk(ast.parse(open(path, encoding="utf-8").read())):
                if isinstance(n, (ast.With, ast.AsyncWith)):
                    for it in n.items:
                        c = it.context_expr
                        f = c.func if isinstance(c, ast.Call) else None
                        name = f.attr if isinstance(f, ast.Attribute) else (f.id if isinstance(f, ast.Name) else "")
                        if name == "raises" and n.body:
                            out.append((n.body[0].lineno, n.end_lineno))
        except Exception:
            pass
        S[path] = out
    return S[path]
def in_raises(item, e):
    path = norm(getattr(item, "path", None) or item.fspath)
    sp = spans(path)
    tb = e.tb
    while tb is not None:
        if norm(tb.tb_frame.f_code.co_filename) == path and any(a <= tb.tb_lineno <= b for a, b in sp):
            return True
        tb = tb.tb_next
    return False
class P:
    @pytest.hookimpl(hookwrapper=True)
    def pytest_runtest_makereport(self, item, call):
        o = yield
        r = o.get_result()
        if r.when == "call" or r.outcome != "passed":
            e = call.excinfo
            raises = bool(e) and r.when == "call" and r.outcome == "failed" and in_raises(item, e)
            R.append({"id": item.nodeid, "when": r.when, "outcome": r.outcome, "exc": e.typename if e else "", "msg": str(e.value)[:300] if e else "", "raises": raises})
    def pytest_collectreport(self, report):
        if report.failed:
            R.append({"id": report.nodeid, "when": "collect", "outcome": "failed", "exc": "", "msg": str(report.longrepr)[-400:]})
code = pytest.main(sys.argv[1:], plugins=[P()])
sys.stdout.write("\nTHRONG_PROOF_RECORDS " + json.dumps(R) + "\n")
sys.stdout.flush()
sys.exit(int(code))
"#;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Lang {
    Python,
    Rust,
}

impl Lang {
    pub fn as_str(self) -> &'static str {
        match self {
            Lang::Python => "python",
            Lang::Rust => "rust",
        }
    }
}

/// How a project's proof tests run.
#[derive(Clone, Debug, PartialEq)]
pub struct Runner {
    pub lang: Lang,
    /// The engine profile proof tests run under (Rust: the default `cargo test` profile).
    pub profile: String,
    /// Python: the command that starts the project's interpreter, e.g.
    /// `["python"]` or `["uv", "run", "python"]`.
    pub python: Vec<String>,
}

/// The proof runner for a project: Python when its main check runs pytest,
/// Rust when it is a cargo project checked with `cargo test`. Other
/// languages (JS, Go, ...) have no proof template yet: None.
pub fn runner(project: &Project) -> Option<Runner> {
    let profile = project.profiles.first()?;
    if project.kind == ProjectKind::Rust && profile.rust_test {
        return Some(Runner { lang: Lang::Rust, profile: profile.name.clone(), python: vec![] });
    }
    let cmd = std::iter::once(profile.program.as_str()).chain(profile.args.iter().map(String::as_str)).collect::<Vec<_>>().join(" ");
    let python = python_command(&cmd)?;
    Some(Runner { lang: Lang::Python, profile: profile.name.clone(), python })
}

/// The interpreter part of a pytest check command: `python -m pytest -q` ->
/// `python`; `uv run pytest -q` -> `uv run python`; `.venv/bin/python -m
/// pytest` -> `.venv/bin/python`. None when the command does not run pytest.
pub fn python_command(cmd: &str) -> Option<Vec<String>> {
    if !cmd.contains("pytest") {
        return None;
    }
    let toks: Vec<&str> = cmd.split_whitespace().collect();
    let base = |t: &str| t.rsplit(['/', '\\']).next().unwrap_or(t).trim_end_matches(".exe").to_ascii_lowercase();
    for (i, t) in toks.iter().enumerate() {
        let b = base(t);
        if b.starts_with("python") || b == "py" {
            return Some(toks[..=i].iter().map(|s| s.to_string()).collect());
        }
        if b == "pytest" || b.starts_with("pytest") {
            let mut v: Vec<String> = toks[..i].iter().map(|s| s.to_string()).collect();
            v.push("python".into());
            return Some(v);
        }
    }
    None
}

/// A kept proof test.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Kept {
    pub name: String,
    pub file: String,
}

/// A test (or a whole file, or the examiner's reply) that was not kept, and why.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Discarded {
    pub name: String,
    pub reason: String,
}

/// The verdict's `proof` field.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ProofReport {
    pub examiner_model: String,
    pub kept: Vec<Kept>,
    pub discarded: Vec<Discarded>,
    /// Kept tests that fail on the final change.
    pub candidate_failures: Vec<String>,
}

/// The proof gate's status on the final change.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// Every kept test passes on the change.
    Pass,
    /// A kept test fails on the change.
    Fail,
    /// The examiner's tests were all discarded (or it wrote none): no proof.
    NoneKept,
    /// The gate did not run on the final change (its other checks failed first).
    NotRun,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Pass => "pass",
            Status::Fail => "fail",
            Status::NoneKept => "none_kept",
            Status::NotRun => "not_run",
        }
    }
}

/// A test file the examiner wrote.
#[derive(Clone, Debug, PartialEq)]
pub struct TestFile {
    pub path: String,
    pub content: Vec<u8>,
}

/// The examiner's tests and the keep rule's decisions, made once per goal.
#[derive(Clone, Debug, Default)]
pub struct Exam {
    pub examiner_model: String,
    pub files: Vec<TestFile>,
    pub kept: Vec<Kept>,
    pub discarded: Vec<Discarded>,
}

impl Exam {
    /// Files holding at least one kept test.
    pub fn kept_files(&self) -> Vec<&TestFile> {
        self.files.iter().filter(|f| self.kept.iter().any(|k| k.file == f.path)).collect()
    }

    pub fn report(&self, candidate_failures: Vec<String>) -> ProofReport {
        ProofReport { examiner_model: self.examiner_model.clone(), kept: self.kept.clone(), discarded: self.discarded.clone(), candidate_failures }
    }
}

/// One run of the kept tests against a candidate.
#[derive(Clone, Debug, Default)]
pub struct GateRun {
    /// Kept tests that did not pass (`file::name`).
    pub failures: Vec<String>,
    /// What the failing tests printed, for the worker.
    pub output: String,
}

impl GateRun {
    pub fn passed(&self) -> bool {
        self.failures.is_empty()
    }
}

fn clip(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        format!("{}...", s.chars().take(n).collect::<String>())
    }
}

/// The last `n` characters of `s`.
fn tail(s: &str, n: usize) -> String {
    let c = s.chars().count();
    if c <= n {
        s.to_string()
    } else {
        format!("...{}", s.chars().skip(c - n).collect::<String>())
    }
}

// ---------- the examiner ----------

/// Paths in `state`, as text files, that look like tests of `lang`.
fn existing_tests(lang: Lang, state: &WorkspaceState) -> Vec<String> {
    let mut v: Vec<String> = state
        .files()
        .into_iter()
        .map(|(p, _)| p)
        .filter(|p| {
            let name = p.rsplit('/').next().unwrap_or(p);
            match lang {
                Lang::Python => name.ends_with(".py") && (name.starts_with("test_") || name.ends_with("_test.py") || name == "conftest.py"),
                Lang::Rust => name.ends_with(".rs") && (p.starts_with("tests/") || p.contains("/tests/")),
            }
        })
        .filter(|p| !is_proof_name(p))
        .collect();
    v.sort();
    v
}

/// A proof test file name (`test_throng_proof_<n>.py`, `throng_proof_<n>.rs`).
pub fn is_proof_name(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.starts_with("test_throng_proof_") || name.starts_with("throng_proof_")
}

/// Rust crates in the base: (directory with a trailing `/`, or "" for the
/// root, and the crate name as code writes it).
fn rust_crates(state: &WorkspaceState) -> Vec<(String, String)> {
    let mut out = vec![];
    for (p, _) in state.files() {
        if p != "Cargo.toml" && !p.ends_with("/Cargo.toml") {
            continue;
        }
        if p.split('/').any(|seg| matches!(seg, "vendor" | "target" | "third_party")) {
            continue;
        }
        let Ok(bytes) = state.read(&p) else { continue };
        let Ok(v) = toml::from_str::<toml::Value>(&String::from_utf8_lossy(&bytes)) else { continue };
        let Some(name) = v.get("package").and_then(|p| p.get("name")).and_then(|n| n.as_str()) else { continue };
        let dir = p.strip_suffix("Cargo.toml").unwrap_or("").to_string();
        out.push((dir, name.replace('-', "_")));
    }
    out.sort();
    out
}

/// The directory new Python proof tests go in: where most existing tests are,
/// else `tests/`.
fn python_test_dir(state: &WorkspaceState) -> String {
    let mut counts: std::collections::BTreeMap<String, usize> = Default::default();
    for p in existing_tests(Lang::Python, state) {
        if p.ends_with("conftest.py") {
            continue;
        }
        let dir = match p.rfind('/') {
            Some(i) => p[..=i].to_string(),
            None => String::new(),
        };
        *counts.entry(dir).or_default() += 1;
    }
    counts.into_iter().max_by(|a, b| a.1.cmp(&b.1).then(b.0.cmp(&a.0))).map(|(d, _)| d).unwrap_or_else(|| "tests/".into())
}

/// `k` free proof test paths for `lang` in `state`.
pub fn proof_paths(lang: Lang, state: &WorkspaceState, k: usize) -> Vec<String> {
    let dir = match lang {
        Lang::Python => python_test_dir(state),
        Lang::Rust => {
            let crates = rust_crates(state);
            if crates.iter().any(|(d, _)| d.is_empty()) || crates.is_empty() {
                "tests/".into()
            } else {
                format!("{}tests/", crates[0].0)
            }
        }
    };
    let mut out = vec![];
    let mut n = 0usize;
    while out.len() < k {
        let p = match lang {
            Lang::Python => format!("{dir}test_throng_proof_{n}.py"),
            Lang::Rust => format!("{dir}throng_proof_{n}.rs"),
        };
        if !state.exists(&p) {
            out.push(p);
        }
        n += 1;
    }
    out
}

/// The examiner's request: the goal, the base's repository map and its
/// existing tests. Nothing from the worker.
pub fn examiner_messages(goal: &str, lang: Lang, base: &WorkspaceState, paths: &[String]) -> Vec<Message> {
    let k = paths.len();
    let system = format!(
        "{EXAMINER_ROLE}. You write acceptance tests for a change that someone else will make to a repository. You never see their change. \
Your tests decide whether that change is accepted, so they check exactly what the goal asks for and nothing more. You do not write or fix the code."
    );
    let map = crate::session::context::repo_map_text(base, goal, 1800);
    let mut tests_text = String::new();
    let mut budget = 14_000usize;
    for p in existing_tests(lang, base) {
        if budget < 400 {
            tests_text.push_str(&format!("--- {p} (not shown)\n"));
            continue;
        }
        let body = base.read(&p).map(|b| String::from_utf8_lossy(&b).to_string()).unwrap_or_default();
        let body = clip(&body, budget.min(5_000));
        budget = budget.saturating_sub(body.len());
        tests_text.push_str(&format!("--- {p}\n{body}\n"));
    }
    if tests_text.is_empty() {
        tests_text.push_str("(none)\n");
    }
    let (framework, rules) = match lang {
        Lang::Python => (
            "pytest",
            "- Python: one test function per file, named test_<what it checks>. Import the code the way the existing tests do.\n\
- A test fails on the current code only through `assert`, `pytest.raises` that does not see the required exception, or `pytest.fail`.\n\
- For a speed goal, run the workload in a child process (`subprocess.run([sys.executable, \"-c\", ...], timeout=...)`), catch `subprocess.TimeoutExpired` and `pytest.fail` on it."
                .to_string(),
        ),
        Lang::Rust => {
            let crates = rust_crates(base);
            let names = if crates.is_empty() {
                "the crate".to_string()
            } else {
                crates.iter().map(|(d, n)| format!("`{n}` (folder `{}`)", if d.is_empty() { "." } else { d.trim_end_matches('/') })).collect::<Vec<_>>().join(", ")
            };
            (
                "Rust integration tests run by `cargo test`",
                format!(
                    "- Rust: one #[test] function per file, using only the crate's public API (`use <crate>::...`). Crates: {names}.\n\
- A test fails on the current code only by panicking through assert!, assert_eq!, assert_ne! or panic!. It must compile against the current code.\n\
- Put a file in the tests/ folder of the crate it tests."
                ),
            )
        }
    };
    let example = &paths[0];
    let user = format!(
        "Goal (what the change must achieve):\n{goal}\n\n\
The repository before the change, as a map of its code (file: line: signature):\n{map}\n\n\
The repository's existing tests:\n{tests_text}\n\
Write {k} acceptance test file(s) for this goal with {framework}.\n\
Rules:\n\
- Each test must FAIL on the current code because an assertion fails, and PASS once the goal is met.\n\
- Each test checks ONE behaviour the goal states, with the fewest assertions that show it. Do not bundle many cases into one test: one wrong expectation sinks the whole test.\n\
- Use only inputs and expected results that the goal states or that follow directly from it. Do not invent edge cases or error cases the goal does not mention, and where it leaves a detail open (exact message text, ordering, formatting, which other inputs are invalid), do not assert on it. When unsure of an exact value, assert a property the goal states instead (totals balance, two ways of computing agree).\n\
- Use only names that exist in the map above or that the goal says must exist. A test that fails because a name is missing, a file does not import or the test does not compile counts for nothing.\n\
- Deterministic and fast: no network, no sleeping, no unseeded randomness; each test finishes in a few seconds.\n\
- Change no other file.\n\
{rules}\n\n\
Reply with exactly {k} file(s) and nothing else, each in this form:\n\
<file path=\"{example}\">\n...the whole file...\n</file>\n\
Use these paths: {}",
        paths.join(", ")
    );
    vec![Message::system(system), Message::user(user)]
}

fn file_re() -> &'static regex::Regex {
    static R: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    R.get_or_init(|| regex::Regex::new(r#"(?s)<file\s+path\s*=\s*"([^"]+)"\s*>(.*?)</file>"#).unwrap())
}

fn fence_re() -> &'static regex::Regex {
    static R: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    R.get_or_init(|| regex::Regex::new(r"(?s)```[A-Za-z0-9_+-]*[ \t]*\n(.*?)```").unwrap())
}

/// Code inside one ``` fence, or the text itself.
fn unfence(s: &str) -> String {
    let t = s.trim_matches(|c| c == '\n' || c == '\r');
    if t.trim_start().starts_with("```") {
        if let Some(c) = fence_re().captures(t) {
            return c[1].to_string();
        }
    }
    let mut out = t.to_string();
    if !out.ends_with('\n') {
        out.push('\n');
    }
    out
}

/// A pytest file that uses `pytest.` without importing it would fail with a
/// NameError (discarded by the keep rule) for a reason that has nothing to
/// do with the goal: add the import, after any `from __future__` lines.
pub fn repair_python(body: &str) -> String {
    let imports = body.lines().any(|l| {
        let t = l.trim_start();
        t.starts_with("import pytest") || t.starts_with("from pytest") || (t.starts_with("import ") && t.split(|c: char| c == ',' || c.is_whitespace()).any(|w| w == "pytest"))
    });
    if imports || !body.contains("pytest.") {
        return body.to_string();
    }
    let lines: Vec<&str> = body.split_inclusive('\n').collect();
    let at = lines.iter().rposition(|l| l.trim_start().starts_with("from __future__")).map(|i| i + 1).unwrap_or(0);
    let mut out = String::with_capacity(body.len() + 14);
    for l in &lines[..at] {
        out.push_str(l);
    }
    out.push_str("import pytest\n");
    for l in &lines[at..] {
        out.push_str(l);
    }
    out
}

/// May the examiner put a proof test at `path`? Only proof-named files in a
/// test folder, never an existing file, never outside the repository.
fn path_ok(lang: Lang, path: &str, base: &WorkspaceState, crates: &[(String, String)]) -> bool {
    if path.contains("..") || path.starts_with('/') || path.contains('\\') || path.contains(':') || base.exists(path) {
        return false;
    }
    let name = path.rsplit('/').next().unwrap_or(path);
    let dir = &path[..path.len() - name.len()];
    let num = |rest: &str, ext: &str| rest.strip_suffix(ext).is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()));
    match lang {
        Lang::Python => name.strip_prefix("test_throng_proof_").is_some_and(|r| num(r, ".py")),
        Lang::Rust => name.strip_prefix("throng_proof_").is_some_and(|r| num(r, ".rs")) && crates.iter().any(|(d, _)| format!("{d}tests/") == dir),
    }
}

/// The test files in the examiner's reply. File i goes to `paths[i]` unless
/// the examiner chose another valid proof path (a Rust workspace member).
pub fn parse_reply(text: &str, lang: Lang, base: &WorkspaceState, paths: &[String]) -> (Vec<TestFile>, Vec<Discarded>) {
    let crates = if lang == Lang::Rust { rust_crates(base) } else { vec![] };
    let mut bodies: Vec<(Option<String>, String)> = file_re().captures_iter(text).map(|c| (Some(c[1].trim().to_string()), unfence(&c[2]))).collect();
    if bodies.is_empty() {
        bodies = fence_re().captures_iter(text).map(|c| (None, c[1].to_string())).collect();
    }
    let mut files: Vec<TestFile> = vec![];
    let mut discarded = vec![];
    let mut used: BTreeSet<String> = BTreeSet::new();
    let mut stems: BTreeSet<String> = BTreeSet::new();
    for (i, (asked, body)) in bodies.into_iter().enumerate() {
        if i >= paths.len() {
            discarded.push(Discarded { name: asked.unwrap_or_else(|| format!("file {}", i + 1)), reason: format!("more than the {} file(s) asked for", paths.len()) });
            continue;
        }
        if body.trim().is_empty() {
            discarded.push(Discarded { name: asked.unwrap_or_else(|| paths[i].clone()), reason: "empty file".into() });
            continue;
        }
        if body.len() > 64 * 1024 {
            discarded.push(Discarded { name: asked.unwrap_or_else(|| paths[i].clone()), reason: "larger than 64 KB".into() });
            continue;
        }
        let stem = |p: &str| p.rsplit('/').next().unwrap_or(p).to_string();
        let path = match asked {
            Some(a) if path_ok(lang, &a, base, &crates) && !used.contains(&a) && !stems.contains(&stem(&a)) => a,
            _ => {
                // The planned path, or the next free one if the examiner already took it.
                let mut p = paths[i].clone();
                let mut n = paths.len();
                while used.contains(&p) || stems.contains(&stem(&p)) || base.exists(&p) {
                    let dir = &paths[i][..paths[i].len() - stem(&paths[i]).len()];
                    p = match lang {
                        Lang::Python => format!("{dir}test_throng_proof_{n}.py"),
                        Lang::Rust => format!("{dir}throng_proof_{n}.rs"),
                    };
                    n += 1;
                }
                p
            }
        };
        used.insert(path.clone());
        stems.insert(stem(&path));
        let body = if lang == Lang::Python { repair_python(&body) } else { body };
        files.push(TestFile { path, content: body.into_bytes() });
    }
    if files.is_empty() && discarded.is_empty() {
        discarded.push(Discarded { name: "examiner".into(), reason: "the examiner's reply held no test file".into() });
    }
    (files, discarded)
}

// ---------- running tests in the build slot ----------

/// One pytest record from [`PYTEST_RUNNER`].
#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct Record {
    pub id: String,
    pub when: String,
    pub outcome: String,
    #[serde(default)]
    pub exc: String,
    #[serde(default)]
    pub msg: String,
    /// The exception left the test through a `with pytest.raises(...)` block.
    #[serde(default)]
    pub raises: bool,
}

/// The records on the runner's marker line; None when it never printed one.
pub fn parse_records(out: &str) -> Option<Vec<Record>> {
    let line = out.lines().rev().find_map(|l| l.trim_end().strip_prefix(MARK))?;
    serde_json::from_str(line).ok()
}

/// Output without the runner's marker line.
fn visible_output(out: &str) -> String {
    out.lines().filter(|l| !l.starts_with(MARK)).collect::<Vec<_>>().join("\n")
}

/// The test name in a pytest node id (`tests/test_x.py::test_y` -> `test_y`).
fn node_name(id: &str) -> Option<&str> {
    id.split_once("::").map(|(_, n)| n)
}

/// Does a node id belong to `file`? pytest writes ids relative to its rootdir.
fn node_in(id: &str, file: &str) -> bool {
    let f = id.split("::").next().unwrap_or(id);
    f == file || file.ends_with(&format!("/{f}")) || f.ends_with(&format!("/{file}"))
}

/// The last `E   ...` line of a pytest report: the error itself.
fn error_line(msg: &str) -> String {
    let e = msg.lines().rev().find_map(|l| l.trim_start().strip_prefix("E ")).map(|l| l.trim().to_string());
    clip(&e.unwrap_or_else(|| msg.lines().last().unwrap_or("").trim().to_string()), 200)
}

/// Exceptions that mean the test itself is broken (a missing or misspelled
/// name, a wrong call): never a behaviour of the code, even inside
/// `pytest.raises`.
const BROKEN_TEST: &[&str] = &["NameError", "AttributeError", "ImportError", "ModuleNotFoundError", "TypeError", "SyntaxError", "IndentationError", "UnboundLocalError"];

/// Keep rule for one Python file's records on the base.
pub fn keep_python(file: &str, records: &[Record]) -> (Vec<Kept>, Vec<Discarded>) {
    let mut kept = vec![];
    let mut discarded = vec![];
    for r in records.iter().filter(|r| r.when == "collect" && node_in(&r.id, file)) {
        discarded.push(Discarded { name: file.to_string(), reason: format!("does not collect on the base ({})", error_line(&r.msg)) });
    }
    let mut names: Vec<&str> = vec![];
    for r in records.iter().filter(|r| r.when != "collect" && node_in(&r.id, file)) {
        if let Some(n) = node_name(&r.id) {
            if !names.contains(&n) {
                names.push(n);
            }
        }
    }
    for n in names {
        let of: Vec<&Record> = records.iter().filter(|r| r.when != "collect" && node_in(&r.id, file) && node_name(&r.id) == Some(n)).collect();
        let disc = |reason: String| Discarded { name: n.to_string(), reason };
        if let Some(s) = of.iter().find(|r| r.when == "setup" && r.outcome != "passed") {
            discarded.push(disc(if s.outcome == "skipped" { "skipped on the base".into() } else { format!("fixture error on the base ({}: {})", s.exc, clip(&s.msg, 120)) }));
            continue;
        }
        let Some(c) = of.iter().find(|r| r.when == "call") else {
            discarded.push(disc("did not run on the base".into()));
            continue;
        };
        match c.outcome.as_str() {
            "failed" if c.exc == "AssertionError" || c.exc == "Failed" => kept.push(Kept { name: n.to_string(), file: file.to_string() }),
            // pytest.raises(X) saw another exception: the code raised the wrong one.
            "failed" if c.raises && !c.exc.is_empty() && !BROKEN_TEST.contains(&c.exc.as_str()) => kept.push(Kept { name: n.to_string(), file: file.to_string() }),
            "failed" => discarded.push(disc(format!("fails on the base with {}, not an assertion ({})", if c.exc.is_empty() { "an error" } else { &c.exc }, clip(&c.msg, 120)))),
            "passed" => discarded.push(disc("passes on the base, so it does not test the change".into())),
            _ => discarded.push(disc(format!("{} on the base", c.outcome))),
        }
    }
    (kept, discarded)
}

/// `cargo test` names that passed in a unit's output (`test name ... ok`).
fn rust_passed(out: &str) -> BTreeSet<String> {
    out.lines().filter_map(|l| l.trim().strip_prefix("test ")?.strip_suffix(" ... ok").map(String::from)).collect()
}

/// Is `unit` the integration test target of file stem `name`?
fn unit_matches(unit: &str, name: &str) -> bool {
    unit.starts_with("test:") && (unit == format!("test:{name}") || unit.ends_with(&format!(":{name}")))
}

fn file_stem(path: &str) -> String {
    let n = path.rsplit('/').next().unwrap_or(path);
    n.strip_suffix(".rs").or_else(|| n.strip_suffix(".py")).unwrap_or(n).to_string()
}

/// Run `targets` (pytest paths or node ids) on `state` in a build slot.
async fn run_pytest(engine: &Engine, project: &Arc<Project>, state: &WorkspaceState, runner: &Runner, targets: Vec<String>) -> anyhow::Result<throng_engine::CommandOutput> {
    let mut argv = runner.python.clone();
    argv.extend(["-B", "-c", PYTEST_RUNNER, "-q", "-p", "no:cacheprovider", "--continue-on-collection-errors", "--maxfail=1000"].iter().map(|s| s.to_string()));
    argv.extend(targets);
    let env = vec![("PYTHONDONTWRITEBYTECODE".to_string(), "1".to_string()), ("PYTHONUNBUFFERED".to_string(), "1".to_string())];
    engine.run_command_with(project, state, "proof", argv, env, true, RUN_TIMEOUT, false).await
}

fn gist(out: &str) -> String {
    let v = visible_output(out);
    let lines: Vec<&str> = v.lines().filter(|l| !l.trim().is_empty()).collect();
    clip(&lines.iter().rev().take(3).rev().cloned().collect::<Vec<_>>().join(" | "), 240)
}

/// The keep rule: run each examiner file on the BASE and keep the tests that
/// fail there by an assertion. Never looks at a candidate.
pub async fn keep(engine: &Engine, project: &Arc<Project>, base: &WorkspaceState, runner: &Runner, files: &[TestFile]) -> (Vec<Kept>, Vec<Discarded>) {
    let mut kept = vec![];
    let mut discarded = vec![];
    match runner.lang {
        Lang::Python => {
            for f in files {
                let st = base.with_file(&f.path, f.content.clone());
                match run_pytest(engine, project, &st, runner, vec![f.path.clone()]).await {
                    Err(e) => discarded.push(Discarded { name: f.path.clone(), reason: format!("could not run on the base: {}", clip(&format!("{e:#}"), 200)) }),
                    Ok(o) => match parse_records(&o.output) {
                        Some(recs) => {
                            let (k, d) = keep_python(&f.path, &recs);
                            if k.is_empty() && d.is_empty() {
                                discarded.push(Discarded { name: f.path.clone(), reason: "no test found in the file".into() });
                            }
                            kept.extend(k);
                            discarded.extend(d);
                        }
                        None => {
                            discarded.push(Discarded { name: f.path.clone(), reason: if o.timed_out { "timed out on the base".into() } else { format!("pytest did not run ({})", gist(&o.output)) } })
                        }
                    },
                }
            }
        }
        // One check per file: cargo builds every test target before running
        // any, so one file that does not compile would sink the others.
        Lang::Rust => {
            for f in files {
                let st = base.with_file(&f.path, f.content.clone());
                match engine.check(project, &st, &runner.profile, "proof", Priority::Blocking, false).await {
                    Err(e) => discarded.push(Discarded { name: f.path.clone(), reason: format!("could not run on the base: {}", clip(&format!("{e:#}"), 200)) }),
                    Ok(r) => {
                        let stem = file_stem(&f.path);
                        let Some(u) = r.units.iter().find(|u| unit_matches(&u.unit, &stem)) else {
                            discarded.push(Discarded { name: f.path.clone(), reason: "cargo found no test target for it".into() });
                            continue;
                        };
                        if u.counts.is_none() {
                            discarded.push(Discarded { name: f.path.clone(), reason: format!("does not compile or run on the base ({})", clip(&crate::swarm::failure_gist(&u.output), 200)) });
                            continue;
                        }
                        for n in rust_passed(&u.output) {
                            discarded.push(Discarded { name: n, reason: "passes on the base, so it does not test the change".into() });
                        }
                        let panics = u.output.matches("panicked at").count();
                        for n in &u.failing {
                            if u.flaky.contains(n) {
                                discarded.push(Discarded { name: n.clone(), reason: "flaky on the base".into() });
                            } else if u.output.contains(&format!("'{n}' panicked")) || (panics > 0 && u.failing.len() == 1) {
                                kept.push(Kept { name: n.clone(), file: f.path.clone() });
                            } else {
                                discarded.push(Discarded { name: n.clone(), reason: "fails on the base without a panic".into() });
                            }
                        }
                        if u.failing.is_empty() && u.counts.as_ref().is_some_and(|c| c.passed == 0) {
                            discarded.push(Discarded { name: f.path.clone(), reason: "no test ran".into() });
                        }
                    }
                }
            }
        }
    }
    (kept, discarded)
}

/// `state` with every `conftest.py` as in the untouched repository: a
/// conftest the change adds or edits could hook pytest (`pytest_pyfunc_call`,
/// `pytest_runtest_makereport`, ...) and report a kept test as passed without
/// running it. The kept tests failed on the base with the base's conftest
/// files, so they are graded with those too.
pub fn base_conftests(state: &WorkspaceState) -> WorkspaceState {
    let mut st = state.clone();
    for p in state.changed() {
        if p.rsplit('/').next() != Some("conftest.py") {
            continue;
        }
        st = match state.base.read(&p) {
            Ok(b) if state.base.files.contains_key(&p) => st.with_file(&p, b),
            _ => st.with_deleted(&p),
        };
    }
    st
}

/// Run every kept test against `candidate` in a build slot.
pub async fn gate(engine: &Engine, project: &Arc<Project>, candidate: &WorkspaceState, runner: &Runner, exam: &Exam) -> GateRun {
    let mut run = GateRun::default();
    if exam.kept.is_empty() {
        return run;
    }
    match runner.lang {
        Lang::Python => {
            let mut st = base_conftests(candidate);
            for f in exam.kept_files() {
                st = st.with_file(&f.path, f.content.clone());
            }
            for f in exam.kept_files() {
                let tests: Vec<&Kept> = exam.kept.iter().filter(|k| k.file == f.path).collect();
                let targets: Vec<String> = tests.iter().map(|k| format!("{}::{}", k.file, k.name)).collect();
                match run_pytest(engine, project, &st, runner, targets).await {
                    Err(e) => {
                        run.failures.extend(tests.iter().map(|k| format!("{}::{}", k.file, k.name)));
                        run.output.push_str(&format!("{}: could not run: {e:#}\n", f.path));
                    }
                    Ok(o) => {
                        let recs = parse_records(&o.output).unwrap_or_default();
                        let mut failed_here = false;
                        for k in &tests {
                            let ok = recs.iter().any(|r| r.when == "call" && r.outcome == "passed" && node_in(&r.id, &k.file) && node_name(&r.id) == Some(k.name.as_str()))
                                && !recs.iter().any(|r| r.outcome == "failed" && node_in(&r.id, &k.file) && (r.when == "collect" || node_name(&r.id) == Some(k.name.as_str())));
                            if !ok {
                                failed_here = true;
                                run.failures.push(format!("{}::{}", k.file, k.name));
                            }
                        }
                        if failed_here {
                            let text = if o.timed_out { format!("{}\n[timed out]", visible_output(&o.output)) } else { visible_output(&o.output) };
                            run.output.push_str(&tail(&text, 3000));
                            run.output.push('\n');
                        }
                    }
                }
            }
        }
        // One check per file, as in the keep rule.
        Lang::Rust => {
            for f in exam.kept_files() {
                let tests: Vec<&Kept> = exam.kept.iter().filter(|k| k.file == f.path).collect();
                let st = candidate.with_file(&f.path, f.content.clone());
                match engine.check(project, &st, &runner.profile, "proof", Priority::Blocking, false).await {
                    Err(e) => {
                        run.failures.extend(tests.iter().map(|k| format!("{}::{}", k.file, k.name)));
                        run.output.push_str(&format!("{}: could not run: {e:#}\n", f.path));
                    }
                    Ok(r) => {
                        let stem = file_stem(&f.path);
                        let u = r.units.iter().find(|u| unit_matches(&u.unit, &stem));
                        let passed = u.map(|u| rust_passed(&u.output)).unwrap_or_default();
                        let mut failed_here = false;
                        for k in &tests {
                            let ok = u.is_some_and(|u| u.counts.is_some() && !u.failing.contains(&k.name) && passed.contains(&k.name));
                            if !ok {
                                failed_here = true;
                                run.failures.push(format!("{}::{}", k.file, k.name));
                            }
                        }
                        if failed_here {
                            let out = u.map(|u| u.output.clone()).unwrap_or_else(|| "cargo found no test target for it".into());
                            run.output.push_str(&tail(&out, 3000));
                            run.output.push('\n');
                        }
                    }
                }
            }
        }
    }
    run
}

/// The message the worker gets when its change fails a kept proof test.
pub fn feedback(run: &GateRun) -> String {
    format!(
        "[throng] Your change passes the existing checks, but an independent acceptance test written from the goal fails on it: {}\n{}\n\
This test is not in your workspace and you cannot edit it. Fix the code so the behaviour the goal asks for holds, then run check. If you cannot make it pass, say so plainly.",
        run.failures.join(", "),
        tail(run.output.trim(), 3000)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(id: &str, when: &str, outcome: &str, exc: &str) -> Record {
        Record { id: id.into(), when: when.into(), outcome: outcome.into(), exc: exc.into(), msg: String::new(), raises: false }
    }

    #[test]
    fn python_commands() {
        assert_eq!(python_command("python -m pytest -q"), Some(vec!["python".to_string()]));
        assert_eq!(python_command("uv run pytest -q"), Some(vec!["uv".to_string(), "run".into(), "python".into()]));
        assert_eq!(python_command("poetry run pytest -q"), Some(vec!["poetry".to_string(), "run".into(), "python".into()]));
        assert_eq!(python_command(".venv/bin/python3 -m pytest"), Some(vec![".venv/bin/python3".to_string()]));
        assert_eq!(python_command("pytest"), Some(vec!["python".to_string()]));
        assert_eq!(python_command("npm test"), None);
        assert_eq!(python_command("python -m unittest"), None);
    }

    #[test]
    fn keep_rule_counts_only_assertions() {
        let f = "tests/test_throng_proof_0.py";
        let recs = vec![
            rec("tests/test_throng_proof_0.py::test_assert", "call", "failed", "AssertionError"),
            rec("tests/test_throng_proof_0.py::test_fail", "call", "failed", "Failed"),
            rec("tests/test_throng_proof_0.py::test_name", "call", "failed", "NameError"),
            rec("tests/test_throng_proof_0.py::test_attr", "call", "failed", "AttributeError"),
            rec("tests/test_throng_proof_0.py::test_pass", "call", "passed", ""),
            rec("tests/test_throng_proof_0.py::test_fixture", "setup", "failed", "RuntimeError"),
            rec("tests/test_throng_proof_0.py::test_xfail", "call", "skipped", "XFailed"),
        ];
        let (k, d) = keep_python(f, &recs);
        assert_eq!(k.iter().map(|k| k.name.as_str()).collect::<Vec<_>>(), vec!["test_assert", "test_fail"]);
        let reason = |n: &str| d.iter().find(|x| x.name == n).map(|x| x.reason.clone()).unwrap_or_default();
        assert!(reason("test_name").contains("NameError"), "{d:?}");
        assert!(reason("test_attr").contains("AttributeError"), "{d:?}");
        assert!(reason("test_pass").contains("passes on the base"), "{d:?}");
        assert!(reason("test_fixture").contains("fixture"), "{d:?}");
        assert!(reason("test_xfail").contains("skipped"), "{d:?}");
        // pytest.raises(X) that saw another exception is kept, unless that
        // exception says the test is broken.
        let mut wrong = rec("tests/test_throng_proof_0.py::test_wrong_exception", "call", "failed", "ServiceUnavailable");
        wrong.raises = true;
        let mut broken = rec("tests/test_throng_proof_0.py::test_broken_inside", "call", "failed", "NameError");
        broken.raises = true;
        let outside = rec("tests/test_throng_proof_0.py::test_error_outside", "call", "failed", "ServiceUnavailable");
        let (k, d) = keep_python(f, &[wrong, broken, outside]);
        assert_eq!(k.iter().map(|k| k.name.as_str()).collect::<Vec<_>>(), vec!["test_wrong_exception"], "{d:?}");
        assert_eq!(d.len(), 2, "{d:?}");
        // A collection error discards the whole file.
        let (k, d) = keep_python(f, &[rec("tests/test_throng_proof_0.py", "collect", "failed", "")]);
        assert!(k.is_empty());
        assert!(d[0].reason.contains("does not collect"), "{d:?}");
        // Node ids relative to a rootdir below the repository still match.
        let (k, _) = keep_python(f, &[rec("test_throng_proof_0.py::test_a", "call", "failed", "AssertionError")]);
        assert_eq!(k.len(), 1);
    }

    #[test]
    fn missing_pytest_import_is_added() {
        assert_eq!(repair_python("def test_a():\n    assert 1 == pytest.approx(1)\n"), "import pytest\ndef test_a():\n    assert 1 == pytest.approx(1)\n");
        let fut = "from __future__ import annotations\nimport math\n\ndef test_a():\n    with pytest.raises(ValueError):\n        math.sqrt(-1)\n";
        assert!(repair_python(fut).starts_with("from __future__ import annotations\nimport pytest\nimport math\n"), "{}", repair_python(fut));
        for ok in ["import pytest\ndef test_a():\n    pytest.fail('x')\n", "import os, pytest\nx = pytest.approx\n", "def test_a():\n    assert True\n"] {
            assert_eq!(repair_python(ok), ok);
        }
    }

    #[test]
    fn records_parse_from_the_marker_line() {
        let out = "F.\n1 failed in 0.1s\n\nTHRONG_PROOF_RECORDS [{\"id\": \"t.py::a\", \"when\": \"call\", \"outcome\": \"failed\", \"exc\": \"AssertionError\", \"msg\": \"x\"}]\n";
        let r = parse_records(out).unwrap();
        assert_eq!(r[0].exc, "AssertionError");
        assert!(parse_records("1 failed").is_none());
        assert!(!visible_output(out).contains(MARK));
    }

    #[test]
    fn replies_parse_into_planned_paths() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("README.md"), "x\n").unwrap();
        let base = WorkspaceState::new(throng_engine::tree::BaseTree::index(dir.path(), &throng_engine::tree::HashMemo::default()).unwrap());
        let paths = vec!["tests/test_throng_proof_0.py".to_string(), "tests/test_throng_proof_1.py".to_string()];
        let reply =
            "Here:\n<file path=\"tests/test_throng_proof_0.py\">\n```python\ndef test_a():\n    assert 1 == 2\n```\n</file>\n<file path=\"../evil.py\">\ndef test_b():\n    assert False\n</file>\n";
        let (files, d) = parse_reply(reply, Lang::Python, &base, &paths);
        assert!(d.is_empty(), "{d:?}");
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].path, "tests/test_throng_proof_0.py");
        assert_eq!(String::from_utf8_lossy(&files[0].content), "def test_a():\n    assert 1 == 2\n");
        assert_eq!(files[1].path, "tests/test_throng_proof_1.py", "an unsafe path falls back to the planned one");
        // Bare code fences work too; nothing at all is reported.
        let (files, _) = parse_reply("```python\ndef test_c():\n    assert 0\n```", Lang::Python, &base, &paths);
        assert_eq!(files.len(), 1);
        let (files, d) = parse_reply("I cannot write tests.", Lang::Python, &base, &paths);
        assert!(files.is_empty());
        assert_eq!(d[0].name, "examiner");
    }
}
