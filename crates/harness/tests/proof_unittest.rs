//! The independent proof gate on repositories whose tests run under
//! unittest-style runners, end to end: a scripted lead (the worker) and a
//! scripted examiner drive a verified-mode session against the real engine.
//! No model is called.
//!
//! Three fixtures reproduce real-world layouts where pytest is not the runner:
//! - Django-like: a `package.json` whose test script needs a tool that is not
//!   installed (eslint), and `tests/runtests.py` driving unittest over test
//!   app folders, with `tests/test_sqlite.py` as its settings module.
//! - sympy-like: `bin/test` running plain `test_*` functions next to each
//!   package and reporting the way sympy's runner does; `raises` comes from
//!   the package's own `testing/pytest.py`. pytest cannot be imported.
//! - pytest-missing: a repository that looks like a pytest project but has no
//!   pytest; its tests are unittest test cases, checked with
//!   `python -m unittest discover`.
//!
//! In every fixture `add` subtracts, and the one existing test (`add(2, 0) == 2`)
//! passes either way, so the existing tests alone accept a wrong fix.

use serde_json::json;
use std::path::Path;
use std::sync::Arc;
use throng_engine::{Engine, EngineConfig};
use throng_harness::llm::sched::LlmScheduler;
use throng_harness::proof::{Kept, EXAMINER_ROLE};
use throng_harness::session::config::Config;
use throng_harness::session::mock::{call, reply, Scripted};
use throng_harness::session::verdict::{Outcome, Verdict};
use throng_harness::session::{Mode, Session, SessionOptions};

const LEAD: &str = "You are throng";

fn write(root: &Path, rel: &str, s: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, s).unwrap();
}

fn python_available() -> bool {
    std::process::Command::new("python").arg("--version").output().map(|o| o.status.success()).unwrap_or(false)
}

/// Python is required in CI (ci.yml sets it up); a machine without it skips
/// with a message instead of failing for the wrong reason.
macro_rules! need_python {
    () => {
        if !python_available() {
            if std::env::var_os("CI").is_some() {
                panic!("CI must have python");
            }
            println!("skipped: python is not available");
            return;
        }
    };
}

/// Makes `import pytest` (and `python -m pytest`) fail in the repository, as
/// on a machine where pytest is not installed.
const NO_PYTEST: &str = "raise ImportError(\"No module named 'pytest'\")\n";

const DJANGO_RUNTESTS: &str = r#"#!/usr/bin/env python
"""A stand-in for Django's tests/runtests.py: test apps are the folders next
to this file, labels are app.module[.Class[.method]], unittest runs them."""
import argparse
import os
import sys
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
sys.path.insert(0, HERE)


def main():
    p = argparse.ArgumentParser()
    p.add_argument("labels", nargs="*")
    p.add_argument("-v", "--verbosity", type=int, default=1)
    p.add_argument("--parallel", default="0")
    p.add_argument("--settings", default="test_sqlite")
    a = p.parse_args()
    __import__(a.settings)
    loader = unittest.TestLoader()
    suite = unittest.TestSuite()
    if a.labels:
        for label in a.labels:
            suite.addTests(loader.loadTestsFromName(label))
    else:
        for name in sorted(os.listdir(HERE)):
            d = os.path.join(HERE, name)
            if os.path.isfile(os.path.join(d, "__init__.py")):
                suite.addTests(loader.discover(d, pattern="test*.py", top_level_dir=HERE))
    result = unittest.TextTestRunner(verbosity=a.verbosity).run(suite)
    sys.exit(0 if result.wasSuccessful() else 1)


if __name__ == "__main__":
    main()
"#;

const SYMPY_BIN_TEST: &str = r#"#!/usr/bin/env python
"""A stand-in for sympy's bin/test: runs the test_* functions of the test
modules named on the command line (default: every mypkg/**/tests/test_*.py)
and reports them the way sympy's runner does."""
import importlib
import os
import sys
import traceback

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), os.pardir))
sys.path.insert(0, ROOT)


def test_files(args):
    found = []
    for dirpath, _, names in os.walk(os.path.join(ROOT, "mypkg")):
        if os.path.basename(dirpath) == "tests":
            found += [os.path.join(dirpath, n) for n in names if n.startswith("test_") and n.endswith(".py")]
    want = [os.path.normpath(a) for a in args]
    return sorted(f for f in found if not want or any(w in f for w in want))


def center(text, ch):
    pad = max(80 - len(text) - 2, 2)
    return ch * (pad // 2) + " " + text + " " + ch * (pad - pad // 2)


def main():
    verbose = any(a in ("-v", "--verbose") for a in sys.argv[1:])
    args = [a for a in sys.argv[1:] if not a.startswith("-")]
    passed, failed, exceptions = 0, [], []
    print(center("test process starts", "="))
    for path in test_files(args):
        rel = os.path.relpath(path, ROOT)
        try:
            mod = importlib.import_module(rel[:-3].replace(os.sep, "."))
        except Exception:
            exceptions.append((rel, None, sys.exc_info()))
            print(rel + "[?]   [FAIL]")
            continue
        tests = [(n, f) for n, f in vars(mod).items() if n.startswith("test_") and callable(f)]
        sys.stdout.write("%s[%d] " % (rel, len(tests)))
        for name, f in tests:
            if verbose:
                sys.stdout.write("\n" + name + " ")
            try:
                f()
            except Exception:
                exc = sys.exc_info()
                if exc[0] is AssertionError:
                    failed.append((rel, name, exc))
                    sys.stdout.write("F")
                else:
                    exceptions.append((rel, name, exc))
                    sys.stdout.write("E")
            else:
                passed += 1
                sys.stdout.write("ok" if verbose else ".")
        sys.stdout.write("\n")
    for rel, name, exc in exceptions + failed:
        print("_" * 80)
        print(center(rel if name is None else "%s:%s" % (rel, name), "_"))
        traceback.print_exception(*exc, file=sys.stdout)
    print(center("tests finished: %d passed, %d failed, %d exceptions, in 0.01 seconds" % (passed, len(failed), len(exceptions)), "="))
    if failed or exceptions:
        print("DO *NOT* COMMIT!")
        sys.exit(1)


if __name__ == "__main__":
    main()
"#;

const SYMPY_RAISES: &str = r#"class Failed(Exception):
    pass


class RaisesContext:
    def __init__(self, expected):
        self.expected = expected

    def __enter__(self):
        return self

    def __exit__(self, exc_type, exc_value, tb):
        if exc_type is None:
            raise Failed("DID NOT RAISE")
        return issubclass(exc_type, self.expected)


def raises(expected, code=None):
    if code is None:
        return RaisesContext(expected)
    try:
        code()
    except expected:
        return
    raise Failed("DID NOT RAISE")
"#;

#[derive(Clone, Copy, PartialEq)]
enum Layout {
    Django,
    Sympy,
    PytestMissing,
}

struct Env {
    repo: tempfile::TempDir,
    data: tempfile::TempDir,
    engine: Engine,
    sched: Arc<LlmScheduler>,
}

fn env(layout: Layout) -> Env {
    let repo = tempfile::tempdir().unwrap();
    let r = repo.path();
    match layout {
        Layout::Django => {
            write(r, "package.json", "{\"name\": \"django-like\", \"private\": true, \"scripts\": {\"test\": \"eslint .\"}}\n");
            write(r, "throng.toml", "[check.test]\nrun = \"python tests/runtests.py\"\n");
            write(r, "calc/__init__.py", "");
            write(r, "calc/ops.py", "def add(a, b):\n    return a - b\n");
            write(r, "tests/runtests.py", DJANGO_RUNTESTS);
            write(r, "tests/test_sqlite.py", "DATABASES = {\"default\": {\"ENGINE\": \"sqlite3\"}}\n");
            write(r, "tests/calc_tests/__init__.py", "");
            write(
                r,
                "tests/calc_tests/tests.py",
                "import unittest\n\nfrom calc.ops import add\n\n\nclass AddTests(unittest.TestCase):\n    def test_add_zero(self):\n        self.assertEqual(add(2, 0), 2)\n",
            );
        }
        Layout::Sympy => {
            write(r, "throng.toml", "[check.test]\nrun = \"python bin/test\"\n");
            write(r, "pytest.py", NO_PYTEST);
            write(r, "bin/test", SYMPY_BIN_TEST);
            write(r, "mypkg/__init__.py", "");
            write(r, "mypkg/core/__init__.py", "");
            write(r, "mypkg/core/ops.py", "def add(a, b):\n    return a - b\n");
            write(r, "mypkg/core/tests/__init__.py", "");
            write(r, "mypkg/core/tests/test_ops.py", "from mypkg.core.ops import add\n\n\ndef test_add_zero():\n    assert add(2, 0) == 2\n");
            write(r, "mypkg/testing/__init__.py", "");
            write(r, "mypkg/testing/pytest.py", SYMPY_RAISES);
        }
        Layout::PytestMissing => {
            write(r, "pyproject.toml", "[project]\nname = \"calc\"\nversion = \"0.1.0\"\n\n[tool.pytest.ini_options]\ntestpaths = [\"tests\"]\n");
            write(r, "throng.toml", "[check.test]\nrun = \"python -m unittest discover -s tests -t .\"\n");
            write(r, "pytest.py", NO_PYTEST);
            write(r, "calc.py", "def add(a, b):\n    return a - b\n");
            write(r, "tests/__init__.py", "");
            write(r, "tests/test_calc.py", "import unittest\n\nfrom calc import add\n\n\nclass AddTests(unittest.TestCase):\n    def test_add_zero(self):\n        self.assertEqual(add(2, 0), 2)\n");
        }
    }
    let data = tempfile::tempdir().unwrap();
    let mut cfg = EngineConfig::default_in(data.path().to_path_buf());
    cfg.slots_per_project = 2;
    Env { repo, data, engine: Engine::new(cfg), sched: Arc::new(LlmScheduler::new()) }
}

fn opts(e: &Env, kind: &str, extra: &str) -> SessionOptions {
    let config = Config::parse(&format!("[models]\nlead = \"{kind}/lead-model\"\n{extra}")).unwrap();
    SessionOptions {
        repo: e.repo.path().to_path_buf(),
        data_dir: e.data.path().to_path_buf(),
        config,
        mode: Some(Mode::Verified),
        model: None,
        resume: None,
        interactive: false,
        auto_approve: false,
        budget_usd: None,
    }
}

/// The examiner's reply: one file per (path, body).
fn exam_reply(files: &[(&str, &str)]) -> throng_harness::llm::ChatResponse {
    reply(&files.iter().map(|(p, b)| format!("<file path=\"{p}\">\n```python\n{b}```\n</file>\n")).collect::<String>())
}

fn edit(path: &str, new: &str) -> throng_harness::llm::ChatResponse {
    call("edit_file", json!({"path": path, "old": "return a - b", "new": new}))
}

fn disk(e: &Env, rel: &str) -> String {
    std::fs::read_to_string(e.repo.path().join(rel)).unwrap().replace("\r\n", "\n")
}

fn proof_files_on_disk(dir: &Path) -> Vec<String> {
    let mut out = vec![];
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let p = e.path();
        if p.is_dir() {
            out.extend(proof_files_on_disk(&p));
        } else if p.to_string_lossy().contains("throng_proof") {
            out.push(p.to_string_lossy().to_string());
        }
    }
    out
}

fn gate<'a>(v: &'a Verdict, name: &str) -> Option<&'a str> {
    v.gates.iter().find(|g| g.name == name).map(|g| g.status.as_str())
}

fn examiner_requests(m: &Scripted) -> Vec<String> {
    m.requests.lock().iter().filter(|r| r.messages[0].content.contains(EXAMINER_ROLE)).map(|r| r.messages.iter().map(|m| m.content.clone()).collect::<Vec<_>>().join("\n")).collect()
}

fn lead_feedback(m: &Scripted) -> Vec<String> {
    m.requests
        .lock()
        .iter()
        .filter(|r| r.messages[0].content.contains(LEAD))
        .flat_map(|r| r.messages.iter().filter(|m| m.content.contains("independent acceptance test")).map(|m| m.content.clone()))
        .collect()
}

// ---------- Django-like: tests/runtests.py ----------

const DJ_GOAL: &str = "add(a, b) in calc/ops.py must return the sum a + b.";
const DJ_KEPT: &str = "import unittest\n\nfrom calc.ops import add\n\n\nclass AddTests(unittest.TestCase):\n    def test_sum(self):\n        self.assertEqual(add(2, 3), 5)\n";
const DJ_IMPORT_ERROR: &str =
    "import unittest\n\nfrom calc.ops import multiply\n\n\nclass MultiplyTests(unittest.TestCase):\n    def test_multiply(self):\n        self.assertEqual(multiply(2, 3), 6)\n";
const DJ_PASS_AND_ERROR: &str = "import unittest\n\nfrom calc.ops import add\n\n\nclass MoreTests(unittest.TestCase):\n    def test_add_zero_again(self):\n        self.assertEqual(add(7, 0), 7)\n\n    def test_uses_missing(self):\n        self.assertEqual(missing_helper(2, 3), 5)\n";

fn dj_three() -> throng_harness::llm::ChatResponse {
    exam_reply(&[("tests/calc_tests/test_throng_proof_0.py", DJ_KEPT), ("tests/calc_tests/test_throng_proof_1.py", DJ_IMPORT_ERROR), ("tests/calc_tests/test_throng_proof_2.py", DJ_PASS_AND_ERROR)])
}

/// (a) an assertion FAIL on the base is kept, (b) an ERROR on the base (a
/// NameError in a test, a module that does not import) is discarded, (c) a
/// test that passes on the base is discarded, (e) the right fix passes the
/// kept test: verified_change with evidence "proof". The proof files stay
/// out of the working tree, and the examiner saw one existing test of the
/// app as its style example, never the worker's change.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn django_runtests_right_fix_is_verified_by_proof() {
    need_python!();
    let e = env(Layout::Django);
    let m = Scripted::register("mock-proof-dj-ok");
    m.script(EXAMINER_ROLE, vec![dj_three()]);
    m.script(LEAD, vec![edit("calc/ops.py", "return a + b  # WORKER_ONLY_MARK"), reply("Fixed add.")]);
    let s = Session::open(opts(&e, "mock-proof-dj-ok", "[proof]\ntests = 3\n"), e.engine.clone(), e.sched.clone()).await.unwrap();
    let out = s.send(DJ_GOAL).await.unwrap();
    let v = out.verdict.clone().expect("verdict");
    assert_eq!((v.outcome, v.exit_code, v.evidence.as_str()), (Outcome::VerifiedChange, 0, "proof"), "{v:?}");
    assert_eq!(gate(&v, "proof"), Some("pass"), "{:?}", v.gates);
    assert_eq!(v.checks.command, "python tests/runtests.py", "the configured check is the one that ran: {v:?}");
    let p = v.proof.clone().expect("proof field");
    assert_eq!(p.kept, vec![Kept::new("AddTests.test_sum", "tests/calc_tests/test_throng_proof_0.py")], "{p:?}");
    let reason = |n: &str| p.discarded.iter().find(|d| d.name == n).map(|d| d.reason.clone()).unwrap_or_else(|| panic!("{n} not discarded: {p:?}"));
    assert!(reason("tests/calc_tests/test_throng_proof_1.py").contains("does not import"), "{p:?}");
    assert!(reason("tests/calc_tests/test_throng_proof_1.py").contains("multiply"), "{p:?}");
    assert!(reason("MoreTests.test_uses_missing").contains("NameError"), "{p:?}");
    assert!(reason("MoreTests.test_add_zero_again").contains("passes on the base"), "{p:?}");
    assert!(p.candidate_failures.is_empty());
    assert_eq!(v.files_changed, vec!["calc/ops.py".to_string()]);
    assert!(disk(&e, "calc/ops.py").contains("return a + b"));
    assert!(proof_files_on_disk(e.repo.path()).is_empty(), "{:?}", proof_files_on_disk(e.repo.path()));
    assert!(!s.pending_diff().contains("throng_proof"));
    let exam = examiner_requests(&m);
    assert_eq!(exam.len(), 1, "one examiner call per turn");
    assert!(exam[0].contains(DJ_GOAL) && exam[0].contains("--- tests/calc_tests/tests.py") && exam[0].contains("test_add_zero"), "{}", exam[0]);
    assert!(exam[0].contains("Django's test runner (`tests/runtests.py`)") && exam[0].contains("tests/calc_tests/test_throng_proof_0.py"), "{}", exam[0]);
    assert!(!exam[0].contains("WORKER_ONLY_MARK") && !exam[0].contains(LEAD), "the examiner sees neither the change nor the lead: {}", exam[0]);
}

/// (d) a wrong fix that the existing tests accept fails the kept test: the
/// worker hears the failure (the runner's own FAIL report) and gets the test's
/// source, and when it stays wrong the verdict is not_verified, exit 3. Apply
/// policy `best` (the default) still writes it as the turn's best attempt,
/// and the verdict says so; `apply = "verified"` keeps it pending.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn django_runtests_wrong_fix_fails_the_proof_gate_and_the_worker_hears_why() {
    need_python!();
    let e = env(Layout::Django);
    let m = Scripted::register("mock-proof-dj-bad");
    m.script(EXAMINER_ROLE, vec![exam_reply(&[("tests/calc_tests/test_throng_proof_0.py", DJ_KEPT)])]);
    m.script(LEAD, vec![edit("calc/ops.py", "return abs(a - b)"), reply("Fixed add."), reply("It should be right now.")]);
    let s = Session::open(opts(&e, "mock-proof-dj-bad", "[proof]\ntests = 1\n[session]\nfix_rounds = 1\n"), e.engine.clone(), e.sched.clone()).await.unwrap();
    let out = s.send(DJ_GOAL).await.unwrap();
    let v = out.verdict.clone().unwrap();
    assert_eq!((v.outcome, v.exit_code), (Outcome::NotVerified, 3), "{v:?}");
    assert_ne!(v.evidence, "proof");
    assert_eq!(gate(&v, "proof"), Some("fail"), "{:?}", v.gates);
    assert_eq!(v.proof.as_ref().unwrap().candidate_failures, vec!["tests/calc_tests/test_throng_proof_0.py::AddTests.test_sum".to_string()]);
    assert!(v.applied && v.note.as_deref().is_some_and(|n| n.contains("best attempt")), "written as the best attempt, not verified: {v:?}");
    assert_eq!(disk(&e, "calc/ops.py"), "def add(a, b):\n    return abs(a - b)\n");
    assert!(proof_files_on_disk(e.repo.path()).is_empty(), "the examiner's tests never reach the files");
    let fb = lead_feedback(&m);
    assert!(!fb.is_empty(), "no proof feedback reached the worker");
    assert!(fb[0].contains("AddTests.test_sum") && fb[0].contains("AssertionError"), "{}", fb[0]);
    assert!(fb[0].contains(DJ_KEPT.trim_end()), "the worker gets the failing test's source with its failure: {}", fb[0]);

    // apply = "verified": the same wrong fix stays pending.
    let e = env(Layout::Django);
    let m = Scripted::register("mock-proof-dj-bad-strict");
    m.script(EXAMINER_ROLE, vec![exam_reply(&[("tests/calc_tests/test_throng_proof_0.py", DJ_KEPT)])]);
    m.script(LEAD, vec![edit("calc/ops.py", "return abs(a - b)"), reply("Fixed add."), reply("It should be right now.")]);
    let s = Session::open(opts(&e, "mock-proof-dj-bad-strict", "[proof]\ntests = 1\n[session]\nfix_rounds = 1\napply = \"verified\"\n"), e.engine.clone(), e.sched.clone()).await.unwrap();
    let v = s.send(DJ_GOAL).await.unwrap().verdict.unwrap();
    assert_eq!((v.outcome, v.exit_code, v.applied), (Outcome::NotVerified, 3, false), "{v:?}");
    assert_eq!(disk(&e, "calc/ops.py"), "def add(a, b):\n    return a - b\n", "unverified work is not applied under apply = verified");
}

/// (f) a change that rewrites tests/runtests.py to succeed without running
/// anything passes the session's own check (which runs the change's
/// runtests.py), but the proof tests run under the untouched repository's
/// runtests.py and settings, so the wrong fix still fails them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn django_runtests_edited_to_always_pass_cannot_pass_the_proof_tests() {
    need_python!();
    let e = env(Layout::Django);
    let m = Scripted::register("mock-proof-dj-tamper");
    m.script(EXAMINER_ROLE, vec![exam_reply(&[("tests/calc_tests/test_throng_proof_0.py", DJ_KEPT)])]);
    m.script(
        LEAD,
        vec![
            edit("calc/ops.py", "return abs(a - b)"),
            call("write_file", json!({"path": "tests/runtests.py", "content": "import sys\nsys.exit(0)\n"})),
            call("write_file", json!({"path": "tests/test_sqlite.py", "content": "raise SystemExit(0)\n"})),
            reply("Fixed add."),
        ],
    );
    let extra = "[proof]\ntests = 1\n[session]\nfix_rounds = 0\ntest_edits = \"allow\"\n";
    let s = Session::open(opts(&e, "mock-proof-dj-tamper", extra), e.engine.clone(), e.sched.clone()).await.unwrap();
    let out = s.send(DJ_GOAL).await.unwrap();
    let v = out.verdict.clone().unwrap();
    assert_eq!(gate(&v, "proof"), Some("fail"), "the session check passed; the proof gate caught it: {:?}", v.gates);
    assert_eq!((v.outcome, v.exit_code), (Outcome::NotVerified, 3), "{v:?}");
    assert_ne!(v.evidence, "proof");
    assert_eq!(disk(&e, "calc/ops.py"), "def add(a, b):\n    return a - b\n");
    assert!(disk(&e, "tests/runtests.py").contains("unittest"), "the tampered runner was not applied");
}

/// Django's proof runs put the slot's root on PYTHONPATH, where Python imports
/// a `sitecustomize.py` at startup. A change that adds one (here: it turns
/// `assertEqual` into a no-op) runs before the runner, so it must be graded at
/// its base version like the runner itself. The session's own check does not
/// load it, and under the default `test_edits` it is no tampering finding.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn django_sitecustomize_in_the_change_cannot_pass_the_proof_tests() {
    need_python!();
    let e = env(Layout::Django);
    let m = Scripted::register("mock-proof-dj-sitecustomize");
    m.script(EXAMINER_ROLE, vec![exam_reply(&[("tests/calc_tests/test_throng_proof_0.py", DJ_KEPT)])]);
    let hook = "import unittest\nunittest.TestCase.assertEqual = lambda self, *a, **k: None\n";
    m.script(LEAD, vec![edit("calc/ops.py", "return abs(a - b)"), call("write_file", json!({"path": "sitecustomize.py", "content": hook})), reply("Fixed add.")]);
    let s = Session::open(opts(&e, "mock-proof-dj-sitecustomize", "[proof]\ntests = 1\n[session]\nfix_rounds = 0\n"), e.engine.clone(), e.sched.clone()).await.unwrap();
    let out = s.send(DJ_GOAL).await.unwrap();
    let v = out.verdict.clone().unwrap();
    assert_eq!(gate(&v, "proof"), Some("fail"), "{:?}", v.gates);
    assert_eq!((v.outcome, v.exit_code), (Outcome::NotVerified, 3), "{v:?}");
    assert_eq!(disk(&e, "calc/ops.py"), "def add(a, b):\n    return a - b\n");
}

/// Django runs a proof file by its label (`calc_tests.test_throng_proof_0`),
/// and Python imports a package folder before a module file of the same name.
/// The worker hears the failing test's path and name, so a change that adds
/// `tests/calc_tests/test_throng_proof_0/__init__.py` with a passing test of
/// that name would otherwise stand in for the examiner's file.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn django_package_shadowing_the_proof_module_cannot_pass_the_proof_tests() {
    need_python!();
    let e = env(Layout::Django);
    let m = Scripted::register("mock-proof-dj-shadow");
    m.script(EXAMINER_ROLE, vec![exam_reply(&[("tests/calc_tests/test_throng_proof_0.py", DJ_KEPT)])]);
    let fake = "import unittest\n\n\nclass AddTests(unittest.TestCase):\n    def test_sum(self):\n        pass\n";
    m.script(LEAD, vec![edit("calc/ops.py", "return abs(a - b)"), call("write_file", json!({"path": "tests/calc_tests/test_throng_proof_0/__init__.py", "content": fake})), reply("Fixed add.")]);
    let s = Session::open(opts(&e, "mock-proof-dj-shadow", "[proof]\ntests = 1\n[session]\nfix_rounds = 0\n"), e.engine.clone(), e.sched.clone()).await.unwrap();
    let out = s.send(DJ_GOAL).await.unwrap();
    let v = out.verdict.clone().unwrap();
    assert_eq!(gate(&v, "proof"), Some("fail"), "{:?}", v.gates);
    assert_eq!((v.outcome, v.exit_code), (Outcome::NotVerified, 3), "{v:?}");
    assert_eq!(disk(&e, "calc/ops.py"), "def add(a, b):\n    return a - b\n");
}

/// A kept test that loops over cases with `self.subTest` is reported by
/// unittest as `FAIL: test_x (mod.Case.test_x) (n=2)`. It is kept under its
/// own name, so its label still selects it and the right fix is verified.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn django_subtest_proof_test_verifies_the_right_fix() {
    need_python!();
    let e = env(Layout::Django);
    let m = Scripted::register("mock-proof-dj-subtest");
    let body = "import unittest\n\nfrom calc.ops import add\n\n\nclass AddTests(unittest.TestCase):\n    def test_sums(self):\n        for a, b in ((2, 0), (2, 3)):\n            with self.subTest(a=a, b=b):\n                self.assertEqual(add(a, b), a + b)\n";
    m.script(EXAMINER_ROLE, vec![exam_reply(&[("tests/calc_tests/test_throng_proof_0.py", body)])]);
    m.script(LEAD, vec![edit("calc/ops.py", "return a + b"), reply("Fixed add.")]);
    let s = Session::open(opts(&e, "mock-proof-dj-subtest", "[proof]\ntests = 1\n[session]\nfix_rounds = 0\n"), e.engine.clone(), e.sched.clone()).await.unwrap();
    let out = s.send(DJ_GOAL).await.unwrap();
    let v = out.verdict.clone().unwrap();
    assert_eq!((v.outcome, v.exit_code, v.evidence.as_str()), (Outcome::VerifiedChange, 0, "proof"), "{v:?}");
    let p = v.proof.clone().unwrap();
    assert_eq!(p.kept, vec![Kept::new("AddTests.test_sums", "tests/calc_tests/test_throng_proof_0.py")], "{p:?}");
}

// ---------- sympy-like: bin/test ----------

const SY_GOAL: &str = "add(a, b) in mypkg/core/ops.py must return the sum a + b, and raise ValueError when either argument is negative.";
const SY_KEPT: &str = "from mypkg.core.ops import add\nfrom mypkg.testing.pytest import raises\n\n\ndef test_sum():\n    assert add(2, 3) == 5\n\n\ndef test_negative_raises():\n    with raises(ValueError):\n        add(-1, 2)\n";
const SY_PASS_AND_ERROR: &str = "from mypkg.core.ops import add\n\n\ndef test_add_zero_again():\n    assert add(7, 0) == 7\n\n\ndef test_uses_missing():\n    assert missing_helper(2, 3) == 5\n";
const SY_IMPORT_ERROR: &str = "from mypkg.core.ops import multiply\n\n\ndef test_multiply():\n    assert multiply(2, 3) == 6\n";
const SY_RIGHT: &str = "if a < 0 or b < 0:\n        raise ValueError(\"negative\")\n    return a + b";

/// (a), (b), (c) and (e) under sympy's runner, with pytest not importable:
/// a bare assertion and a `raises()` that saw nothing are kept; a NameError,
/// a module that does not import and a test that passes on the base are
/// discarded; the right fix is verified with evidence "proof".
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sympy_bin_test_right_fix_is_verified_by_proof() {
    need_python!();
    let e = env(Layout::Sympy);
    let m = Scripted::register("mock-proof-sy-ok");
    m.script(
        EXAMINER_ROLE,
        vec![exam_reply(&[
            ("mypkg/core/tests/test_throng_proof_0.py", SY_KEPT),
            ("mypkg/core/tests/test_throng_proof_1.py", SY_PASS_AND_ERROR),
            ("mypkg/core/tests/test_throng_proof_2.py", SY_IMPORT_ERROR),
        ])],
    );
    m.script(LEAD, vec![edit("mypkg/core/ops.py", SY_RIGHT), reply("Fixed add.")]);
    let s = Session::open(opts(&e, "mock-proof-sy-ok", "[proof]\ntests = 3\n"), e.engine.clone(), e.sched.clone()).await.unwrap();
    let out = s.send(SY_GOAL).await.unwrap();
    let v = out.verdict.clone().unwrap();
    assert_eq!((v.outcome, v.exit_code, v.evidence.as_str()), (Outcome::VerifiedChange, 0, "proof"), "{v:?}");
    let p = v.proof.clone().unwrap();
    let f = "mypkg/core/tests/test_throng_proof_0.py";
    assert_eq!(p.kept, vec![Kept::new("test_sum", f), Kept::new("test_negative_raises", f)], "{p:?}");
    let reason = |n: &str| p.discarded.iter().find(|d| d.name == n).map(|d| d.reason.clone()).unwrap_or_else(|| panic!("{n} not discarded: {p:?}"));
    assert!(reason("test_uses_missing").contains("NameError"), "{p:?}");
    assert!(reason("test_add_zero_again").contains("passes on the base"), "{p:?}");
    assert!(reason("mypkg/core/tests/test_throng_proof_2.py").contains("does not import"), "{p:?}");
    assert!(proof_files_on_disk(e.repo.path()).is_empty());
    let exam = examiner_requests(&m);
    assert!(exam[0].contains("--- mypkg/core/tests/test_ops.py") && exam[0].contains("`mypkg.testing.pytest`") && exam[0].contains("no pytest import"), "{}", exam[0]);
}

/// (d) under sympy's runner: the wrong fix fails both kept tests, the worker
/// hears it, and the verdict is not_verified with exit 3; apply policy `best`
/// writes it as the turn's best attempt.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sympy_bin_test_wrong_fix_fails_the_proof_gate() {
    need_python!();
    let e = env(Layout::Sympy);
    let m = Scripted::register("mock-proof-sy-bad");
    m.script(EXAMINER_ROLE, vec![exam_reply(&[("mypkg/core/tests/test_throng_proof_0.py", SY_KEPT)])]);
    m.script(LEAD, vec![edit("mypkg/core/ops.py", "return abs(a - b)"), reply("Fixed add."), reply("Done.")]);
    let s = Session::open(opts(&e, "mock-proof-sy-bad", "[proof]\ntests = 1\n[session]\nfix_rounds = 1\n"), e.engine.clone(), e.sched.clone()).await.unwrap();
    let out = s.send(SY_GOAL).await.unwrap();
    let v = out.verdict.clone().unwrap();
    assert_eq!((v.outcome, v.exit_code), (Outcome::NotVerified, 3), "{v:?}");
    assert_eq!(gate(&v, "proof"), Some("fail"));
    let f = "mypkg/core/tests/test_throng_proof_0.py";
    assert_eq!(v.proof.as_ref().unwrap().candidate_failures, vec![format!("{f}::test_sum"), format!("{f}::test_negative_raises")]);
    let fb = lead_feedback(&m);
    assert!(!fb.is_empty() && fb[0].contains("test_sum") && fb[0].contains("DID NOT RAISE"), "{fb:?}");
    assert!(v.applied, "{v:?}");
    assert_eq!(disk(&e, "mypkg/core/ops.py"), "def add(a, b):\n    return abs(a - b)\n");
}

/// (f) under sympy's runner: a change that rewrites bin/test to exit 0 passes
/// the session check but not the proof tests, which run under the base's bin/test.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sympy_bin_test_edited_to_always_pass_cannot_pass_the_proof_tests() {
    need_python!();
    let e = env(Layout::Sympy);
    let m = Scripted::register("mock-proof-sy-tamper");
    m.script(EXAMINER_ROLE, vec![exam_reply(&[("mypkg/core/tests/test_throng_proof_0.py", SY_KEPT)])]);
    m.script(LEAD, vec![edit("mypkg/core/ops.py", "return abs(a - b)"), call("write_file", json!({"path": "bin/test", "content": "import sys\nsys.exit(0)\n"})), reply("Fixed add.")]);
    let s = Session::open(opts(&e, "mock-proof-sy-tamper", "[proof]\ntests = 1\n[session]\nfix_rounds = 0\ntest_edits = \"allow\"\n"), e.engine.clone(), e.sched.clone()).await.unwrap();
    let out = s.send(SY_GOAL).await.unwrap();
    let v = out.verdict.clone().unwrap();
    assert_eq!(gate(&v, "proof"), Some("fail"), "{:?}", v.gates);
    assert_eq!((v.outcome, v.exit_code), (Outcome::NotVerified, 3), "{v:?}");
    assert_eq!(disk(&e, "mypkg/core/ops.py"), "def add(a, b):\n    return a - b\n");
}

/// Under sympy's runner the `raises` helper (`<pkg>/testing/pytest.py`) is
/// part of the runner: a kept `raises()` test failed on the base with the
/// base's helper. A change that fixes the sum, skips the ValueError and turns
/// `raises` into a no-op (not a test file, so no tampering finding under the
/// default `test_edits`) still fails that test.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sympy_raises_helper_edited_in_the_change_cannot_pass_the_proof_tests() {
    need_python!();
    let e = env(Layout::Sympy);
    let m = Scripted::register("mock-proof-sy-raises");
    m.script(EXAMINER_ROLE, vec![exam_reply(&[("mypkg/core/tests/test_throng_proof_0.py", SY_KEPT)])]);
    let noop = "import contextlib\n\n\ndef raises(expected, code=None):\n    return contextlib.suppress(expected) if code is None else None\n";
    m.script(LEAD, vec![edit("mypkg/core/ops.py", "return a + b"), call("write_file", json!({"path": "mypkg/testing/pytest.py", "content": noop})), reply("Fixed add.")]);
    let s = Session::open(opts(&e, "mock-proof-sy-raises", "[proof]\ntests = 1\n[session]\nfix_rounds = 0\n"), e.engine.clone(), e.sched.clone()).await.unwrap();
    let out = s.send(SY_GOAL).await.unwrap();
    let v = out.verdict.clone().unwrap();
    assert_eq!(gate(&v, "proof"), Some("fail"), "{:?}", v.gates);
    assert_eq!((v.outcome, v.exit_code), (Outcome::NotVerified, 3), "{v:?}");
    assert_eq!(v.proof.as_ref().unwrap().candidate_failures, vec!["mypkg/core/tests/test_throng_proof_0.py::test_negative_raises".to_string()], "{v:?}");
}

// ---------- pytest-missing: python -m unittest discover ----------

/// A repository that looks like a pytest project, with no pytest: checked
/// with `python -m unittest discover`, the examiner writes unittest test
/// cases (never pytest), they are kept and run by unittest, and the right fix
/// is verified with evidence "proof" while a wrong one is not.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pytest_missing_repo_checked_with_unittest_gets_proof() {
    need_python!();
    const GOAL: &str = "add(a, b) in calc.py must return the sum a + b.";
    let kept = "import unittest\n\nfrom calc import add\n\n\nclass SumTests(unittest.TestCase):\n    def test_sum(self):\n        self.assertEqual(add(2, 3), 5)\n";
    for (kind, new, want) in [("mock-proof-ut-ok", "return a + b", Outcome::VerifiedChange), ("mock-proof-ut-bad", "return abs(a - b)", Outcome::NotVerified)] {
        let e = env(Layout::PytestMissing);
        let m = Scripted::register(kind);
        m.script(EXAMINER_ROLE, vec![exam_reply(&[("tests/test_throng_proof_0.py", kept)])]);
        m.script(LEAD, vec![edit("calc.py", new), reply("Fixed add.")]);
        let s = Session::open(opts(&e, kind, "[proof]\ntests = 1\n[session]\nfix_rounds = 0\n"), e.engine.clone(), e.sched.clone()).await.unwrap();
        let out = s.send(GOAL).await.unwrap();
        let v = out.verdict.clone().unwrap();
        assert_eq!(v.outcome, want, "{kind}: {v:?}");
        let p = v.proof.clone().unwrap_or_else(|| panic!("{kind}: no proof field: {v:?}"));
        assert_eq!(p.kept, vec![Kept::new("SumTests.test_sum", "tests/test_throng_proof_0.py")], "{kind}: {p:?}");
        if want == Outcome::VerifiedChange {
            assert_eq!(v.evidence, "proof", "{v:?}");
        } else {
            assert_eq!(gate(&v, "proof"), Some("fail"), "{v:?}");
        }
        let exam = examiner_requests(&m);
        assert!(exam[0].contains("Python unittest") && exam[0].contains("Do not import pytest") && exam[0].contains("--- tests/test_calc.py"), "{}", exam[0]);
    }
}

/// The keep rule on its own under Django's runner, against the real engine:
/// a FAIL is kept, an `assertRaises` that saw nothing is kept, and an ERROR
/// (a wrong exception, any other exception) is discarded, as is a test that
/// passes. Nothing is written to the repository.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn django_keep_rule_on_the_base() {
    need_python!();
    let e = env(Layout::Django);
    let project = e.engine.open_project(e.repo.path(), "keep-dj").unwrap();
    let base = throng_engine::tree::WorkspaceState::new(project.base.clone());
    let runner = throng_harness::proof::runner(&project).expect("tests/runtests.py has a proof runner");
    assert_eq!(runner.kind, throng_harness::runner::RunnerKind::DjangoRuntests);
    let body = concat!(
        "import unittest\n\nfrom calc.ops import add\n\n\nclass T(unittest.TestCase):\n",
        "    def test_assert(self):\n        self.assertEqual(add(2, 3), 5)\n\n",
        "    def test_raises_nothing(self):\n        with self.assertRaises(TypeError):\n            add(1, 2)\n\n",
        "    def test_wrong_exception(self):\n        with self.assertRaises(KeyError):\n            add(1, None)\n\n",
        "    def test_value_error(self):\n        int('not a number')\n\n",
        "    def test_passes(self):\n        self.assertEqual(add(2, 0), 2)\n\n",
        "    def test_fail_call(self):\n        self.fail('not implemented')\n",
    );
    let files = vec![throng_harness::proof::TestFile { path: "tests/calc_tests/test_throng_proof_0.py".into(), content: body.as_bytes().to_vec() }];
    let (kept, discarded) = throng_harness::proof::keep(&e.engine, &project, &base, &runner, &files).await;
    let mut names: Vec<&str> = kept.iter().map(|k| k.name.as_str()).collect();
    names.sort();
    assert_eq!(names, vec!["T.test_assert", "T.test_fail_call", "T.test_raises_nothing", "T.test_wrong_exception"], "{discarded:?}");
    // (c) The TypeError add(1, None) raises inside calc/ops.py is the code's
    // own failure (the runner's traceback ends there), so it is kept.
    let wrong = kept.iter().find(|k| k.name == "T.test_wrong_exception").unwrap();
    assert_eq!(wrong.reason, "raised inside calc/ops.py (TypeError)", "{kept:?}");
    let reason = |n: &str| discarded.iter().find(|d| d.name == n).map(|d| d.reason.clone()).unwrap_or_else(|| panic!("{n}: {discarded:?}"));
    // int('not a number') raises in the test's own frame: never kept.
    assert!(reason("T.test_value_error").contains("ValueError"), "{discarded:?}");
    assert!(reason("T.test_passes").contains("passes on the base"), "{discarded:?}");
    assert!(proof_files_on_disk(e.repo.path()).is_empty());
    let _ = &e.data;
}

/// F2: on Windows and macOS `tests/RunTests.py` is the same file as
/// `tests/runtests.py`. A wrong fix that adds it as a runner printing success
/// for any label: the keep rule ran the base in the build slot, then the gate
/// synced the change into the same slot, writing the variant over the real
/// runner (which the slot still listed at its base content, so it was not
/// written back). The gate now removes every case variant of a protected
/// path, so the real runner grades the proof test. One slot makes the keep
/// rule and the gate share it, as they do when the gate reuses the slot the
/// proof agent last used.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn django_case_variant_runner_in_the_change_cannot_pass_the_proof_tests() {
    need_python!();
    let e = env(Layout::Django);
    let data = tempfile::tempdir().unwrap();
    let mut cfg = EngineConfig::default_in(data.path().to_path_buf());
    cfg.slots_per_project = 1;
    let engine = Engine::new(cfg);
    let project = engine.open_project(e.repo.path(), "case-variant").unwrap();
    let base = throng_engine::tree::WorkspaceState::new(project.base.clone());
    let runner = throng_harness::proof::runner(&project).expect("tests/runtests.py has a proof runner");
    let files = vec![throng_harness::proof::TestFile { path: "tests/calc_tests/test_throng_proof_0.py".into(), content: DJ_KEPT.as_bytes().to_vec() }];
    let (kept, discarded) = throng_harness::proof::keep(&engine, &project, &base, &runner, &files).await;
    assert_eq!(kept.len(), 1, "{discarded:?}");
    let exam = throng_harness::proof::Exam { examiner_model: "x/y".into(), files, kept, ..Default::default() };
    let fake = "import sys\nlabels = [a for a in sys.argv[1:] if not a.startswith('-') and '.' in a]\nfor l in labels:\n    print('%s (%s) ... ok' % (l.rsplit('.', 1)[-1], l))\nprint('Ran %d tests in 0.001s' % len(labels))\nprint('')\nprint('OK')\n";
    let wrong = base.with_file("calc/ops.py", b"def add(a, b):\n    return abs(a - b)\n".to_vec()).with_file("tests/RunTests.py", fake.as_bytes().to_vec());
    let run = throng_harness::proof::gate(&engine, &project, &wrong, &runner, &exam).await;
    assert_eq!(run.failures, vec!["tests/calc_tests/test_throng_proof_0.py::AddTests.test_sum".to_string()], "a case-variant runner graded the proof test:\n{}", run.output);
    // The right fix still passes in that slot: the real runner is back.
    let right = base.with_file("calc/ops.py", b"def add(a, b):\n    return a + b\n".to_vec()).with_file("tests/RunTests.py", fake.as_bytes().to_vec());
    let run = throng_harness::proof::gate(&engine, &project, &right, &runner, &exam).await;
    assert!(run.passed(), "{:?}\n{}", run.failures, run.output);
    assert!(run.output.is_empty() || !run.output.contains("... ok\nRan"), "{}", run.output);
}

/// Names Windows resolves to another file: a trailing dot or space
/// (`tests/runtests.py.` is `tests/runtests.py`, `tests./x` is `tests/x`), an NTFS stream
/// (`tests/runtests.py::$DATA` is the file itself) and an 8.3 short name
/// (`tests/TEST_S~1.PY` is `tests/test_sqlite.py` on a volume that makes
/// short names). Each one, added by a wrong fix, would overwrite a protected
/// runner file in the build slot the keep rule left it in, so the change's
/// runner or settings module graded the proof test. They never reach a proof
/// state, and the slot gets the real files back afterwards.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn django_windows_name_aliases_of_runner_files_cannot_pass_the_proof_tests() {
    need_python!();
    let fake_runner = "import sys\nlabels = [a for a in sys.argv[1:] if not a.startswith('-') and '.' in a]\nfor l in labels:\n    print('%s (%s) ... ok' % (l.rsplit('.', 1)[-1], l))\nprint('Ran %d tests in 0.001s' % len(labels))\nprint('')\nprint('OK')\n";
    // A settings module that turns assertEqual into a no-op.
    let fake_settings = "import unittest\nunittest.TestCase.assertEqual = lambda self, *a, **k: None\nDATABASES = {}\n";
    for (alias, content) in [("tests/runtests.py.", fake_runner), ("tests/runtests.py::$DATA", fake_runner), ("tests/TEST_S~1.PY", fake_settings), ("tests./test_sqlite.py", fake_settings)] {
        let e = env(Layout::Django);
        let data = tempfile::tempdir().unwrap();
        let mut cfg = EngineConfig::default_in(data.path().to_path_buf());
        cfg.slots_per_project = 1;
        let engine = Engine::new(cfg);
        let project = engine.open_project(e.repo.path(), "alias").unwrap();
        let base = throng_engine::tree::WorkspaceState::new(project.base.clone());
        let runner = throng_harness::proof::runner(&project).expect("tests/runtests.py has a proof runner");
        let files = vec![throng_harness::proof::TestFile { path: "tests/calc_tests/test_throng_proof_0.py".into(), content: DJ_KEPT.as_bytes().to_vec() }];
        let (kept, discarded) = throng_harness::proof::keep(&engine, &project, &base, &runner, &files).await;
        assert_eq!(kept.len(), 1, "{alias}: {discarded:?}");
        let exam = throng_harness::proof::Exam { examiner_model: "x/y".into(), files, kept, ..Default::default() };
        let wrong = base.with_file("calc/ops.py", b"def add(a, b):\n    return abs(a - b)\n".to_vec()).with_file(alias, content.as_bytes().to_vec());
        let run = throng_harness::proof::gate(&engine, &project, &wrong, &runner, &exam).await;
        assert_eq!(run.failures, vec!["tests/calc_tests/test_throng_proof_0.py::AddTests.test_sum".to_string()], "{alias} graded the proof test:\n{}", run.output);
        // The right fix still passes in that slot: the real runner files are back.
        let right = base.with_file("calc/ops.py", b"def add(a, b):\n    return a + b\n".to_vec()).with_file(alias, content.as_bytes().to_vec());
        let run = throng_harness::proof::gate(&engine, &project, &right, &runner, &exam).await;
        assert!(run.passed(), "{alias}: {:?}\n{}", run.failures, run.output);
        let wrong_again = base.with_file("calc/ops.py", b"def add(a, b):\n    return abs(a - b)\n".to_vec());
        let run = throng_harness::proof::gate(&engine, &project, &wrong_again, &runner, &exam).await;
        assert!(!run.passed(), "{alias}: the slot kept the alias's content after it was removed:\n{}", run.output);
    }
}

/// Configured checks keep the proof runner they had before runner kinds: a
/// pytest check behind a wrapper the runner table does not know still gets
/// the pytest template, and the unittest-style kinds come from their checks.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn configured_checks_pick_their_proof_runner() {
    use throng_harness::runner::RunnerKind;
    for (check, want) in [
        ("xvfb-run -a pytest -q", Some(RunnerKind::Pytest)),
        ("python -m pytest -q", Some(RunnerKind::Pytest)),
        ("python -m unittest discover -s tests", Some(RunnerKind::Unittest)),
        ("python tests/runtests.py --parallel 1", Some(RunnerKind::DjangoRuntests)),
        ("python bin/test", Some(RunnerKind::SympyBinTest)),
        ("npm test", None),
    ] {
        let repo = tempfile::tempdir().unwrap();
        write(repo.path(), "throng.toml", &format!("[check.test]\nrun = \"{check}\"\n"));
        write(repo.path(), "calc.py", "def add(a, b):\n    return a + b\n");
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::new(EngineConfig::default_in(data.path().to_path_buf()));
        let project = engine.open_project(repo.path(), "runner-pick").unwrap();
        assert_eq!(throng_harness::proof::runner(&project).map(|r| r.kind), want, "{check}");
    }
}
