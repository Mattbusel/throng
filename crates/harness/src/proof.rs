//! The independent proof gate: acceptance tests written by a separate model
//! call (the examiner) from the goal alone, kept only when they fail on the
//! untouched repository by a real assertion, then run against the change.
//!
//! 1. **Examiner.** One model call in its own context. It sees the goal, the
//!    repository map of the BASE (signatures, `crate::repomap`) and the
//!    existing tests. It never sees the worker's diff or transcript. It writes
//!    K test files (default 2) from a per-runner template, chosen by
//!    [`crate::runner::runner_of`] of the check command: pytest; unittest
//!    (`python -m unittest`); Django's own runner (`tests/runtests.py`, test
//!    classes in a test app folder); sympy's runner (`bin/test`, plain test
//!    functions next to a package's tests); `cargo test` integration tests for
//!    Rust. (JS and Go: not yet.) For the unittest, Django and sympy runners
//!    the examiner sees one existing test file of the target package as a
//!    style example instead of every test.
//! 2. **Keep rule.** A test is kept if and only if it fails on the base by an
//!    assertion: in pytest the test's own call raised `AssertionError` or
//!    pytest's `Failed` (`pytest.fail`, `pytest.raises` that saw nothing);
//!    collection errors, import and syntax errors, fixture errors and any
//!    other exception type do not count. Under unittest and Django's runner
//!    the runner reports FAIL (an assertion, `self.fail`, `assertRaises` that
//!    saw nothing), never ERROR (any other exception). Under sympy's runner
//!    the traceback ends in `AssertionError`, or a `raises()` saw nothing
//!    (`Failed: DID NOT RAISE`). In Rust the test compiled, ran and panicked;
//!    a compile error does not count. The rule never looks at a candidate, so
//!    a candidate cannot talk a test out of the gate.
//! 3. **Gate.** Every kept test runs against the candidate in the engine's
//!    build slot (never in the user's working tree), with the untouched
//!    repository's runner configuration: its `conftest.py` files, Django's
//!    `tests/runtests.py` and settings module, sympy's `bin/test`. Each kept
//!    test must be reported as passed by name; any kept test failing, or not
//!    reported, means the change is not verified.
//!
//! Python proof runs use `python -B` and `PYTHONDONTWRITEBYTECODE=1`, so no
//! bytecode from one state can grade another.

use crate::llm::Message;
use crate::runner::{classify, runner_of, tally, RunnerKind, Status as TestStatus, TestResult};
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
    /// The test runner proof tests run under: Pytest, Unittest,
    /// DjangoRuntests or SympyBinTest for Python, Cargo for Rust.
    pub kind: RunnerKind,
    /// The check command the runner was chosen from (empty for Rust).
    pub command: String,
}

impl Runner {
    /// A pytest runner started by `python` (`["python"]`, `["uv", "run", "python"]`, ...).
    pub fn pytest(profile: &str, python: Vec<String>) -> Runner {
        let command = format!("{} -m pytest", python.join(" "));
        Runner { lang: Lang::Python, profile: profile.to_string(), python, kind: RunnerKind::Pytest, command }
    }

    /// The runner's own script, relative to the repository root: Django's
    /// `tests/runtests.py`, sympy's `bin/test`. None for other runners.
    pub fn script(&self) -> Option<String> {
        let (toks, cd) = run_segment(&self.command);
        let n = toks.iter().map(|t| norm_path(t)).find(|n| match self.kind {
            RunnerKind::DjangoRuntests => n.ends_with("runtests.py"),
            RunnerKind::SympyBinTest => n == "bin/test" || n.ends_with("/bin/test"),
            _ => false,
        })?;
        let abs = n.starts_with('/') || n.chars().nth(1) == Some(':');
        Some(match self.kind {
            RunnerKind::DjangoRuntests if abs || n.starts_with("../") => "tests/runtests.py".into(),
            RunnerKind::DjangoRuntests if !n.contains('/') => match cd.filter(|d| !d.is_empty() && !d.starts_with('/') && d.chars().nth(1) != Some(':') && !d.starts_with("..")) {
                Some(d) => format!("{d}/{n}"),
                None => n,
            },
            RunnerKind::SympyBinTest if abs || n.starts_with("../") => "bin/test".into(),
            _ => n,
        })
    }

    /// Django: the folder test labels are relative to (the runner script's
    /// folder, with a trailing `/`).
    fn tests_root(&self) -> String {
        let s = self.script().unwrap_or_else(|| "tests/runtests.py".into());
        match s.rfind('/') {
            Some(i) => s[..=i].to_string(),
            None => String::new(),
        }
    }

    /// `python -m unittest discover`: the start folder ("" for the root) and
    /// the top-level folder, when the check discovers tests rather than
    /// naming them. None for explicit test names or another runner.
    fn discover(&self) -> Option<(String, Option<String>)> {
        if self.kind != RunnerKind::Unittest {
            return None;
        }
        let (toks, _) = run_segment(&self.command);
        let i = toks.iter().position(|t| t == "unittest")?;
        let rest = &toks[i + 1..];
        let words: Vec<&str> = positional(rest);
        if !words.is_empty() && words[0] != "discover" {
            return None;
        }
        let start = flag_value(rest, &["-s", "--start-directory"]).or_else(|| words.get(1).map(|s| s.to_string())).unwrap_or_else(|| ".".into());
        let top = flag_value(rest, &["-t", "--top-level-directory"]).or_else(|| words.get(3).map(|s| s.to_string()));
        let dir = |d: &str| {
            let n = norm_path(d);
            let n = n.trim_end_matches('/');
            if n.is_empty() || n == "." {
                String::new()
            } else {
                format!("{n}/")
            }
        };
        Some((dir(&start), top.map(|t| dir(&t))))
    }
}

/// A path token with forward slashes and no leading `./`.
fn norm_path(t: &str) -> String {
    let s = t.replace('\\', "/");
    let mut s = s.as_str();
    while let Some(r) = s.strip_prefix("./") {
        s = r;
    }
    s.to_string()
}

fn env_assignment(t: &str) -> bool {
    t.split_once('=').is_some_and(|(k, _)| !k.is_empty() && !k.starts_with(|c: char| c.is_ascii_digit()) && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
}

/// `python`, `python3.12`, `pythonw`, `py`, `pypy3`, or a path to one.
fn python_token(t: &str) -> bool {
    let n = norm_path(t);
    let b = n.rsplit('/').next().unwrap_or(&n).to_ascii_lowercase();
    let b = b.strip_suffix(".exe").unwrap_or(&b);
    (b.starts_with("python") && b[6..].chars().all(|c| c.is_ascii_digit() || c == '.' || c == 'w')) || b == "py" || b.starts_with("pypy")
}

/// 1 when `toks[i]` is the Windows launcher `py` and the next token picks
/// its Python (`py -3`, `py -3.12`, `py -V:3.12`), which the proof tests must
/// run under too; else 0.
fn launcher_version(toks: &[String], i: usize) -> usize {
    let n = norm_path(&toks[i]);
    let b = n.rsplit('/').next().unwrap_or(&n).to_ascii_lowercase();
    let is_py = b == "py" || b == "py.exe";
    let version = toks.get(i + 1).is_some_and(|v| v.starts_with("-V:") || (v.starts_with('-') && v[1..].starts_with(|c: char| c.is_ascii_digit())));
    usize::from(is_py && version)
}

/// The tokens of the shell segment that runs the tests (quotes and leading
/// `NAME=value` assignments removed), and the folder an earlier `cd` moved to.
fn run_segment(cmd: &str) -> (Vec<String>, Option<String>) {
    let mut cd: Option<String> = None;
    let mut last: Vec<String> = vec![];
    for seg in cmd.split(['&', '|', ';']) {
        let toks: Vec<String> = seg.split_whitespace().map(|t| t.trim_matches(|c| c == '"' || c == '\'').to_string()).skip_while(|t| env_assignment(t)).collect();
        if toks.is_empty() {
            continue;
        }
        if toks[0] == "cd" {
            cd = toks.get(1).map(|d| norm_path(d).trim_end_matches('/').to_string());
            continue;
        }
        let with_cd = match &cd {
            Some(d) => format!("cd {d} && {seg}"),
            None => seg.to_string(),
        };
        if runner_of(&with_cd) != RunnerKind::Other {
            return (toks, cd);
        }
        last = toks;
    }
    (last, cd)
}

/// Arguments that are not flags or flag values (`-v`, `-s dir`, `--x=y`).
fn positional(args: &[String]) -> Vec<&str> {
    let mut out = vec![];
    let mut skip = false;
    for a in args {
        if skip {
            skip = false;
            continue;
        }
        if a.starts_with('-') {
            skip = matches!(a.as_str(), "-s" | "-t" | "-p" | "-k" | "--start-directory" | "--top-level-directory" | "--pattern");
            continue;
        }
        out.push(a.as_str());
    }
    out
}

/// The value of `--name value` or `--name=value`.
fn flag_value(args: &[String], names: &[&str]) -> Option<String> {
    for (i, a) in args.iter().enumerate() {
        for n in names {
            if a == n {
                return args.get(i + 1).cloned();
            }
            if let Some(v) = a.strip_prefix(&format!("{n}=")) {
                return Some(v.to_string());
            }
        }
    }
    None
}

/// The interpreter that runs a unittest, Django or sympy check: the tokens
/// up to the Python executable (`python`, `uv run python`,
/// `C:/envs/t/Scripts/python.exe`), or `python` after any wrapper when the
/// command starts the script directly (`./tests/runtests.py`, `bin/test`).
fn interpreter(cmd: &str) -> Option<Vec<String>> {
    let (toks, _) = run_segment(cmd);
    for (i, t) in toks.iter().enumerate() {
        if python_token(t) {
            return Some(toks[..=i + launcher_version(&toks, i)].to_vec());
        }
        let n = norm_path(t);
        if t == "-m" || n.ends_with("runtests.py") || n == "bin/test" || n.ends_with("/bin/test") {
            let mut v = toks[..i].to_vec();
            v.push("python".into());
            return Some(v);
        }
    }
    None
}

/// The proof runner for a project: from its main check
/// (`Project::default_profile`, None when it has none). Python when that
/// check runs pytest, unittest, Django's `tests/runtests.py` or sympy's
/// `bin/test`; Rust when it is a cargo project checked with `cargo test`.
/// Other languages (JS, Go, ...) have no proof template yet: None.
pub fn runner(project: &Project) -> Option<Runner> {
    if !project.has_main_check() {
        return None;
    }
    runner_for_profile(project, project.default_profile())
}

/// The proof runner for one of the project's check profiles (the check a
/// hand-back actually ran).
pub fn runner_for_profile(project: &Project, name: &str) -> Option<Runner> {
    let profile = project.profile(name)?;
    if project.kind == ProjectKind::Rust && profile.rust_test {
        return Some(Runner { lang: Lang::Rust, profile: profile.name.clone(), python: vec![], kind: RunnerKind::Cargo, command: String::new() });
    }
    let cmd = std::iter::once(profile.program.as_str()).chain(profile.args.iter().map(String::as_str)).collect::<Vec<_>>().join(" ");
    runner_for_command(&cmd, &profile.name).or_else(|| wrapped_pytest(&cmd, &profile.name))
}

/// A configured pytest check behind a wrapper [`runner_of`] does not know
/// (`xvfb-run -a pytest`): the pytest runner such a check had before runner
/// kinds existed, so configured checks keep their proof gate.
fn wrapped_pytest(cmd: &str, profile: &str) -> Option<Runner> {
    if runner_of(cmd) != RunnerKind::Other {
        return None;
    }
    let python = python_command(cmd)?;
    Some(Runner { lang: Lang::Python, profile: profile.to_string(), python, kind: RunnerKind::Pytest, command: cmd.trim().to_string() })
}

/// The proof runner for a test command line (a configured check, or a test
/// command an agent ran that the engine replays as the check). None when
/// the command starts no runner the proof gate has a template for.
pub fn runner_for_command(cmd: &str, profile: &str) -> Option<Runner> {
    let kind = runner_of(cmd);
    let python = match kind {
        RunnerKind::Pytest => python_command(cmd)?,
        RunnerKind::Unittest | RunnerKind::DjangoRuntests | RunnerKind::SympyBinTest => interpreter(cmd)?,
        _ => return None,
    };
    let r = Runner { lang: Lang::Python, profile: profile.to_string(), python, kind, command: cmd.trim().to_string() };
    // Django's template is for its own runner, `tests/runtests.py` with test
    // apps beside it; `manage.py test`, `python -m django test` and a
    // project's root `runtests.py` lay tests out differently: no template yet.
    let ok = match kind {
        RunnerKind::DjangoRuntests => r.script().is_some_and(|s| s == "tests/runtests.py" || s.ends_with("/tests/runtests.py")),
        RunnerKind::SympyBinTest => r.script().is_some(),
        _ => true,
    };
    ok.then_some(r)
}

/// The profile name of a runner taken from the agent's replayed test
/// commands ([`runner_for_replay`]). No project profile has this name, and
/// nothing looks it up: Python proof tests run as commands ([`runner_argv`],
/// `run_pytest`), and only Rust runners, which come from a project's own
/// cargo profile, run through the engine's check.
pub const REPLAY_PROFILE: &str = "agent_replay";

/// The proof runner for a check made of the agent's replayed test commands
/// (no configured check, and no detected one that could run): the first
/// command the gate has a template for (pytest, unittest, Django's
/// `tests/runtests.py`, sympy's `bin/test`). The runner keeps the command's
/// interpreter and runner configuration (the runner script, Django's
/// `--settings`, unittest's discovery folders) and drops its test selection
/// (labels, `-k`, `-p` patterns, `--parallel`): proof tests run with the
/// runner's narrowest selection of the proof file ([`runner_argv`]). Named
/// unittest labels stay in the command only to mark it as a named run, which
/// [`runner_argv`] runs by the proof module's own dotted name.
/// None when no command has a template (`cargo test`, `npm test`, `go test`,
/// `manage.py test`), and for a pytest, unittest or sympy command that runs
/// from a subfolder (`cd sub && ...`): proof paths are relative to the
/// repository root.
pub fn runner_for_replay<'a>(commands: impl IntoIterator<Item = &'a str>) -> Option<Runner> {
    commands.into_iter().find_map(replay_runner)
}

fn replay_runner(cmd: &str) -> Option<Runner> {
    let r = runner_for_command(cmd, REPLAY_PROFILE)?;
    let (toks, cd) = run_segment(cmd);
    // The test segment's interpreter: never a `cd dir &&` or `NAME=value` before it.
    let python = match r.kind {
        RunnerKind::Pytest => python_command(&toks.join(" "))?,
        _ => r.python.clone(),
    };
    let py = python.join(" ");
    let dir = |d: &str| if d.is_empty() { ".".to_string() } else { d.trim_end_matches('/').to_string() };
    let canonical = match r.kind {
        // `script()` already resolves `cd tests && python runtests.py`; an
        // interpreter path relative to that folder moves to the root too.
        RunnerKind::DjangoRuntests => {
            let script = r.script()?;
            let py = match (cd.as_deref().filter(|d| !d.is_empty() && *d != "."), python.split_last()) {
                (Some(d), Some((exe, wrap))) => wrap.iter().cloned().chain([rebase(d, exe)]).collect::<Vec<_>>().join(" "),
                _ => py,
            };
            match flag_value(&toks, &["--settings"]) {
                Some(s) => format!("{py} {script} --settings={s}"),
                None => format!("{py} {script}"),
            }
        }
        _ if cd.as_deref().is_some_and(|d| !d.is_empty() && d != ".") => return None,
        RunnerKind::SympyBinTest => format!("{py} {}", r.script()?),
        RunnerKind::Unittest => match r.discover() {
            Some((start, top)) => match top {
                Some(t) => format!("{py} -m unittest discover -s {} -t {}", dir(&start), dir(&t)),
                None => format!("{py} -m unittest discover -s {}", dir(&start)),
            },
            // Named tests (`python -m unittest tests.test_calc`): the proof
            // module runs by its own dotted name, never the agent's labels.
            None => toks.join(" "),
        },
        RunnerKind::Pytest => format!("{py} -m pytest"),
        _ => return None,
    };
    runner_for_command(&canonical, REPLAY_PROFILE).filter(|c| c.kind == r.kind && c.lang == Lang::Python)
}

/// A replayed command that starts a runner the gate has a template for
/// (pytest, unittest, sympy's `bin/test`) from a subfolder (`cd sub &&
/// python -m pytest`), which [`runner_for_replay`] skips: proof paths are
/// relative to the repository root.
pub fn replay_in_subfolder(cmd: &str) -> bool {
    runner_for_command(cmd, REPLAY_PROFILE).is_some() && replay_runner(cmd).is_none() && run_segment(cmd).1.is_some_and(|d| !d.is_empty() && d != ".")
}

/// `path`, relative to the folder `dir`, as a path relative to the
/// repository root: `../venv/bin/python` under `tests` is `venv/bin/python`.
/// A bare name (found on PATH) and an absolute path stay as they are.
fn rebase(dir: &str, path: &str) -> String {
    let p = path.replace('\\', "/");
    if !p.contains('/') || p.starts_with('/') || p.starts_with('~') || p.chars().nth(1) == Some(':') {
        return path.to_string();
    }
    let mut out: Vec<&str> = dir.split('/').filter(|s| !s.is_empty() && *s != ".").collect();
    for seg in p.split('/') {
        match seg {
            "" | "." => {}
            ".." if out.last().is_some_and(|l| *l != "..") => {
                out.pop();
            }
            s => out.push(s),
        }
    }
    out.join("/")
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
            let toks: Vec<String> = toks.iter().map(|s| s.to_string()).collect();
            return Some(toks[..=i + launcher_version(&toks, i)].to_vec());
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

/// Django: the test app folders under `root` (`tests/aggregation/`, ...)
/// that hold a test module (`tests.py`, `test_*.py`), with how many.
fn django_apps(state: &WorkspaceState, root: &str) -> Vec<(String, usize)> {
    let mut apps: std::collections::BTreeMap<String, usize> = Default::default();
    for (p, _) in state.files() {
        let Some(rest) = p.strip_prefix(root) else { continue };
        let Some((app, file)) = rest.split_once('/') else { continue };
        if file.contains('/') || !file.ends_with(".py") || !file.starts_with("test") || is_proof_name(file) || app.starts_with(['.', '_']) {
            continue;
        }
        *apps.entry(format!("{root}{app}/")).or_default() += 1;
    }
    apps.into_iter().collect()
}

/// sympy-style layouts: every `<package>/tests/` folder holding `test_*.py`
/// modules, with how many.
fn package_test_dirs(state: &WorkspaceState) -> Vec<(String, usize)> {
    let mut dirs: std::collections::BTreeMap<String, usize> = Default::default();
    for (p, _) in state.files() {
        let Some(i) = p.rfind('/') else { continue };
        let (dir, name) = (&p[..=i], &p[i + 1..]);
        if !(dir.ends_with("/tests/") || dir == "tests/") || !name.starts_with("test_") || !name.ends_with(".py") || is_proof_name(name) {
            continue;
        }
        if dir.split('/').any(|s| matches!(s, "bin" | "doc" | "docs" | "release" | "build" | ".git")) {
            continue;
        }
        *dirs.entry(dir.to_string()).or_default() += 1;
    }
    dirs.into_iter().collect()
}

/// Lowercase words (3+ letters or digits) of a goal.
fn goal_words(goal: &str) -> BTreeSet<String> {
    goal.to_ascii_lowercase().split(|c: char| !c.is_ascii_alphanumeric()).filter(|w| w.len() >= 3).map(str::to_string).collect()
}

fn common_prefix(a: &str, b: &str) -> usize {
    a.bytes().zip(b.bytes()).take_while(|(x, y)| x == y).count()
}

/// How well one folder or file name matches the goal's words: each part of
/// the name (`model_fields` -> `model`, `fields`) scores 4 for a goal word
/// and 3 for a shared stem (`aggregation`/`aggregates`, `matrices`/`matrix`),
/// averaged over the parts, so a name the goal covers whole beats one it
/// half covers.
fn name_score(name: &str, words: &BTreeSet<String>) -> usize {
    let name = name.to_ascii_lowercase();
    let parts: Vec<&str> = name.split(|c: char| !c.is_ascii_alphanumeric()).filter(|p| !p.is_empty()).collect();
    if parts.is_empty() {
        return 0;
    }
    let part = |p: &str| {
        if words.contains(p) {
            4
        } else if words.iter().any(|w| {
            let c = common_prefix(w, p);
            c >= 5 && c + 3 >= w.len().min(p.len())
        }) {
            3
        } else {
            0
        }
    };
    12 * parts.iter().map(|p| part(p)).sum::<usize>() / parts.len()
}

/// The candidate folder the goal is most about; ties go to the folder with
/// more tests. Path parts every candidate shares (`sympy`, `tests`) say nothing.
fn pick_dir(goal: &str, dirs: &[(String, usize)]) -> Option<String> {
    let words = goal_words(goal);
    let segs = |d: &str| d.trim_end_matches('/').split('/').map(str::to_string).collect::<Vec<_>>();
    let shared: BTreeSet<String> = match dirs.first() {
        Some((d, _)) => segs(d).into_iter().filter(|s| dirs.len() > 1 && dirs.iter().all(|(o, _)| segs(o).contains(s))).collect(),
        None => return None,
    };
    let score = |d: &str| segs(d).iter().filter(|s| !shared.contains(*s) && !matches!(s.as_str(), "tests" | "test" | "testing")).map(|s| name_score(s, &words)).sum::<usize>();
    dirs.iter().max_by(|a, b| score(&a.0).cmp(&score(&b.0)).then(a.1.cmp(&b.1)).then(b.0.cmp(&a.0))).map(|(d, _)| d.clone())
}

/// The folder new proof tests go in for `runner`, given the goal.
fn proof_dir(runner: &Runner, state: &WorkspaceState, goal: &str) -> String {
    match (runner.lang, runner.kind) {
        (Lang::Rust, _) => {
            let crates = rust_crates(state);
            if crates.iter().any(|(d, _)| d.is_empty()) || crates.is_empty() {
                "tests/".into()
            } else {
                format!("{}tests/", crates[0].0)
            }
        }
        (_, RunnerKind::DjangoRuntests) => {
            let root = runner.tests_root();
            pick_dir(goal, &django_apps(state, &root)).unwrap_or(root)
        }
        (_, RunnerKind::SympyBinTest) => pick_dir(goal, &package_test_dirs(state)).unwrap_or_else(|| python_test_dir(state)),
        (_, RunnerKind::Unittest) => match runner.discover() {
            Some((start, _)) if !start.is_empty() => start,
            _ => python_test_dir(state),
        },
        _ => python_test_dir(state),
    }
}

/// `k` free proof test paths for `runner` in `state`. Django and sympy
/// tests go in the test folder of the package the goal is most about.
pub fn proof_paths(runner: &Runner, state: &WorkspaceState, goal: &str, k: usize) -> Vec<String> {
    let dir = proof_dir(runner, state, goal);
    let mut out = vec![];
    let mut n = 0usize;
    while out.len() < k {
        let p = match runner.lang {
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

/// One existing test file in `dir` (the target package) as a style
/// example: the one whose name shares most with the goal, else the first.
/// Falls back to any existing Python test.
fn style_example(base: &WorkspaceState, dir: &str, goal: &str) -> Option<String> {
    let words = goal_words(goal);
    let mut in_dir: Vec<String> =
        base.files().into_iter().map(|(p, _)| p).filter(|p| p.strip_prefix(dir).is_some_and(|n| !n.contains('/') && n.starts_with("test") && n.ends_with(".py") && !is_proof_name(n))).collect();
    in_dir.sort();
    let stem_score = |p: &str| {
        let s = file_stem(p);
        let s = s.trim_start_matches("test_").trim_start_matches("tests");
        if s.is_empty() {
            0
        } else {
            name_score(s, &words)
        }
    };
    let best = in_dir.iter().max_by(|a, b| stem_score(a).cmp(&stem_score(b)).then(b.cmp(a))).cloned();
    best.or_else(|| existing_tests(Lang::Python, base).into_iter().find(|p| !p.ends_with("conftest.py")))
}

/// sympy's `raises` helper module (`sympy.testing.pytest`, or the older
/// `sympy.utilities.pytest`; any `<pkg>/testing/pytest.py`).
fn raises_helper(base: &WorkspaceState) -> Option<String> {
    let files: Vec<String> = base.files().into_iter().map(|(p, _)| p).collect();
    ["/testing/pytest.py", "/utilities/pytest.py"]
        .iter()
        .find_map(|suffix| files.iter().filter(|p| p.ends_with(suffix) && !p.contains("/tests/")).min_by_key(|p| p.len()))
        .map(|p| p.trim_end_matches(".py").replace('/', "."))
}

/// The examiner's request: the goal, the base's repository map and its
/// existing tests (for unittest, Django and sympy runners: one test file of
/// the target package as a style example). Nothing from the worker.
pub fn examiner_messages(goal: &str, runner: &Runner, base: &WorkspaceState, paths: &[String]) -> Vec<Message> {
    let lang = runner.lang;
    let k = paths.len();
    let system = format!(
        "{EXAMINER_ROLE}. You write acceptance tests for a change that someone else will make to a repository. You never see their change. \
Your tests decide whether that change is accepted, so they check exactly what the goal asks for and nothing more. You do not write or fix the code."
    );
    let map = crate::session::context::repo_map_text(base, goal, 1800);
    let mut tests_text = String::new();
    let unittest_family = lang == Lang::Python && matches!(runner.kind, RunnerKind::Unittest | RunnerKind::DjangoRuntests | RunnerKind::SympyBinTest);
    let tests_heading = if unittest_family { "An existing test file from the same package, as a style example" } else { "The repository's existing tests" };
    if unittest_family {
        let dir = paths[0].rfind('/').map(|i| &paths[0][..=i]).unwrap_or("");
        if let Some(p) = style_example(base, dir, goal) {
            let body = base.read(&p).map(|b| String::from_utf8_lossy(&b).to_string()).unwrap_or_default();
            tests_text.push_str(&format!("--- {p}\n{}\n", clip(&body, 6_000)));
        }
    } else {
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
    }
    if tests_text.is_empty() {
        tests_text.push_str("(none)\n");
    }
    const UNITTEST_FAIL: &str = "- A test fails on the current code only through a `self.assert...` method, an `assertRaises` that sees no exception, `self.fail`, or `assert`. \
Any other exception (a missing name, an import error, a wrong call) makes the test an error, and an erroring test counts for nothing.\n\
- When the goal says a command should stop or exit, calling it in the test raises `SystemExit`: expect that with `self.assertRaises(SystemExit)` instead of letting it end the test.";
    let (framework, rules) = match (lang, runner.kind) {
        (Lang::Python, RunnerKind::Unittest) => (
            "Python unittest".to_string(),
            format!(
                "- Python unittest: one `unittest.TestCase` class per file, with test methods named test_<what it checks>. Import the code the way the example does. Do not import pytest.\n\
{UNITTEST_FAIL}\n\
- For a speed goal, run the workload in a child process (`subprocess.run([sys.executable, \"-c\", ...], timeout=...)`), catch `subprocess.TimeoutExpired` and call `self.fail` on it."
            ),
        ),
        (Lang::Python, RunnerKind::DjangoRuntests) => {
            let script = runner.script().unwrap_or_else(|| "tests/runtests.py".into());
            let root = runner.tests_root();
            (
                format!("Django's test runner (`{script}`)"),
                format!(
                    "- One test class per file, subclassing the base class the example uses: `django.test.SimpleTestCase` when the test needs no database, `django.test.TestCase` when it does \
(`unittest.TestCase` if that is what the example uses). Test methods are named test_<what it checks>. Do not import pytest.\n\
- Each file goes in a test app folder under `{root}`, next to the example. Import that app's models with a relative import (`from .models import ...`) and the code under test the way the example does. \
To test another app, use its existing folder instead: `{root}<app>/test_throng_proof_<n>.py`.\n\
{UNITTEST_FAIL}"
                ),
            )
        }
        (Lang::Python, RunnerKind::SympyBinTest) => {
            let script = runner.script().unwrap_or_else(|| "bin/test".into());
            let helper = raises_helper(base).map(|h| format!("`{h}`")).unwrap_or_else(|| "the module the example imports it from".into());
            (
                format!("sympy's test runner (`{script}`)"),
                format!(
                    "- Plain module-level functions named test_<what it checks>: no classes, no pytest import. Check results with `assert`. \
For an exception the goal requires, use `raises` from {helper}: `raises(ValueError, lambda: f(x))` or `with raises(ValueError): ...`.\n\
- A test fails on the current code only through `assert` or a `raises(...)` that sees no exception. Any other exception (a missing name, an import error, a wrong call) makes the test an error, and an erroring test counts for nothing.\n\
- When the goal says a command should stop or exit, calling it in the test raises `SystemExit`: expect that with `raises(SystemExit)` instead of letting it end the test.\n\
- Each file goes in the tests/ folder of the package the goal is about, next to the example. To test another package, use its existing tests/ folder instead (same file name)."
                ),
            )
        }
        (Lang::Python, _) => (
            "pytest".to_string(),
            "- Python: one test function per file, named test_<what it checks>. Import the code the way the existing tests do.\n\
- A test fails on the current code only through `assert`, `pytest.raises` that does not see the required exception, or `pytest.fail`.\n\
- When the goal says a command should stop or exit, calling it in the test raises `SystemExit`: expect that with `pytest.raises(SystemExit)` instead of letting it end the test.\n\
- For a speed goal, run the workload in a child process (`subprocess.run([sys.executable, \"-c\", ...], timeout=...)`), catch `subprocess.TimeoutExpired` and `pytest.fail` on it."
                .to_string(),
        ),
        (Lang::Rust, _) => {
            let crates = rust_crates(base);
            let names = if crates.is_empty() {
                "the crate".to_string()
            } else {
                crates.iter().map(|(d, n)| format!("`{n}` (folder `{}`)", if d.is_empty() { "." } else { d.trim_end_matches('/') })).collect::<Vec<_>>().join(", ")
            };
            (
                "Rust integration tests run by `cargo test`".to_string(),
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
{tests_heading}:\n{tests_text}\n\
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

/// Add `line` after any `from __future__` lines when `body` uses `uses`
/// but no line imports it (`imports` says whether a line does).
fn add_import(body: &str, uses: &str, imports: impl Fn(&str) -> bool, line: &str) -> String {
    if !body.contains(uses) || body.lines().any(|l| imports(l.trim_start())) {
        return body.to_string();
    }
    let lines: Vec<&str> = body.split_inclusive('\n').collect();
    let at = lines.iter().rposition(|l| l.trim_start().starts_with("from __future__")).map(|i| i + 1).unwrap_or(0);
    let mut out = String::with_capacity(body.len() + line.len() + 1);
    for l in &lines[..at] {
        out.push_str(l);
    }
    out.push_str(line);
    out.push('\n');
    for l in &lines[at..] {
        out.push_str(l);
    }
    out
}

/// The same repair for the other templates: a unittest file that uses
/// `unittest.` without importing it, a sympy-style file that calls
/// `raises(` without importing the helper.
pub fn repair_for(runner: &Runner, body: &str, base: &WorkspaceState) -> String {
    match (runner.lang, runner.kind) {
        (Lang::Python, RunnerKind::Pytest) => repair_python(body),
        (Lang::Python, RunnerKind::Unittest | RunnerKind::DjangoRuntests) => add_import(
            body,
            "unittest.",
            |t| t.starts_with("import unittest") || (t.starts_with("import ") && t.split(|c: char| c == ',' || c.is_whitespace()).any(|w| w == "unittest")),
            "import unittest",
        ),
        (Lang::Python, RunnerKind::SympyBinTest) => match raises_helper(base) {
            Some(h) => add_import(body, "raises(", |t| (t.starts_with("from ") || t.starts_with("import ")) && t.contains("raises") || t.starts_with("def raises"), &format!("from {h} import raises")),
            None => body.to_string(),
        },
        _ => body.to_string(),
    }
}

/// Folders a proof test may go in, when the runner restricts them: a
/// Django test app folder, a sympy package's tests/ folder.
fn allowed_dirs(runner: &Runner, base: &WorkspaceState) -> Option<Vec<String>> {
    match (runner.lang, runner.kind) {
        (Lang::Python, RunnerKind::DjangoRuntests) => Some(django_apps(base, &runner.tests_root()).into_iter().map(|(d, _)| d).collect()),
        (Lang::Python, RunnerKind::SympyBinTest) => Some(package_test_dirs(base).into_iter().map(|(d, _)| d).collect()),
        _ => None,
    }
}

/// May the examiner put a proof test at `path`? Only proof-named files in a
/// test folder, never an existing file, never outside the repository.
fn path_ok(lang: Lang, path: &str, base: &WorkspaceState, crates: &[(String, String)], dirs: Option<&[String]>) -> bool {
    if path.contains("..") || path.starts_with('/') || path.contains('\\') || path.contains(':') || base.exists(path) {
        return false;
    }
    let name = path.rsplit('/').next().unwrap_or(path);
    let dir = &path[..path.len() - name.len()];
    let num = |rest: &str, ext: &str| rest.strip_suffix(ext).is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()));
    match lang {
        Lang::Python => name.strip_prefix("test_throng_proof_").is_some_and(|r| num(r, ".py")) && dirs.is_none_or(|ds| ds.iter().any(|d| d == dir)),
        Lang::Rust => name.strip_prefix("throng_proof_").is_some_and(|r| num(r, ".rs")) && crates.iter().any(|(d, _)| format!("{d}tests/") == dir),
    }
}

/// The test files in the examiner's reply. File i goes to `paths[i]` unless
/// the examiner chose another valid proof path (a Rust workspace member,
/// another Django test app, another sympy package's tests).
pub fn parse_reply(text: &str, runner: &Runner, base: &WorkspaceState, paths: &[String]) -> (Vec<TestFile>, Vec<Discarded>) {
    let lang = runner.lang;
    let crates = if lang == Lang::Rust { rust_crates(base) } else { vec![] };
    let dirs = allowed_dirs(runner, base);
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
            Some(a) if path_ok(lang, &a, base, &crates, dirs.as_deref()) && !used.contains(&a) && !stems.contains(&stem(&a)) => a,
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
        let body = repair_for(runner, &body, base);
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

/// The command that runs one proof file under a unittest, Django or sympy
/// runner, with the narrowest selection that runner has. `tests` (short
/// names, `Case.test_a`) narrows the run to those tests where the runner
/// takes test labels; empty runs the whole file.
/// - Django: `python -B tests/runtests.py --parallel 1 -v 2 [--settings X] <app>.test_throng_proof_<n>[.Case.test_a ...]`
/// - sympy: `python -B bin/test -v <path>`
/// - unittest: `python -B -m unittest -v <dotted module>[.Case.test_a ...]`, or for a
///   check that discovers, `python -B -m unittest discover -v -s <start> [-t <top>] -p <file name>`
pub fn runner_argv(runner: &Runner, file: &str, tests: &[String]) -> Vec<String> {
    let mut argv = runner.python.clone();
    argv.push("-B".into());
    let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<String>>();
    match runner.kind {
        RunnerKind::DjangoRuntests => {
            argv.push(runner.script().unwrap_or_else(|| "tests/runtests.py".into()));
            argv.extend(s(&["--parallel", "1", "-v", "2"]));
            let (toks, _) = run_segment(&runner.command);
            if let Some(settings) = flag_value(&toks, &["--settings"]) {
                argv.extend(["--settings".to_string(), settings]);
            }
            let root = runner.tests_root();
            let rel = file.strip_prefix(root.as_str()).unwrap_or(file);
            argv.extend(labels(&rel.trim_end_matches(".py").replace('/', "."), tests));
        }
        RunnerKind::SympyBinTest => {
            argv.push(runner.script().unwrap_or_else(|| "bin/test".into()));
            argv.push("-v".into());
            argv.push(file.to_string());
        }
        _ => match runner.discover() {
            Some((start, top)) => {
                argv.extend(s(&["-m", "unittest", "discover", "-v", "-s"]));
                argv.push(if start.is_empty() { ".".into() } else { start.trim_end_matches('/').to_string() });
                if let Some(t) = top {
                    argv.push("-t".into());
                    argv.push(if t.is_empty() { ".".into() } else { t.trim_end_matches('/').to_string() });
                }
                argv.push("-p".into());
                argv.push(file.rsplit('/').next().unwrap_or(file).to_string());
            }
            None => {
                argv.extend(s(&["-m", "unittest", "-v"]));
                argv.extend(labels(&file.trim_end_matches(".py").replace('/', "."), tests));
            }
        },
    }
    argv
}

/// The environment of a proof run: no bytecode, unbuffered output, and for
/// Django's runner the build slot's root first on `PYTHONPATH`, so the slot's
/// own `django` is imported, not a copy installed from the user's checkout
/// (Django's `tests/runtests.py` does not put the repository on the path).
pub fn runner_env(runner: &Runner) -> Vec<(String, String)> {
    let mut env = vec![("PYTHONDONTWRITEBYTECODE".to_string(), "1".to_string()), ("PYTHONUNBUFFERED".to_string(), "1".to_string())];
    if runner.kind == RunnerKind::DjangoRuntests {
        let sep = if cfg!(windows) { ";" } else { ":" };
        let pp = match std::env::var("PYTHONPATH") {
            Ok(v) if !v.trim().is_empty() => format!(".{sep}{v}"),
            _ => ".".to_string(),
        };
        env.push(("PYTHONPATH".to_string(), pp));
    }
    env
}

/// `module` alone, or `module.Case.test_a` for each test.
fn labels(module: &str, tests: &[String]) -> Vec<String> {
    if tests.is_empty() {
        vec![module.to_string()]
    } else {
        tests.iter().map(|t| format!("{module}.{t}")).collect()
    }
}

async fn run_runner(engine: &Engine, project: &Arc<Project>, state: &WorkspaceState, runner: &Runner, file: &str, tests: &[String]) -> anyhow::Result<throng_engine::CommandOutput> {
    engine.run_command_with(project, state, "proof", runner_argv(runner, file, tests), runner_env(runner), true, RUN_TIMEOUT, false).await
}

/// Results a verbose report shows that [`classify`] may miss: a unittest
/// test whose `ok` comes on a later line than its name (it printed
/// something, or a warning was written in between); sympy's `-v` lines
/// (`test_a ok`, `test_b F` under a `path.py[n]` line) and its traceback
/// sections, whose `_ path.py:test_x _` header has as little as one
/// underscore on each side when the name is long.
fn verbose_results(kind: RunnerKind, output: &str) -> Vec<TestResult> {
    let mut out: Vec<TestResult> = vec![];
    let mut set = |name: String, status: TestStatus| match out.iter_mut().find(|r| r.name == name) {
        Some(r) => r.status = status,
        None => out.push(TestResult { name, status }),
    };
    match kind {
        RunnerKind::SympyBinTest => {
            let lines: Vec<&str> = output.lines().map(str::trim_end).collect();
            let mut file: Option<String> = None;
            let mut seen: Vec<String> = vec![];
            let mut i = 0;
            while i < lines.len() {
                let l = lines[i];
                i += 1;
                if let Some(idx) = l.find(".py[") {
                    if !l.starts_with([' ', '_']) && l[idx + 4..].starts_with(|c: char| c.is_ascii_digit()) {
                        file = Some(norm_path(&l[..idx + 3]));
                        continue;
                    }
                }
                let t = l.trim();
                let inner = t.trim_matches('_');
                if t.starts_with('_') && t.ends_with('_') && inner.starts_with(' ') && inner.ends_with(' ') {
                    let inner = inner.trim();
                    {
                        if !inner.is_empty() && !inner.contains(' ') && inner.contains(".py") {
                            let name = match inner.split_once(".py:") {
                                Some((p, f)) => format!("{}.py::{f}", norm_path(p)),
                                None => norm_path(inner),
                            };
                            // The section's last unindented line names the exception.
                            let mut last = "";
                            while i < lines.len() {
                                let x = lines[i].trim();
                                if x.starts_with('_') || x.starts_with("====") {
                                    break;
                                }
                                if !x.is_empty() && !lines[i].starts_with(' ') && !x.starts_with("Traceback") {
                                    last = x;
                                }
                                i += 1;
                            }
                            let exc = last.split(':').next().unwrap_or("").trim();
                            seen.push(name.clone());
                            set(name, if exc == "AssertionError" || exc.ends_with(".AssertionError") { TestStatus::AssertFail } else { TestStatus::Error });
                            continue;
                        }
                    }
                }
                let mut w: Vec<&str> = t.split_whitespace().collect();
                if matches!(w.last(), Some(&"[OK]") | Some(&"[FAIL]")) {
                    w.pop();
                }
                let (Some(f), Some(p)) = (w.first(), &file) else { continue };
                if w.len() < 2 || !f.starts_with("test") || !f.chars().all(|c| c.is_alphanumeric() || c == '_') {
                    continue;
                }
                let st = match (w[1], w[w.len() - 1]) {
                    ("ok", _) => TestStatus::Pass,
                    ("F", _) => TestStatus::AssertFail,
                    ("E", _) | ("T", _) | ("X", _) => TestStatus::Error,
                    ("f", _) | (_, "s") | (_, "w") | (_, "K") => TestStatus::Skip,
                    _ => continue,
                };
                // A traceback section read earlier says more than the letter.
                let name = format!("{p}::{f}");
                if !seen.contains(&name) {
                    seen.push(name.clone());
                    set(name, st);
                }
            }
        }
        RunnerKind::Unittest | RunnerKind::DjangoRuntests => {
            let mut pending: Option<String> = None;
            for l in output.lines().map(str::trim_end) {
                if let Some((head, _)) = l.split_once(" ... ") {
                    if let Some((method, inner)) = head.split_once(" (").and_then(|(m, r)| r.strip_suffix(')').map(|i| (m, i))) {
                        if !method.is_empty() && !method.contains(' ') && !inner.contains(' ') {
                            pending = Some(if inner.ends_with(&format!(".{method}")) { inner.to_string() } else { format!("{inner}.{method}") });
                            if l.ends_with(" ... ok") {
                                if let Some(n) = pending.take() {
                                    set(n, TestStatus::Pass);
                                }
                            }
                            continue;
                        }
                    }
                }
                if l.trim() == "ok" {
                    if let Some(n) = pending.take() {
                        set(n, TestStatus::Pass);
                    }
                } else if matches!(l.trim(), "FAIL" | "ERROR") || l.starts_with("FAIL: ") || l.starts_with("ERROR: ") || l.starts_with("=====") {
                    pending = None;
                }
            }
        }
        _ => {}
    }
    out
}

/// What each test of the proof file with this stem did: [`classify`], plus
/// what only the verbose report shows ([`verbose_results`]) for tests
/// `classify` did not name.
fn file_results(kind: RunnerKind, output: &str, stem: &str) -> Vec<TestResult> {
    let mut v: Vec<TestResult> = vec![];
    // A test's subtests (`self.subTest`) count for the test: it passes only
    // when every one does, and one that errors makes it an error.
    let rank = |s: TestStatus| match s {
        TestStatus::Pass => 0,
        TestStatus::Skip => 1,
        TestStatus::AssertFail => 2,
        TestStatus::Error => 3,
    };
    for mut r in classify(kind, output).into_iter().filter(|r| belongs(&r.name, stem)) {
        if matches!(kind, RunnerKind::Unittest | RunnerKind::DjangoRuntests) {
            if let Some(parent) = subtest_parent(&r.name) {
                r.name = parent;
            }
        }
        match v.iter_mut().find(|x| x.name == r.name) {
            Some(x) if rank(r.status) > rank(x.status) => x.status = r.status,
            Some(_) => {}
            None => v.push(r),
        }
    }
    for r in verbose_results(kind, output) {
        if belongs(&r.name, stem) && !v.iter().any(|x| short_name(kind, &x.name) == short_name(kind, &r.name)) {
            v.push(r);
        }
    }
    v
}

/// The test a unittest subtest report names: `test_a (mod.Case.test_a) (n=2)`
/// (`test_a (mod.Case) (n=2)` before Python 3.11) -> `mod.Case.test_a`.
fn subtest_parent(name: &str) -> Option<String> {
    let (method, rest) = name.trim().split_once(" (")?;
    let (inner, params) = rest.split_once(") (")?;
    if method.is_empty() || method.contains(' ') || inner.is_empty() || inner.contains(' ') || !params.ends_with(')') {
        return None;
    }
    Some(if inner.ends_with(&format!(".{method}")) { inner.to_string() } else { format!("{inner}.{method}") })
}

/// Does a runner's test name belong to the proof file with this stem?
/// (`app.test_throng_proof_0.Case.test_a`, `pkg/tests/test_throng_proof_0.py:test_a`)
fn belongs(name: &str, stem: &str) -> bool {
    name.split(['.', ':', '/', '\\']).any(|s| s == stem)
}

/// The name a kept test goes by: `Case.test_a` under unittest and Django,
/// `test_a` under sympy.
fn short_name(kind: RunnerKind, name: &str) -> String {
    if kind == RunnerKind::SympyBinTest {
        return name.rsplit(':').next().unwrap_or(name).to_string();
    }
    let segs: Vec<&str> = name.split('.').collect();
    if segs.len() >= 2 {
        segs[segs.len() - 2..].join(".")
    } else {
        name.to_string()
    }
}

/// A result that stands for the whole file: a module unittest could not
/// import (`unittest.loader._FailedTest`), a file sympy could not import.
fn file_level(kind: RunnerKind, name: &str) -> bool {
    match kind {
        RunnerKind::SympyBinTest => !name.contains(':'),
        _ => name.contains("_FailedTest") || name.contains("ModuleImportFailure"),
    }
}

/// The tests a proof file declares, as the runner names them in short:
/// `Case.test_a` (methods of classes) or `test_a` (sympy's module functions).
fn declared_tests(kind: RunnerKind, source: &str) -> Vec<String> {
    let mut out = vec![];
    let mut class: Option<String> = None;
    for l in source.lines() {
        let indented = l.starts_with([' ', '\t']);
        let t = l.trim_start();
        if !indented && !t.is_empty() && !t.starts_with('#') && !t.starts_with('@') {
            class = t.strip_prefix("class ").map(|r| r.split(|c: char| !(c.is_alphanumeric() || c == '_')).next().unwrap_or("").to_string());
        }
        let Some(rest) = t.strip_prefix("def ").or_else(|| t.strip_prefix("async def ")) else { continue };
        let name = rest.split(|c: char| !(c.is_alphanumeric() || c == '_')).next().unwrap_or("");
        if !name.starts_with("test") {
            continue;
        }
        match (kind, indented, &class) {
            (RunnerKind::SympyBinTest, false, _) => out.push(name.to_string()),
            (RunnerKind::SympyBinTest, true, _) => {}
            (_, true, Some(c)) => out.push(format!("{c}.{name}")),
            _ => {}
        }
    }
    out
}

/// The error line of the report section that names `key` (unittest's
/// `ERROR: test_a (...)`, sympy's `___ path:test_a ___`): the last line of
/// its traceback.
fn error_detail(output: &str, key: &str) -> String {
    let lines: Vec<&str> = output.lines().map(str::trim_end).collect();
    let is_header = |l: &str| l.starts_with("ERROR: ") || l.starts_with("FAIL: ") || (l.starts_with('_') && l.ends_with('_') && l.contains(".py"));
    let Some(start) = lines.iter().position(|l| is_header(l) && l.contains(key)) else { return String::new() };
    let mut last = "";
    for l in &lines[start + 1..] {
        let t = l.trim();
        if is_header(t) || t.starts_with("=====") || t.starts_with("Ran ") || (t.len() >= 10 && t.chars().all(|c| c == '_')) {
            break;
        }
        if !t.is_empty() && !t.chars().all(|c| c == '-') {
            last = t;
        }
    }
    clip(last, 200)
}

/// `Failed: DID NOT RAISE` from sympy's `raises` (`sympy.testing.pytest.Failed: DID NOT RAISE ...`).
fn not_raised(detail: &str) -> bool {
    let head = detail.split(':').next().unwrap_or("").trim();
    (head == "Failed" || head.ends_with(".Failed")) && detail.contains("DID NOT RAISE")
}

/// `NameError` in `NameError: name 'x' is not defined`.
fn exception_name(detail: &str) -> Option<String> {
    let head = detail.split(':').next()?.trim();
    let name = head.rsplit('.').next()?;
    (!name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '_') && name.chars().next().is_some_and(|c| c.is_ascii_uppercase())).then(|| name.to_string())
}

/// Keep rule for one proof file under a unittest, Django or sympy runner,
/// from that runner's output on the BASE: keep the tests the runner reports
/// as assertion failures (unittest FAIL; a sympy `AssertionError` or a
/// `raises()` that saw nothing). An error, a pass, a skip, a test that did
/// not run and a file that does not import are discarded with the reason.
pub fn keep_classified(kind: RunnerKind, file: &str, source: &[u8], output: &str, timed_out: bool) -> (Vec<Kept>, Vec<Discarded>) {
    let stem = file_stem(file);
    let results = file_results(kind, output, &stem);
    let source = String::from_utf8_lossy(source);
    let declared = declared_tests(kind, &source);
    let whole = |reason: String| (vec![], vec![Discarded { name: file.to_string(), reason }]);
    if results.iter().any(|r| r.status == TestStatus::Error && file_level(kind, &r.name)) {
        let key = if kind == RunnerKind::SympyBinTest { format!("{stem}.py ") } else { format!("{stem} (") };
        return whole(format!("does not import on the base ({})", error_detail(output, &key)));
    }
    if results.is_empty() {
        return whole(if timed_out {
            "timed out on the base".into()
        } else if declared.is_empty() && !output.contains("Traceback") && !output.contains("Error") {
            "no test found in the file".into()
        } else {
            format!("the test runner reported no result for it on the base ({})", gist(output))
        });
    }
    let mut kept = vec![];
    let mut discarded = vec![];
    let mut seen: Vec<String> = vec![];
    for r in &results {
        let short = short_name(kind, &r.name);
        seen.push(short.clone());
        let disc = |reason: String| Discarded { name: short.clone(), reason };
        match r.status {
            TestStatus::AssertFail => kept.push(Kept { name: short.clone(), file: file.to_string() }),
            TestStatus::Error => {
                let method = short.rsplit('.').next().unwrap_or(&short);
                // unittest: the ERROR section (a test whose subtests both
                // failed and errored also has a FAIL section).
                let d = if kind == RunnerKind::SympyBinTest {
                    error_detail(output, &format!(":{method} "))
                } else {
                    Some(error_detail(output, &format!("ERROR: {method} ("))).filter(|d| !d.is_empty()).unwrap_or_else(|| error_detail(output, &format!("{method} (")))
                };
                // sympy's raises() that saw no exception raises its own
                // `Failed: DID NOT RAISE`: an assertion about the code.
                if kind == RunnerKind::SympyBinTest && not_raised(&d) {
                    kept.push(Kept { name: short.clone(), file: file.to_string() });
                    continue;
                }
                let exc = exception_name(&d).unwrap_or_else(|| "an error".into());
                discarded.push(disc(format!("fails on the base with {exc}, not an assertion ({})", clip(&d, 120))));
            }
            TestStatus::Pass => discarded.push(disc("passes on the base, so it does not test the change".into())),
            TestStatus::Skip => discarded.push(disc("skipped on the base".into())),
        }
    }
    // In the order the file declares them, whatever order the runner reported.
    let at = |n: &str| declared.iter().position(|d| d == n).unwrap_or(usize::MAX);
    kept.sort_by_key(|k| at(&k.name));
    discarded.sort_by_key(|d| at(&d.name));
    for d in &declared {
        if !seen.contains(d) {
            discarded.push(Discarded { name: d.clone(), reason: "did not run on the base".into() });
        }
    }
    (kept, discarded)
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
    match (runner.lang, runner.kind) {
        (Lang::Python, RunnerKind::Pytest) => {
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
        // unittest, Django's runner, sympy's runner: one run per file, each
        // test classified from the runner's own report.
        (Lang::Python, _) => {
            for f in files {
                let st = base.with_file(&f.path, f.content.clone());
                match run_runner(engine, project, &st, runner, &f.path, &[]).await {
                    Err(e) => discarded.push(Discarded { name: f.path.clone(), reason: format!("could not run on the base: {}", clip(&format!("{e:#}"), 200)) }),
                    Ok(o) => {
                        let (k, d) = keep_classified(runner.kind, &f.path, &f.content, &o.output, o.timed_out);
                        kept.extend(k);
                        discarded.extend(d);
                    }
                }
            }
        }
        // One check per file: cargo builds every test target before running
        // any, so one file that does not compile would sink the others.
        (Lang::Rust, _) => {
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
    restore_base(state, |p| p.rsplit('/').next() == Some("conftest.py"))
}

/// The runner's own files whose base version grades the proof tests:
/// Django's `tests/runtests.py`, its default settings module
/// (`tests/test_sqlite.py`) and any `--settings` module the check names;
/// sympy's `bin/test`.
pub fn runner_config_files(runner: &Runner) -> Vec<String> {
    let mut v = vec![];
    match runner.kind {
        RunnerKind::DjangoRuntests => {
            let root = runner.tests_root();
            v.extend(runner.script());
            v.push(format!("{root}test_sqlite.py"));
            let (toks, _) = run_segment(&runner.command);
            if let Some(s) = flag_value(&toks, &["--settings"]) {
                v.push(format!("{root}{}.py", s.replace('.', "/")));
            }
        }
        RunnerKind::SympyBinTest => v.extend(runner.script()),
        _ => {}
    }
    v
}

/// `state` with the test runner's configuration as in the untouched
/// repository: every `conftest.py`, every `sitecustomize.py` and
/// `usercustomize.py` (Python imports them at startup from any folder on
/// `PYTHONPATH`, and Django's proof runs put the root there), plus
/// [`runner_config_files`] and, under sympy's runner, the package's own runner
/// and `raises` modules ([`sympy_runner_module`]). A change that rewrites
/// `tests/runtests.py` or `bin/test` to report success, turns `raises` into a
/// no-op, or adds a conftest or startup hook cannot grade the proof tests;
/// they failed on the base under the base's runner, and are graded under it.
pub fn base_runner_files(state: &WorkspaceState, runner: &Runner) -> WorkspaceState {
    let files = runner_config_files(runner);
    let sympy = runner.kind == RunnerKind::SympyBinTest;
    restore_base(state, |p| {
        matches!(p.rsplit('/').next(), Some("conftest.py" | "sitecustomize.py" | "usercustomize.py")) || files.iter().any(|f| f == p) || (sympy && sympy_runner_module(p)) || shadows_test_framework(p)
    })
}

/// The test framework a Python proof run imports: the standard library's
/// `unittest` and `doctest`, and pytest with its plugin machinery.
const FRAMEWORK_MODULES: &[&str] = &["unittest", "doctest", "pytest", "_pytest", "pluggy", "nose", "nose2"];

/// True for a path that would stand in for the test framework itself: a
/// module, compiled module or package named like one of [`FRAMEWORK_MODULES`]
/// in a folder Python searches before the standard library when the proof
/// tests run (the repository root, or `tests/` and `test/`, where Django-style
/// runners start). A change that adds `tests/unittest.py` turning
/// `assertEqual` into a no-op would otherwise pass every proof test.
pub fn shadows_test_framework(path: &str) -> bool {
    let l = path.replace('\\', "/").to_lowercase();
    let rest = ["tests/", "test/", ""].iter().find_map(|root| l.strip_prefix(root)).unwrap_or(&l);
    let rest = rest.strip_prefix("__pycache__/").unwrap_or(rest);
    let first = rest.split('/').next().unwrap_or(rest);
    let stem = first.split('.').next().unwrap_or(first);
    let is_package = rest.contains('/');
    let is_module = !is_package && (first.ends_with(".py") || first.ends_with(".pyc") || first.ends_with(".pyd") || first.ends_with(".so"));
    (is_package || is_module) && FRAMEWORK_MODULES.contains(&stem)
}

/// sympy's test runner and `raises` helper, which `bin/test` and the proof
/// tests import from the package itself: `<pkg>/testing/runtests.py` and
/// `<pkg>/testing/pytest.py` (`<pkg>/utilities/...` in older releases).
pub fn sympy_runner_module(path: &str) -> bool {
    !path.contains("/tests/") && ["/testing/runtests.py", "/testing/pytest.py", "/utilities/runtests.py", "/utilities/pytest.py"].iter().any(|s| path.ends_with(s))
}

/// `state` without what a change adds that Python would load in place of a
/// proof file `dir/stem.py`: a package folder `dir/stem/` (imported before a
/// module of the same name), a compiled module or bytecode
/// (`dir/stem.*`, `dir/__pycache__/stem.*`), or the same path in another
/// letter case (one file on Windows and macOS). Runners that import proof
/// tests by name (Django labels, `python -m unittest <module>`) would
/// otherwise run the change's stand-in, and the worker hears the failing
/// test's path and name.
pub fn without_shadows(state: &WorkspaceState, files: &[&TestFile]) -> WorkspaceState {
    let proofs: Vec<(String, String, String)> = files
        .iter()
        .map(|f| {
            let p = f.path.to_lowercase();
            let (dir, name) = match p.rfind('/') {
                Some(i) => (p[..=i].to_string(), p[i + 1..].to_string()),
                None => (String::new(), p.clone()),
            };
            let stem = name.strip_suffix(".py").unwrap_or(&name).to_string();
            (p, dir, stem)
        })
        .collect();
    let exact: Vec<&str> = files.iter().map(|f| f.path.as_str()).collect();
    restore_base(state, |p| {
        if exact.contains(&p) {
            return false;
        }
        let l = p.to_lowercase();
        proofs.iter().any(|(path, dir, stem)| {
            l == *path
                || l.strip_prefix(dir.as_str()).is_some_and(|rest| {
                    let rest = rest.strip_prefix("__pycache__/").unwrap_or(rest);
                    rest.strip_prefix(stem.as_str()).is_some_and(|r| r.starts_with('/') || r.starts_with('.'))
                })
        })
    })
}

/// `state` with the changed paths that `pick` selects back at their base
/// version (deleted when the change added them).
fn restore_base(state: &WorkspaceState, pick: impl Fn(&str) -> bool) -> WorkspaceState {
    let mut st = state.clone();
    for p in state.changed() {
        if !pick(&p) {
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
    match (runner.lang, runner.kind) {
        (Lang::Python, RunnerKind::Pytest) => {
            let mut st = without_shadows(&base_runner_files(candidate, runner), &exam.kept_files());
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
        // unittest, Django's runner, sympy's runner: every kept test must be
        // reported as passed, by name, under the base's runner files.
        (Lang::Python, _) => {
            let mut st = without_shadows(&base_runner_files(candidate, runner), &exam.kept_files());
            for f in exam.kept_files() {
                st = st.with_file(&f.path, f.content.clone());
            }
            for f in exam.kept_files() {
                let tests: Vec<&Kept> = exam.kept.iter().filter(|k| k.file == f.path).collect();
                let names: Vec<String> = tests.iter().map(|k| k.name.clone()).collect();
                match run_runner(engine, project, &st, runner, &f.path, &names).await {
                    Err(e) => {
                        run.failures.extend(tests.iter().map(|k| format!("{}::{}", k.file, k.name)));
                        run.output.push_str(&format!("{}: could not run: {e:#}\n", f.path));
                    }
                    Ok(o) => {
                        let stem = file_stem(&f.path);
                        let results = file_results(runner.kind, &o.output, &stem);
                        let broken = results.iter().any(|r| r.status == TestStatus::Error && file_level(runner.kind, &r.name));
                        // The run selected only the kept tests (Django, named
                        // unittest): a summary with every test passed and none
                        // failed covers a pass the report did not name.
                        let all_green = !broken && o.exit_code == 0 && tally(runner.kind, &o.output).is_some_and(|t| t.green() && t.ran() as usize == tests.len());
                        let mut failed_here = false;
                        for k in &tests {
                            let of: Vec<TestStatus> = results.iter().filter(|r| short_name(runner.kind, &r.name) == k.name).map(|r| r.status).collect();
                            let passed = if of.is_empty() { all_green } else { of.iter().all(|s| *s == TestStatus::Pass) };
                            if broken || !passed {
                                failed_here = true;
                                run.failures.push(format!("{}::{}", k.file, k.name));
                            }
                        }
                        if failed_here {
                            let text = if o.timed_out { format!("{}\n[timed out]", o.output) } else { o.output.clone() };
                            run.output.push_str(&tail(&text, 3000));
                            run.output.push('\n');
                        }
                    }
                }
            }
        }
        // One check per file, as in the keep rule.
        (Lang::Rust, _) => {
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
        // The Windows launcher keeps the Python it was told to start.
        assert_eq!(python_command("py -3 -m pytest -q"), Some(vec!["py".to_string(), "-3".into()]));
        assert_eq!(interpreter("py -3 tests/runtests.py --parallel 1"), Some(vec!["py".to_string(), "-3".into()]));
        assert_eq!(interpreter("python3 bin/test"), Some(vec!["python3".to_string()]));
        assert_eq!(interpreter("py tests/runtests.py"), Some(vec!["py".to_string()]));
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
        let py = Runner::pytest("test", vec!["python".into()]);
        let (files, d) = parse_reply(reply, &py, &base, &paths);
        assert!(d.is_empty(), "{d:?}");
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].path, "tests/test_throng_proof_0.py");
        assert_eq!(String::from_utf8_lossy(&files[0].content), "def test_a():\n    assert 1 == 2\n");
        assert_eq!(files[1].path, "tests/test_throng_proof_1.py", "an unsafe path falls back to the planned one");
        // Bare code fences work too; nothing at all is reported.
        let (files, _) = parse_reply("```python\ndef test_c():\n    assert 0\n```", &py, &base, &paths);
        assert_eq!(files.len(), 1);
        let (files, d) = parse_reply("I cannot write tests.", &py, &base, &paths);
        assert!(files.is_empty());
        assert_eq!(d[0].name, "examiner");
    }

    fn state(files: &[(&str, &str)]) -> (tempfile::TempDir, WorkspaceState) {
        let dir = tempfile::tempdir().unwrap();
        for (p, b) in files {
            let f = dir.path().join(p);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, b).unwrap();
        }
        let base = WorkspaceState::new(throng_engine::tree::BaseTree::index(dir.path(), &throng_engine::tree::HashMemo::default()).unwrap());
        (dir, base)
    }

    #[test]
    fn runners_from_check_commands() {
        // A pytest check behind a wrapper runner_of does not know still gets
        // the pytest runner it had before runner kinds existed.
        assert_eq!(runner_for_command("xvfb-run -a pytest -q", "test"), None);
        let r = wrapped_pytest("xvfb-run -a pytest -q", "test").expect("a configured xvfb-run pytest check keeps its pytest proof runner");
        assert_eq!((r.kind, r.python.clone()), (RunnerKind::Pytest, vec!["xvfb-run".to_string(), "-a".into(), "python".into()]));
        assert_eq!(wrapped_pytest("npm test", "t"), None);
        assert_eq!(wrapped_pytest("python -m unittest", "t"), None, "a runner kind the gate knows is never re-read as pytest");
        let r = runner_for_command("python tests/runtests.py", "test").unwrap();
        assert_eq!((r.kind, r.python.clone(), r.script()), (RunnerKind::DjangoRuntests, vec!["python".to_string()], Some("tests/runtests.py".to_string())));
        let r = runner_for_command("./tests/runtests.py --verbosity 2 --settings=test_sqlite --parallel 1 aggregation", "test").unwrap();
        assert_eq!((r.python.clone(), r.script()), (vec!["python".to_string()], Some("tests/runtests.py".to_string())));
        let r = runner_for_command("cd tests && C:\\envs\\dj\\Scripts\\python.exe runtests.py aggregation", "test").unwrap();
        assert_eq!((r.kind, r.python.clone(), r.script()), (RunnerKind::DjangoRuntests, vec!["C:\\envs\\dj\\Scripts\\python.exe".to_string()], Some("tests/runtests.py".to_string())));
        let r = runner_for_command("uv run bin/test sympy/core", "test").unwrap();
        assert_eq!((r.kind, r.python.clone(), r.script()), (RunnerKind::SympyBinTest, vec!["uv".to_string(), "run".into(), "python".into()], Some("bin/test".to_string())));
        let r = runner_for_command(".venv/bin/python3 -m unittest discover -s tests -t .", "test").unwrap();
        assert_eq!((r.kind, r.python.clone(), r.discover()), (RunnerKind::Unittest, vec![".venv/bin/python3".to_string()], Some(("tests/".to_string(), Some(String::new())))));
        assert_eq!(runner_for_command("python -m unittest", "t").unwrap().discover(), Some((String::new(), None)), "a bare unittest run discovers from the root");
        assert_eq!(runner_for_command("python -m unittest tests.test_calc", "t").unwrap().discover(), None, "named tests are not discovery");
        let r = runner_for_command("python -m pytest -q", "test").unwrap();
        assert_eq!((r.kind, r.python), (RunnerKind::Pytest, vec!["python".to_string()]));
        for none in ["npm run test --silent", "go test ./...", "cargo test", "make test", "python runtests.py", "python manage.py test", "python -m django test"] {
            assert!(runner_for_command(none, "test").is_none(), "{none}");
        }
    }

    #[test]
    fn runner_commands_select_one_proof_file() {
        let dj = runner_for_command("python tests/runtests.py --settings=test_postgres aggregation", "test").unwrap();
        assert_eq!(
            runner_argv(&dj, "tests/aggregation/test_throng_proof_0.py", &[]),
            ["python", "-B", "tests/runtests.py", "--parallel", "1", "-v", "2", "--settings", "test_postgres", "aggregation.test_throng_proof_0"]
        );
        assert_eq!(
            runner_argv(&dj, "tests/aggregation/test_throng_proof_0.py", &["T.test_a".into(), "T.test_b".into()])[9..],
            ["aggregation.test_throng_proof_0.T.test_a", "aggregation.test_throng_proof_0.T.test_b"],
            "the gate runs only the kept tests"
        );
        assert_eq!(runner_config_files(&dj), ["tests/runtests.py", "tests/test_sqlite.py", "tests/test_postgres.py"]);
        assert!(runner_env(&dj).iter().any(|(k, v)| k == "PYTHONPATH" && v.starts_with('.')), "Django's runner imports the slot's own package");
        let sy = runner_for_command("python bin/test", "test").unwrap();
        assert_eq!(runner_argv(&sy, "sympy/core/tests/test_throng_proof_0.py", &["test_a".into()]), ["python", "-B", "bin/test", "-v", "sympy/core/tests/test_throng_proof_0.py"]);
        assert_eq!(runner_config_files(&sy), ["bin/test"]);
        let ut = runner_for_command("python -m unittest discover -s tests", "test").unwrap();
        assert_eq!(runner_argv(&ut, "tests/test_throng_proof_0.py", &["T.test_a".into()]), ["python", "-B", "-m", "unittest", "discover", "-v", "-s", "tests", "-p", "test_throng_proof_0.py"]);
        let named = runner_for_command("python -m unittest tests.test_calc", "test").unwrap();
        assert_eq!(runner_argv(&named, "tests/test_throng_proof_0.py", &[]), ["python", "-B", "-m", "unittest", "-v", "tests.test_throng_proof_0"]);
        assert!(runner_config_files(&named).is_empty());
        assert_eq!(runner_argv(&named, "tests/test_throng_proof_0.py", &["T.test_a".into()]).last().unwrap(), "tests.test_throng_proof_0.T.test_a");
        assert!(!runner_env(&named).iter().any(|(k, _)| k == "PYTHONPATH"));
    }

    /// A replayed agent command gives the proof runner its interpreter and
    /// runner configuration, never its test selection: the proof file runs
    /// alone, whatever labels, `-k` or patterns the agent's run used.
    #[test]
    fn runners_from_replayed_commands_keep_no_test_selection() {
        let file = "tests/queries/test_throng_proof_0.py";
        let dj = runner_for_replay(["python tests/runtests.py --settings=test_sqlite --parallel 4 -k exclude queries.test_q basic 2>&1 | tail -30"]).unwrap();
        assert_eq!((dj.kind, dj.profile.as_str(), dj.command.as_str()), (RunnerKind::DjangoRuntests, REPLAY_PROFILE, "python tests/runtests.py --settings=test_sqlite"));
        assert_eq!(runner_argv(&dj, file, &[]), ["python", "-B", "tests/runtests.py", "--parallel", "1", "-v", "2", "--settings", "test_sqlite", "queries.test_throng_proof_0"]);
        let cd = runner_for_replay(["cd tests && PYTHONPATH=.. python runtests.py queries"]).unwrap();
        assert_eq!((cd.python.clone(), cd.script()), (vec!["python".to_string()], Some("tests/runtests.py".to_string())));
        assert_eq!(runner_argv(&cd, file, &["T.test_a".into()])[7..], ["queries.test_throng_proof_0.T.test_a"]);
        // An interpreter path relative to the `cd` folder: the proof runs from the root.
        for (cmd, py) in [
            ("cd tests && ../.venv/bin/python runtests.py queries", ".venv/bin/python"),
            ("cd tests && ..\\.venv\\Scripts\\python.exe runtests.py queries", ".venv/Scripts/python.exe"),
            ("cd tests && ./py/python3 runtests.py", "tests/py/python3"),
            ("cd tests && ../../envs/t/bin/python runtests.py", "../envs/t/bin/python"),
            ("cd tests && C:/envs/t/python.exe runtests.py", "C:/envs/t/python.exe"),
            ("cd tests && python3 runtests.py", "python3"),
        ] {
            let r = runner_for_replay([cmd]).unwrap();
            assert_eq!((r.python.join(" "), r.script()), (py.to_string(), Some("tests/runtests.py".to_string())), "{cmd}");
        }
        assert_eq!(runner_for_replay(["cd tests && uv run ../venv/python runtests.py"]).unwrap().python, ["uv", "run", "venv/python"]);
        let sy = runner_for_replay(["python bin/test sympy/core/tests/test_basic.py -k test_subs --timeout 60"]).unwrap();
        assert_eq!((sy.kind, sy.command.as_str()), (RunnerKind::SympyBinTest, "python bin/test"));
        assert_eq!(runner_argv(&sy, "sympy/core/tests/test_throng_proof_0.py", &[]), ["python", "-B", "bin/test", "-v", "sympy/core/tests/test_throng_proof_0.py"]);
        let ut = runner_for_replay(["python -m unittest discover -s tests -t . -p \"test_calc*.py\" -k sum"]).unwrap();
        assert_eq!(ut.command, "python -m unittest discover -s tests -t .");
        assert_eq!(runner_argv(&ut, "tests/test_throng_proof_0.py", &[]), ["python", "-B", "-m", "unittest", "discover", "-v", "-s", "tests", "-t", ".", "-p", "test_throng_proof_0.py"]);
        let named = runner_for_replay(["cd . && python -m unittest tests.test_calc.AddTests.test_sum 2>&1 | tail -3"]).unwrap();
        assert_eq!((named.python.clone(), named.discover()), (vec!["python".to_string()], None));
        assert_eq!(runner_argv(&named, "tests/test_throng_proof_0.py", &[]), ["python", "-B", "-m", "unittest", "-v", "tests.test_throng_proof_0"]);
        let py = runner_for_replay(["PYTHONPATH=src python -m pytest tests/test_calc.py::test_sum -k sum -x 2>&1 | tail -5"]).unwrap();
        assert_eq!((py.kind, py.python.clone(), py.command.as_str()), (RunnerKind::Pytest, vec!["python".to_string()], "python -m pytest"));
        let uv = runner_for_replay(["uv run pytest -q tests/test_calc.py"]).unwrap();
        assert_eq!(uv.python, ["uv", "run", "python"]);
        // The first replayed command with a template decides.
        let first = runner_for_replay(["npm test", "python bin/test sympy/core", "python -m pytest"]).unwrap();
        assert_eq!(first.kind, RunnerKind::SympyBinTest);
        // No template: skipped cleanly. A Rust repository's proof runner comes
        // from its own cargo profile, never from a replayed `cargo test`.
        for none in [
            "cargo test",
            "cargo test -p calc",
            "npm test",
            "go test ./...",
            "python manage.py test app",
            "python -m django test app",
            "python runtests.py",
            "cd sub && python -m pytest",
            "cd sub && python -m unittest",
            "cd sub && python bin/test",
        ] {
            assert!(runner_for_replay([none]).is_none(), "{none}");
            // Only a templated runner started in a subfolder is skipped for that reason.
            assert_eq!(replay_in_subfolder(none), none.starts_with("cd sub"), "{none}");
        }
        assert!(!replay_in_subfolder("cd . && python -m pytest") && !replay_in_subfolder("cd tests && python runtests.py"));
        assert!(runner_for_replay(std::iter::empty()).is_none());
    }

    #[test]
    fn django_and_sympy_tests_go_in_the_goals_package() {
        let (_d, base) = state(&[
            ("tests/runtests.py", "x"),
            ("tests/aggregation/__init__.py", ""),
            ("tests/aggregation/tests.py", "x"),
            ("tests/model_fields/test_charfield.py", "x"),
            ("tests/model_fields/tests.py", "x"),
            ("tests/expressions/tests.py", "x"),
            ("django/db/models/aggregates.py", "x"),
        ]);
        let dj = runner_for_command("python tests/runtests.py", "test").unwrap();
        let p = proof_paths(&dj, &base, "Add DISTINCT support for Avg and Sum aggregates (django/db/models/aggregates.py).", 2);
        assert_eq!(p, ["tests/aggregation/test_throng_proof_0.py", "tests/aggregation/test_throng_proof_1.py"]);
        assert_eq!(proof_paths(&dj, &base, "CharField model fields should strip whitespace", 1), ["tests/model_fields/test_throng_proof_0.py"]);
        // The examiner may pick another existing app folder, never a new one.
        let reply = "<file path=\"tests/expressions/test_throng_proof_0.py\">\nimport unittest\nclass T(unittest.TestCase):\n    def test_a(self):\n        self.assertTrue(False)\n</file>\n\
<file path=\"tests/new_app/test_throng_proof_1.py\">\nclass T(unittest.TestCase):\n    def test_b(self):\n        self.fail()\n</file>\n";
        let (files, _) = parse_reply(reply, &dj, &base, &p);
        assert_eq!(files[0].path, "tests/expressions/test_throng_proof_0.py");
        assert_eq!(files[1].path, "tests/aggregation/test_throng_proof_1.py", "an app folder that does not exist falls back to the planned path");
        assert!(String::from_utf8_lossy(&files[1].content).starts_with("import unittest\n"), "a missing unittest import is added");
        // The examiner sees one style example from the target app.
        let msgs = examiner_messages("Avg and Sum aggregates", &dj, &base, &p);
        let user = &msgs[1].content;
        assert!(user.contains("--- tests/aggregation/tests.py") && !user.contains("--- tests/expressions/tests.py"), "{user}");
        assert!(user.contains("django.test.SimpleTestCase") && user.contains("Django's test runner (`tests/runtests.py`)"), "{user}");

        let (_d2, sbase) = state(&[
            ("bin/test", "x"),
            ("sympy/__init__.py", ""),
            ("sympy/core/tests/test_basic.py", "x"),
            ("sympy/matrices/tests/test_matrices.py", "x"),
            ("sympy/matrices/tests/test_determinant.py", "x"),
            ("sympy/testing/pytest.py", "def raises(): pass"),
        ]);
        let sy = runner_for_command("python bin/test", "test").unwrap();
        let p = proof_paths(&sy, &sbase, "Matrix.det() is wrong for symbolic matrices", 1);
        assert_eq!(p, ["sympy/matrices/tests/test_throng_proof_0.py"]);
        let msgs = examiner_messages("Matrix.det() determinant is wrong", &sy, &sbase, &p);
        let user = &msgs[1].content;
        assert!(user.contains("--- sympy/matrices/tests/test_determinant.py"), "the example shares the goal's words: {user}");
        assert!(user.contains("`sympy.testing.pytest`") && user.contains("no pytest import"), "{user}");
        let (files, _) = parse_reply("<file path=\"sympy/matrices/tests/test_throng_proof_0.py\">\ndef test_a():\n    raises(ValueError, lambda: 1)\n</file>", &sy, &sbase, &p);
        assert!(String::from_utf8_lossy(&files[0].content).starts_with("from sympy.testing.pytest import raises\n"));
    }

    #[test]
    fn keep_rule_for_unittest_and_sympy_runners() {
        let f = "tests/calc_tests/test_throng_proof_0.py";
        let src = b"import unittest\nfrom calc.ops import add\n\n\nclass ProofTests(unittest.TestCase):\n    def test_sum(self):\n        self.assertEqual(add(2, 3), 5)\n\n    def test_name(self):\n        missing()\n\n    def test_zero(self):\n        self.assertEqual(add(2, 0), 2)\n\n    def test_never_ran(self):\n        pass\n";
        let out = "test_sum (calc_tests.test_throng_proof_0.ProofTests.test_sum) ... FAIL\n\
test_name (calc_tests.test_throng_proof_0.ProofTests.test_name) ... ERROR\n\
test_zero (calc_tests.test_throng_proof_0.ProofTests.test_zero) ... ok\n\n\
======================================================================\n\
ERROR: test_name (calc_tests.test_throng_proof_0.ProofTests.test_name)\n\
----------------------------------------------------------------------\n\
Traceback (most recent call last):\n  File \"x\", line 9, in test_name\nNameError: name 'missing' is not defined\n\n\
======================================================================\n\
FAIL: test_sum (calc_tests.test_throng_proof_0.ProofTests.test_sum)\n\
----------------------------------------------------------------------\nAssertionError: -1 != 5\n\nRan 3 tests in 0.001s\n\nFAILED (failures=1, errors=1)\n";
        let (k, d) = keep_classified(RunnerKind::DjangoRuntests, f, src, out, false);
        assert_eq!(k, vec![Kept { name: "ProofTests.test_sum".into(), file: f.into() }]);
        let reason = |n: &str| d.iter().find(|x| x.name == n).map(|x| x.reason.clone()).unwrap_or_else(|| panic!("{n}: {d:?}"));
        assert!(reason("ProofTests.test_name").contains("NameError"), "{d:?}");
        assert!(reason("ProofTests.test_zero").contains("passes on the base"), "{d:?}");
        assert!(reason("ProofTests.test_never_ran").contains("did not run"), "{d:?}");
        // A module that does not import is discarded as a whole.
        let imp = "test_throng_proof_0 (unittest.loader._FailedTest.test_throng_proof_0) ... ERROR\n\n=====\n\
ERROR: test_throng_proof_0 (unittest.loader._FailedTest.test_throng_proof_0)\n-----\nImportError: Failed to import test module: calc_tests.test_throng_proof_0\n\
Traceback (most recent call last):\nImportError: cannot import name 'multiply' from 'calc.ops'\n\nRan 1 test in 0.0s\n";
        let (k, d) = keep_classified(RunnerKind::DjangoRuntests, f, src, imp, false);
        assert!(k.is_empty());
        assert_eq!(d.len(), 1, "{d:?}");
        assert!(d[0].name == f && d[0].reason.contains("does not import") && d[0].reason.contains("multiply"), "{d:?}");
        // The runner never ran it (a crashed runner): no keep, the reason says so.
        let (k, d) = keep_classified(RunnerKind::Unittest, f, src, "Traceback ...\nSyntaxError: invalid syntax\n", false);
        assert!(k.is_empty() && d[0].reason.contains("reported no result"), "{d:?}");

        let sf = "mypkg/core/tests/test_throng_proof_0.py";
        let ssrc = b"from mypkg.core.ops import add\nfrom mypkg.testing.pytest import raises\n\ndef test_sum():\n    assert add(2, 3) == 5\n\ndef test_raises():\n    with raises(TypeError):\n        add(1, 2)\n\ndef test_missing():\n    assert nope(1) == 2\n";
        let sout = "mypkg/core/tests/test_throng_proof_0.py[3] \ntest_sum F\ntest_raises E\ntest_missing E                 [FAIL]\n\n\
________________________________________________________________________________\n\
______________ mypkg/core/tests/test_throng_proof_0.py:test_raises ______________\n\
Traceback (most recent call last):\nmypkg.testing.pytest.Failed: DID NOT RAISE\n\
________________________________________________________________________________\n\
_____________ mypkg/core/tests/test_throng_proof_0.py:test_missing ______________\n\
Traceback (most recent call last):\nNameError: name 'nope' is not defined\n\
________________________________________________________________________________\n\
_______________ mypkg/core/tests/test_throng_proof_0.py:test_sum ________________\n\
Traceback (most recent call last):\n    assert add(2, 3) == 5\nAssertionError\n\n\
=========== tests finished: 0 passed, 1 failed, 2 exceptions, in 0.01 seconds ===========\n";
        let (k, d) = keep_classified(RunnerKind::SympyBinTest, sf, ssrc, sout, false);
        assert_eq!(k.iter().map(|k| k.name.as_str()).collect::<Vec<_>>(), ["test_sum", "test_raises"], "{d:?}");
        assert!(d.len() == 1 && d[0].name == "test_missing" && d[0].reason.contains("NameError"), "{d:?}");
    }

    #[test]
    fn runner_files_are_graded_at_their_base_version() {
        let (_d, base) = state(&[("tests/runtests.py", "REAL RUNNER\n"), ("tests/test_sqlite.py", "SETTINGS\n"), ("tests/app/tests.py", "x"), ("tests/conftest.py", "BASE\n")]);
        let dj = runner_for_command("python tests/runtests.py", "test").unwrap();
        let cand = base
            .with_file("tests/runtests.py", b"import sys\nsys.exit(0)\n".to_vec())
            .with_file("tests/test_sqlite.py", b"HACKED\n".to_vec())
            .with_file("tests/app/tests.py", b"y".to_vec())
            .with_file("tests/conftest.py", b"HOOK\n".to_vec())
            .with_file("tests/app/conftest.py", b"NEW HOOK\n".to_vec());
        let st = base_runner_files(&cand, &dj);
        assert_eq!(st.read("tests/runtests.py").unwrap(), b"REAL RUNNER\n");
        assert_eq!(st.read("tests/test_sqlite.py").unwrap(), b"SETTINGS\n");
        assert_eq!(st.read("tests/conftest.py").unwrap(), b"BASE\n");
        assert!(!st.exists("tests/app/conftest.py"));
        assert_eq!(st.read("tests/app/tests.py").unwrap(), b"y", "the change itself stays");
        // Startup hooks Python imports from PYTHONPATH are runner configuration too.
        let hooked = base.with_file("sitecustomize.py", b"HOOK\n".to_vec()).with_file("src/usercustomize.py", b"HOOK\n".to_vec());
        let st = base_runner_files(&hooked, &dj);
        assert!(!st.exists("sitecustomize.py") && !st.exists("src/usercustomize.py"));
        // sympy: the package's runner and raises helper, only under its runner.
        let (_d2, sbase) = state(&[("bin/test", "BIN\n"), ("pkg/testing/pytest.py", "RAISES\n"), ("pkg/testing/runtests.py", "RUNNER\n"), ("pkg/core/add.py", "x")]);
        let sy = runner_for_command("python bin/test", "test").unwrap();
        let cand = sbase.with_file("pkg/testing/pytest.py", b"NOOP\n".to_vec()).with_file("pkg/testing/runtests.py", b"FAKE\n".to_vec()).with_file("pkg/core/add.py", b"y".to_vec());
        let st = base_runner_files(&cand, &sy);
        assert_eq!((st.read("pkg/testing/pytest.py").unwrap(), st.read("pkg/testing/runtests.py").unwrap()), (b"RAISES\n".to_vec(), b"RUNNER\n".to_vec()));
        assert_eq!(st.read("pkg/core/add.py").unwrap(), b"y");
        assert_eq!(base_runner_files(&cand, &dj).read("pkg/testing/pytest.py").unwrap(), b"NOOP\n", "only under sympy's runner");
    }

    #[test]
    fn a_change_cannot_stand_in_for_the_test_framework() {
        for p in [
            "tests/unittest.py",
            "unittest.py",
            "tests/unittest/__init__.py",
            "test/pytest.py",
            "tests/_pytest/python.py",
            "tests/__pycache__/unittest.cpython-312.pyc",
            "Tests/UnitTest.py",
            "pluggy/__init__.py",
        ] {
            assert!(shadows_test_framework(p), "{p}");
        }
        for p in ["tests/app/unittest_helpers.py", "src/unittest_utils.py", "tests/test_unittest.py", "pkg/pytest_plugin.py", "tests/app/tests.py", "docs/unittest.rst"] {
            assert!(!shadows_test_framework(p), "{p}");
        }
        let (_d, base) = state(&[("tests/runtests.py", "REAL RUNNER\n"), ("calc.py", "x")]);
        let dj = runner_for_command("python tests/runtests.py", "test").unwrap();
        let cand = base.with_file("tests/unittest.py", b"NOOP\n".to_vec()).with_file("calc.py", b"y".to_vec());
        let st = base_runner_files(&cand, &dj);
        assert!(!st.exists("tests/unittest.py"), "the stand-in is not there when proof tests run");
        assert_eq!(st.read("calc.py").unwrap(), b"y", "the change itself stays");
    }

    #[test]
    fn nothing_the_change_adds_stands_in_for_a_proof_file() {
        let (_d, base) = state(&[("tests/app/__init__.py", ""), ("tests/app/tests.py", "x")]);
        let proof = TestFile { path: "tests/app/test_throng_proof_0.py".into(), content: b"REAL\n".to_vec() };
        let cand = base
            .with_file("tests/app/test_throng_proof_0/__init__.py", b"FAKE\n".to_vec())
            .with_file("tests/app/test_throng_proof_0.cp312-win_amd64.pyd", b"FAKE\n".to_vec())
            .with_file("tests/app/__pycache__/test_throng_proof_0.cpython-312.pyc", b"FAKE\n".to_vec())
            .with_file("tests/app/Test_Throng_Proof_0.py", b"FAKE\n".to_vec())
            .with_file("tests/app/test_throng_proof_01.py", b"other\n".to_vec())
            .with_file("tests/app/test_throng_proof_0.py", b"WORKER COPY\n".to_vec())
            .with_file("tests/app/tests.py", b"y".to_vec());
        let st = without_shadows(&cand, &[&proof]);
        for p in [
            "tests/app/test_throng_proof_0/__init__.py",
            "tests/app/test_throng_proof_0.cp312-win_amd64.pyd",
            "tests/app/__pycache__/test_throng_proof_0.cpython-312.pyc",
            "tests/app/Test_Throng_Proof_0.py",
        ] {
            assert!(!st.exists(p), "{p} was not removed");
        }
        assert_eq!(st.read("tests/app/test_throng_proof_01.py").unwrap(), b"other\n");
        assert_eq!(st.read("tests/app/tests.py").unwrap(), b"y", "the change itself stays");
        assert!(st.exists("tests/app/test_throng_proof_0.py"), "the proof file's own path is overlaid by the gate, not removed");
    }

    #[test]
    fn subtests_count_for_their_test() {
        let src = b"import unittest\n\n\nclass T(unittest.TestCase):\n    def test_a(self):\n        pass\n\n    def test_b(self):\n        pass\n";
        let out = "test_a (app.test_throng_proof_0.T.test_a) ... \n  test_a (app.test_throng_proof_0.T.test_a) (n=2) ... FAIL\n\
test_b (app.test_throng_proof_0.T.test_b) ... \n\n\
======================================================================\n\
FAIL: test_a (app.test_throng_proof_0.T.test_a) (n=2)\n\
----------------------------------------------------------------------\nAssertionError: 2 != 1\n\n\
======================================================================\n\
FAIL: test_b (app.test_throng_proof_0.T) (n=1)\n\
----------------------------------------------------------------------\nAssertionError: 3 != 1\n\n\
======================================================================\n\
ERROR: test_b (app.test_throng_proof_0.T) (n=2)\n\
----------------------------------------------------------------------\nKeyError: 'x'\n\nRan 2 tests in 0.001s\n\nFAILED (failures=2, errors=1)\n";
        let (k, d) = keep_classified(RunnerKind::DjangoRuntests, "tests/app/test_throng_proof_0.py", src, out, false);
        assert_eq!(k, vec![Kept { name: "T.test_a".into(), file: "tests/app/test_throng_proof_0.py".into() }], "{d:?}");
        assert_eq!(d.len(), 1, "{d:?}");
        assert!(d[0].name == "T.test_b" && d[0].reason.contains("KeyError"), "a subtest error makes the test an error: {d:?}");
        assert_eq!(subtest_parent("test_a (m.C.test_a) (n=2, s='a b')"), Some("m.C.test_a".into()));
        assert_eq!(subtest_parent("test_a (m.C.test_a)"), None);
    }

    #[test]
    fn verbose_reports_fill_in_passes() {
        // A warning written between a test's name and its `ok`.
        let ut = "test_a (app.test_throng_proof_0.T.test_a) ... /x/y.py:3: RemovedInDjango50Warning: old\n  warnings.warn(\nok\n\
test_b (app.test_throng_proof_0.T.test_b) ... ok\ntest_c (app.test_throng_proof_0.T.test_c) ... FAIL\n";
        let r = file_results(RunnerKind::DjangoRuntests, ut, "test_throng_proof_0");
        let st = |n: &str| r.iter().find(|t| short_name(RunnerKind::DjangoRuntests, &t.name) == n).map(|t| t.status);
        assert_eq!((st("T.test_a"), st("T.test_b"), st("T.test_c")), (Some(TestStatus::Pass), Some(TestStatus::Pass), Some(TestStatus::AssertFail)), "{r:?}");
        // sympy -v: passes are named only on their own lines.
        let sy = "pkg\\core\\tests\\test_throng_proof_0.py[2] \ntest_a ok\ntest_b ok                      [OK]\n\n==== tests finished: 2 passed, in 0.01 seconds ====\n";
        let r = file_results(RunnerKind::SympyBinTest, sy, "test_throng_proof_0");
        assert_eq!(
            r.iter().map(|t| (short_name(RunnerKind::SympyBinTest, &t.name), t.status)).collect::<Vec<_>>(),
            [("test_a".to_string(), TestStatus::Pass), ("test_b".to_string(), TestStatus::Pass)]
        );
        // A long name leaves one underscore each side of sympy's header (real
        // sympy output, Windows paths); the failure is still read.
        let long = "sympy\\core\\tests\\test_throng_proof_0.py[1] \r\ntest_rational_string_arguments_value F                                    [FAIL]\r\n\r\n\
________________________________________________________________________________\r\n\
_ sympy\\core\\tests\\test_throng_proof_0.py:test_rational_string_arguments_value _\r\n\
Traceback (most recent call last):\r\n  File \"x.py\", line 5, in test_rational_string_arguments_value\r\n    assert Rational('0.5', '100') == Rational(1, 200)\r\nAssertionError\r\n\r\n\
============= tests finished: 0 passed, 1 failed, in 0.01 seconds ==============\r\nDO *NOT* COMMIT!\r\n";
        let src = b"from sympy.core.numbers import Rational\n\n\ndef test_rational_string_arguments_value():\n    assert Rational('0.5', '100') == Rational(1, 200)\n";
        let (k, d) = keep_classified(RunnerKind::SympyBinTest, "sympy/core/tests/test_throng_proof_0.py", src, long, false);
        assert_eq!(k.iter().map(|k| k.name.as_str()).collect::<Vec<_>>(), ["test_rational_string_arguments_value"], "{d:?}");
        assert!(not_raised("sympy.testing.pytest.Failed: DID NOT RAISE") && not_raised("Failed: DID NOT RAISE <class 'ValueError'>") && !not_raised("ValueError: DID NOT RAISE"));
    }
}
