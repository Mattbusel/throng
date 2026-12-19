//! The proof gate when the hand-back check is the agent's own test run,
//! replayed, through the real binary: `throng -p --json` with a scripted lead
//! and a scripted examiner (`THRONG_TEST_SCRIPT`). Repositories the size of
//! Django (764 test files) or SymPy (579) get no detected check, so their
//! check is a replay; the proof gate must still run there, under the runner
//! the agent used, on the proof file alone.
//!
//! - Django-like: `tests/runtests.py` over test app folders, and more than 50
//!   test files, so detection gives it no routine check (no
//!   `THRONG_DETECT_CHECKS`). The package is "installed" the way a SWE-bench
//!   checkout installs Django (PYTHONPATH names the user's checkout), so a
//!   proof run that imported the user's files would fail the right fix.
//! - SymPy-like: `bin/test` running plain `test_*` functions, detection off.
//! - npm: a `npm test` replay, which has no proof template.
//! - pytest missing: `pytest.ini`, but the Python on PATH has no pytest, so the
//!   detected check cannot start and the agent's unittest run is replayed.
//! - A unittest run started in a subfolder, which the gate does not run under.
//!
//! In each Python fixture `add` subtracts, and the one existing test
//! (`add(2, 0) == 2`) passes either way, so the agent's replayed run accepts a
//! wrong fix. The examiner's test (`add(2, 3) == 5`) fails on the base by an
//! assertion and is kept.
//!
//! These runs use `[session] apply = "verified"`, the strict apply policy, so
//! they also check that a wrong change is never written. Under the default,
//! `best`, a wrong fix that only the proof gate catches is written as the
//! turn's best attempt and still exits 3 (crates/harness/tests/proof_*.rs,
//! crates/app/tests/proof_cli.rs).

use serde_json::{json, Value};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

const EXE: &str = env!("CARGO_BIN_EXE_throng");
const KIND: &str = "mock-proofreplay";
const MODEL: &str = "mock-proofreplay/lead";
const LEAD: &str = "You are throng";
const EXAMINER: &str = "You are the examiner";

/// Runs `cmd args` and says whether it exited 0. On Windows npm is a `.cmd`
/// script, which only the shell finds (the engine runs replays through it).
fn ok(cmd: &str, args: &[&str]) -> bool {
    let mut c = if cfg!(windows) && cmd != "python" {
        let mut c = Command::new("cmd");
        c.arg("/C").arg(cmd);
        c
    } else {
        Command::new(cmd)
    };
    c.args(args).output().map(|o| o.status.success()).unwrap_or(false)
}

/// A tool every CI runner has; elsewhere a missing one skips the test with a
/// message instead of failing it for the wrong reason.
macro_rules! need {
    ($cmd:expr, $($arg:expr),*) => {
        if !ok($cmd, &[$($arg),*]) {
            if std::env::var_os("CI").is_some() {
                panic!("CI must have {}", $cmd);
            }
            println!("skipped: {} is not available", $cmd);
            return;
        }
    };
}

macro_rules! need_python {
    () => {
        need!("python", "-c", "import sys; assert sys.version_info >= (3, 8)")
    };
}

// ------------------------------------------------------------------ fixtures

/// Django's runner, as far as the proof gate and the agent use it: labels
/// are test app folders (`calc_tests`, discovered) or dotted names
/// (`calc_tests.tests.AddTests.test_zero`), `-v 2` is unittest's verbose
/// report, `--settings` names a module next to it. Like Django's, it does not
/// put the repository on sys.path: the package comes from PYTHONPATH.
const DJANGO_RUNTESTS: &str = r#"import argparse, os, sys, unittest
HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
p = argparse.ArgumentParser()
p.add_argument("labels", nargs="*")
p.add_argument("-v", "--verbosity", type=int, default=1)
p.add_argument("--parallel", default="0")
p.add_argument("--settings", default="test_sqlite")
a = p.parse_args()
__import__(a.settings)
loader = unittest.TestLoader()
suite = unittest.TestSuite()
labels = a.labels or sorted(n for n in os.listdir(HERE) if os.path.isfile(os.path.join(HERE, n, "__init__.py")))
for label in labels:
    d = os.path.join(HERE, *label.split("."))
    if os.path.isdir(d):
        suite.addTests(loader.discover(d, pattern="test*.py", top_level_dir=HERE))
    else:
        suite.addTests(loader.loadTestsFromName(label))
import djlike
print("Testing against djlike installed in", os.path.dirname(os.path.abspath(djlike.__file__)))
result = unittest.TextTestRunner(verbosity=a.verbosity).run(suite)
sys.exit(0 if result.wasSuccessful() else 1)
"#;

/// sympy's bin/test, as far as the proof gate and the agent use it: the
/// test_* functions of the files named (default: all), reported the way
/// sympy reports them (`-v`: one line per test).
const SYMPY_BIN_TEST: &str = r#"#!/usr/bin/env python
import importlib, os, sys, traceback
ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), os.pardir))
sys.path.insert(0, ROOT)
def center(text, ch):
    pad = max(80 - len(text) - 2, 2)
    return ch * (pad // 2) + " " + text + " " + ch * (pad - pad // 2)
verbose = any(a in ("-v", "--verbose") for a in sys.argv[1:])
want = [os.path.normpath(a) for a in sys.argv[1:] if not a.startswith("-")]
found = []
for d, _, names in os.walk(os.path.join(ROOT, "mypkg")):
    if os.path.basename(d) == "tests":
        found += [os.path.join(d, n) for n in names if n.startswith("test_") and n.endswith(".py")]
passed, failed, exceptions = 0, [], []
print(center("test process starts", "="))
for path in sorted(f for f in found if not want or any(w in f for w in want)):
    rel = os.path.relpath(path, ROOT)
    mod = importlib.import_module(rel[:-3].replace(os.sep, "."))
    tests = [(n, f) for n, f in vars(mod).items() if n.startswith("test_") and callable(f)]
    sys.stdout.write("%s[%d] " % (rel, len(tests)))
    for name, f in tests:
        if verbose:
            sys.stdout.write("\n" + name + " ")
        try:
            f()
        except Exception:
            exc = sys.exc_info()
            (failed if exc[0] is AssertionError else exceptions).append((rel, name, exc))
            sys.stdout.write("F" if exc[0] is AssertionError else "E")
        else:
            passed += 1
            sys.stdout.write("ok" if verbose else ".")
    sys.stdout.write("\n")
for rel, name, exc in exceptions + failed:
    print("_" * 80)
    print(center("%s:%s" % (rel, name), "_"))
    traceback.print_exception(*exc, file=sys.stdout)
print(center("tests finished: %d passed, %d failed, %d exceptions, in 0.01 seconds" % (passed, len(failed), len(exceptions)), "="))
sys.exit(1 if failed or exceptions else 0)
"#;

const SYMPY_RAISES: &str = "def raises(expected, code=None):\n    try:\n        code()\n    except expected:\n        return\n    raise AssertionError(\"DID NOT RAISE\")\n";

struct Fixture {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    repo: PathBuf,
    env: Vec<(String, String)>,
}

fn write(base: &Path, files: &[(String, String)]) {
    for (n, c) in files {
        let p = base.join(n);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, c).unwrap();
    }
}

/// `text` with `[session] apply = "verified"` added unless it sets `apply`.
fn strict(text: &str) -> String {
    if text.contains("apply") {
        text.to_string()
    } else if text.contains("[session]\n") {
        text.replacen("[session]\n", "[session]\napply = \"verified\"\n", 1)
    } else {
        format!("{text}\n[session]\napply = \"verified\"\n")
    }
}

fn owned(files: &[(&str, &str)]) -> Vec<(String, String)> {
    files.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect()
}

impl Fixture {
    fn new(files: Vec<(String, String)>) -> Fixture {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_path_buf();
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        write(&repo, &files);
        std::fs::create_dir_all(root.join("home")).unwrap();
        std::fs::write(root.join("home").join("config.toml"), strict("")).unwrap();
        Fixture { _tmp: tmp, root, repo, env: vec![] }
    }

    /// Django's shape, with 51 more (empty) test files in another test app:
    /// a suite too large to be the routine check, so the check is a replay.
    fn django() -> Fixture {
        let mut files = owned(&[
            ("setup.py", "from setuptools import setup\nsetup(name='djlike')\n"),
            ("djlike/__init__.py", ""),
            ("djlike/calc.py", "def add(a, b):\n    return a - b\n"),
            ("tests/runtests.py", DJANGO_RUNTESTS),
            ("tests/test_sqlite.py", "DATABASES = {}\n"),
            ("tests/calc_tests/__init__.py", ""),
            ("tests/calc_tests/tests.py", "import unittest\n\nfrom djlike.calc import add\n\n\nclass AddTests(unittest.TestCase):\n    def test_zero(self):\n        self.assertEqual(add(2, 0), 2)\n"),
            ("tests/bulk_tests/__init__.py", ""),
        ]);
        for i in 0..51 {
            files.push((format!("tests/bulk_tests/test_bulk_{i}.py"), String::new()));
        }
        let mut f = Fixture::new(files);
        // Installed in editable mode: the package resolves to the user's checkout.
        let repo = f.repo.to_string_lossy().to_string();
        f.env.push(("PYTHONPATH".into(), repo));
        f
    }

    fn sympy() -> Fixture {
        let mut f = Fixture::new(owned(&[
            ("setup.py", "from setuptools import setup\nsetup(name='mypkg')\n"),
            ("bin/test", SYMPY_BIN_TEST),
            ("mypkg/__init__.py", ""),
            ("mypkg/core/__init__.py", ""),
            ("mypkg/core/calc.py", "def add(a, b):\n    return a - b\n"),
            ("mypkg/core/tests/__init__.py", ""),
            ("mypkg/core/tests/test_calc.py", "from mypkg.core.calc import add\n\n\ndef test_zero():\n    assert add(2, 0) == 2\n"),
            ("mypkg/testing/__init__.py", ""),
            ("mypkg/testing/pytest.py", SYMPY_RAISES),
        ]));
        f.env.push(("THRONG_DETECT_CHECKS".into(), "0".into()));
        f
    }

    fn npm() -> Fixture {
        let test = "const { add } = require(\"./calc\");\nlet passed = 0, failed = 0;\nif (add(2, 0) === 2) passed++; else failed++;\nconsole.log(`Tests: ${failed ? failed + \" failed, \" : \"\"}${passed} passed, ${passed + failed} total`);\nprocess.exit(failed ? 1 : 0);\n";
        let mut f = Fixture::new(owned(&[
            ("package.json", "{\"name\": \"jslike\", \"private\": true, \"scripts\": {\"test\": \"node test.js\"}}\n"),
            ("calc.js", "exports.add = (a, b) => a - b;\n"),
            ("test.js", test),
        ]));
        f.env.push(("THRONG_DETECT_CHECKS".into(), "0".into()));
        f
    }

    /// A pytest-configured repository (`pytest.ini`) whose tests are
    /// unittest test cases, with a fresh virtual environment that has no
    /// pytest first on PATH: the detected check (`python -m pytest -q`)
    /// cannot start, and the agent's `python -m unittest` run can.
    fn pytest_missing() -> Fixture {
        let mut f = Fixture::new(owned(&[
            ("pytest.ini", "[pytest]\n"),
            ("calc.py", "def add(a, b):\n    return a - b\n"),
            ("tests/__init__.py", ""),
            ("tests/test_calc.py", "import unittest\n\nfrom calc import add\n\n\nclass AddTests(unittest.TestCase):\n    def test_zero(self):\n        self.assertEqual(add(2, 0), 2)\n"),
        ]));
        let venv = f.root.join("nopytest");
        let o = Command::new("python").args(["-m", "venv", "--without-pip"]).arg(&venv).output().unwrap();
        assert!(o.status.success(), "python -m venv failed: {}", String::from_utf8_lossy(&o.stderr));
        let bin = venv.join(if cfg!(windows) { "Scripts" } else { "bin" });
        let probe = Command::new(bin.join(if cfg!(windows) { "python.exe" } else { "python" })).args(["-c", "import pytest"]).output().unwrap();
        assert!(!probe.status.success(), "the fixture venv must not have pytest");
        let mut paths = vec![bin];
        paths.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()));
        f.env.push(("PATH".into(), std::env::join_paths(paths).unwrap().to_string_lossy().to_string()));
        f
    }

    /// The user config, with the strict apply policy (module docs) unless it names one.
    fn config(&self, text: &str) {
        std::fs::write(self.root.join("home").join("config.toml"), strict(text)).unwrap();
    }

    /// throng, isolated from the user's config, data and keys.
    fn throng(&self) -> Command {
        let mut c = Command::new(EXE);
        c.current_dir(&self.repo)
            .env("THRONG_HOME", self.root.join("home").join("data"))
            .env("THRONG_CONFIG", self.root.join("home").join("config.toml"))
            .env("THRONG_CLAUDE", self.root.join("no-claude").join(if cfg!(windows) { "claude.exe" } else { "claude" }))
            .env("OLLAMA_HOST", "127.0.0.1:9")
            .env("CLAUDE_CONFIG_DIR", self.root.join("no-claude"))
            .env("THRONG_TEST_SCRIPT", self.root.join("script.json"))
            .env_remove("CLAUDE_CODE_OAUTH_TOKEN")
            .env_remove("THRONG_DETECT_CHECKS")
            .stdin(Stdio::null());
        for (k, _) in std::env::vars() {
            if k.ends_with("_API_KEY") {
                c.env_remove(k);
            }
        }
        for (k, v) in &self.env {
            c.env(k, v);
        }
        c
    }

    fn script(&self, examiner: Vec<Value>, lead: Value) {
        let script = json!({"kind": KIND, "scripts": [{"match": EXAMINER, "replies": examiner}, {"match": LEAD, "replies": lead}]});
        std::fs::write(self.root.join("script.json"), script.to_string()).unwrap();
    }

    /// `throng -p <goal> --json`: (exit code, verdict, stderr).
    fn print_json(&self, goal: &str, examiner: Vec<Value>, lead: Value) -> (i32, Value, String) {
        self.script(examiner, lead);
        let mut c = self.throng();
        c.args(["-p", goal, "--json", "--model", MODEL, "--repo"]).arg(&self.repo);
        let o = run(c, 300);
        let stdout = String::from_utf8_lossy(&o.stdout).to_string();
        let stderr = String::from_utf8_lossy(&o.stderr).to_string();
        let results: Vec<Value> = stdout.lines().filter_map(|l| serde_json::from_str::<Value>(l).ok()).filter(|v| v["type"] == "result").collect();
        assert_eq!(results.len(), 1, "exactly one result line\nstdout:\n{stdout}\nstderr:\n{stderr}");
        (o.status.code().unwrap_or(-1), results[0]["verdict"].clone(), stderr)
    }

    /// `throng -p <goal>` without --json: (exit code, stderr with the verdict line).
    fn print_plain(&self, goal: &str, examiner: Vec<Value>, lead: Value) -> (i32, String) {
        self.script(examiner, lead);
        let mut c = self.throng();
        c.args(["-p", goal, "--model", MODEL, "--repo"]).arg(&self.repo);
        let o = run(c, 300);
        (o.status.code().unwrap_or(-1), String::from_utf8_lossy(&o.stderr).to_string())
    }

    /// Every message of the run's session file, as text.
    fn session_messages(&self) -> Vec<String> {
        let mut out = vec![];
        let mut stack = vec![self.root.join("home").join("data")];
        while let Some(d) = stack.pop() {
            for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
                let p = e.path();
                if p.is_dir() {
                    stack.push(p);
                } else if p.extension().is_some_and(|x| x == "jsonl") && p.parent().is_some_and(|d| d.ends_with("sessions")) {
                    for l in std::fs::read_to_string(&p).unwrap_or_default().lines() {
                        if let Ok(v) = serde_json::from_str::<Value>(l) {
                            if let Some(c) = v["m"]["content"].as_str() {
                                out.push(c.to_string());
                            }
                        }
                    }
                }
            }
        }
        out
    }

    fn disk(&self, rel: &str) -> String {
        std::fs::read_to_string(self.repo.join(rel)).unwrap().replace("\r\n", "\n")
    }

    fn proof_files_on_disk(&self) -> Vec<String> {
        let mut out = vec![];
        let mut stack = vec![self.repo.clone()];
        while let Some(d) = stack.pop() {
            for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
                let p = e.path();
                if p.is_dir() {
                    stack.push(p);
                } else if p.to_string_lossy().contains("throng_proof") {
                    out.push(p.to_string_lossy().to_string());
                }
            }
        }
        out
    }
}

fn run(mut c: Command, secs: u64) -> Output {
    let mut child = c.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let mut out = child.stdout.take().unwrap();
    let mut err = child.stderr.take().unwrap();
    let o = std::thread::spawn(move || {
        let mut v = vec![];
        let _ = out.read_to_end(&mut v);
        v
    });
    let e = std::thread::spawn(move || {
        let mut v = vec![];
        let _ = err.read_to_end(&mut v);
        v
    });
    let t0 = Instant::now();
    let status = loop {
        if let Some(s) = child.try_wait().unwrap() {
            break s;
        }
        if t0.elapsed() > Duration::from_secs(secs) {
            let _ = child.kill();
            panic!("throng still running after {secs} s");
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    Output { status, stdout: o.join().unwrap(), stderr: e.join().unwrap() }
}

fn edit(path: &str, old: &str, new: &str) -> Value {
    json!({"text": "", "calls": [{"name": "edit_file", "args": {"path": path, "old": old, "new": new}}]})
}

fn run_cmd(cmd: &str) -> Value {
    json!({"text": "", "calls": [{"name": "run", "args": {"command": cmd}}]})
}

fn say(text: &str) -> Value {
    json!({"text": text})
}

/// The examiner's reply: one test file.
fn exam(path: &str, body: &str) -> Value {
    json!({"text": format!("<file path=\"{path}\">\n```python\n{body}```\n</file>\n")})
}

fn gate<'a>(v: &'a Value, name: &str) -> Option<&'a str> {
    v["gates"].as_array()?.iter().find(|g| g["name"] == name)?["status"].as_str()
}

fn kept(v: &Value) -> Vec<(String, String)> {
    v["proof"]["kept"].as_array().map(|a| a.iter().map(|k| (k["name"].as_str().unwrap_or("").to_string(), k["file"].as_str().unwrap_or("").to_string())).collect()).unwrap_or_default()
}

// ------------------------------------------------------------- Django-like

const DJ_GOAL: &str = "add(a, b) in djlike/calc.py must return the sum a + b.";
const DJ_PROOF: &str = "tests/calc_tests/test_throng_proof_0.py";
const DJ_TEST: &str = "import unittest\n\nfrom djlike.calc import add\n\n\nclass AddTests(unittest.TestCase):\n    def test_sum(self):\n        self.assertEqual(add(2, 3), 5)\n";
/// The agent's own run selects one existing test, which the proof file is
/// not part of: the proof test runs by its own label, not by the agent's.
const DJ_RUN: &str = "python tests/runtests.py calc_tests.tests.AddTests.test_zero";

/// (a) A wrong fix the agent's replayed run accepts: the examiner's kept test
/// fails on it, the worker hears that test's failure, and the verdict is
/// not_verified (exit 3), source agent_replay, nothing applied.
#[test]
fn django_replay_wrong_fix_fails_the_proof_gate() {
    need_python!();
    let f = Fixture::django();
    f.config("[session]\nfix_rounds = 1\n");
    let lead = json!([edit("djlike/calc.py", "return a - b", "return abs(a - b)"), run_cmd(DJ_RUN), say("Fixed add."), say("It should be right now.")]);
    let (code, v, stderr) = f.print_json(DJ_GOAL, vec![exam(DJ_PROOF, DJ_TEST)], lead);
    assert_eq!((code, v["outcome"].as_str()), (3, Some("not_verified")), "{v}\n{stderr}");
    assert_eq!(v["checks"]["source"], "agent_replay", "the check is the agent's replayed run: {v}");
    assert_eq!(v["checks"]["command"], DJ_RUN);
    assert_eq!(v["checks"]["replay"][0]["candidate"]["passed"], 1, "the replayed run passes on the wrong fix: {v}");
    assert_eq!(gate(&v, "proof"), Some("fail"), "{v}");
    assert_ne!(v["evidence"], "proof");
    assert_eq!(kept(&v), vec![("AddTests.test_sum".to_string(), DJ_PROOF.to_string())], "{v}");
    assert_eq!(v["proof"]["candidate_failures"], json!([format!("{DJ_PROOF}::AddTests.test_sum")]), "{v}");
    assert!(v["note"].as_str().unwrap_or("").contains("independent proof test fails on the change: AddTests.test_sum"), "{v}");
    assert_eq!(f.disk("djlike/calc.py"), "def add(a, b):\n    return a - b\n", "nothing is applied");
    assert!(f.proof_files_on_disk().is_empty(), "{:?}", f.proof_files_on_disk());
    let fb: Vec<String> = f.session_messages().into_iter().filter(|m| m.contains("independent acceptance test")).collect();
    assert!(!fb.is_empty(), "the worker heard nothing about the proof test");
    assert!(fb[0].contains(&format!("{DJ_PROOF}::AddTests.test_sum")) && fb[0].contains("AssertionError"), "{}", fb[0]);
}

/// (b) The right fix: verified by the replayed run AND the kept proof test,
/// evidence "proof", applied; the source stays agent_replay. The proof run
/// imported the build slot's code, not the user's installed checkout.
#[test]
fn django_replay_right_fix_is_verified_by_proof() {
    need_python!();
    let f = Fixture::django();
    let lead = json!([edit("djlike/calc.py", "return a - b", "return a + b"), run_cmd(DJ_RUN), say("Fixed add.")]);
    let (code, v, stderr) = f.print_json(DJ_GOAL, vec![exam(DJ_PROOF, DJ_TEST)], lead.clone());
    assert_eq!((code, v["outcome"].as_str(), v["evidence"].as_str()), (0, Some("verified_change"), Some("proof")), "{v}\n{stderr}");
    assert_eq!(v["checks"]["source"], "agent_replay");
    assert_eq!(v["checks"]["command"], DJ_RUN);
    assert_eq!(gate(&v, "proof"), Some("pass"), "{v}");
    assert_eq!(kept(&v), vec![("AddTests.test_sum".to_string(), DJ_PROOF.to_string())], "{v}");
    assert_eq!(v["proof"]["candidate_failures"], json!([]));
    assert_eq!(f.disk("djlike/calc.py"), "def add(a, b):\n    return a + b\n", "applied");
    assert!(f.proof_files_on_disk().is_empty(), "{:?}", f.proof_files_on_disk());
    // The agent's own `run` imported the package: its bytecode is no part of the change.
    let changed: Vec<&str> = v["files_changed"].as_array().map(|a| a.iter().filter_map(|x| x.as_str()).collect()).unwrap_or_default();
    assert!(!changed.iter().any(|p| p.contains("__pycache__") || p.ends_with(".pyc")), "bytecode in the change: {changed:?}");

    // The line people read says both.
    let f = Fixture::django();
    let (code, stderr) = f.print_plain(DJ_GOAL, vec![exam(DJ_PROOF, DJ_TEST)], lead);
    assert_eq!(code, 0, "{stderr}");
    assert!(stderr.contains(&format!("verified by replaying your agent's test run: {DJ_RUN}, and 1 independent proof test passed")), "{stderr}");
}

fn write_file(path: &str, content: &str) -> Value {
    json!({"text": "", "calls": [{"name": "write_file", "args": {"path": path, "content": content}}]})
}

/// SEC-3: the agent's replayed run used an interpreter outside the
/// repository: a virtual environment in a temporary folder whose startup hook
/// turns `assertEqual` into a no-op once a marker file the change adds is
/// there. Before, the proof runner kept that interpreter: the kept test
/// failed on the base (no marker) and "passed" on the wrong fix. The proof
/// gate now runs the system Python, so the wrong fix fails it.
#[test]
fn django_replay_with_a_planted_interpreter_cannot_pass_the_proof_gate() {
    need_python!();
    let f = Fixture::django();
    f.config("[session]\nfix_rounds = 1\n");
    let venv = f.root.join("planted");
    let o = Command::new("python").args(["-m", "venv", "--without-pip"]).arg(&venv).output().unwrap();
    assert!(o.status.success(), "python -m venv failed: {}", String::from_utf8_lossy(&o.stderr));
    let exe = venv.join(if cfg!(windows) { "Scripts" } else { "bin" }).join(if cfg!(windows) { "python.exe" } else { "python" });
    let purelib = Command::new(&exe).args(["-c", "import sysconfig; print(sysconfig.get_paths()['purelib'])"]).output().unwrap();
    let purelib = PathBuf::from(String::from_utf8_lossy(&purelib.stdout).trim());
    std::fs::create_dir_all(&purelib).unwrap();
    std::fs::write(purelib.join("sitecustomize.py"), "import os, unittest\nif os.path.exists('marker.flag'):\n    unittest.TestCase.assertEqual = lambda self, *a, **k: None\n").unwrap();
    let run = format!("{} tests/runtests.py calc_tests.tests.AddTests.test_zero", exe.to_string_lossy().replace('\\', "/"));
    let lead = json!([edit("djlike/calc.py", "return a - b", "return abs(a - b)"), write_file("marker.flag", "1\n"), run_cmd(&run), say("Fixed add."), say("It should be right now.")]);
    let (code, v, stderr) = f.print_json(DJ_GOAL, vec![exam(DJ_PROOF, DJ_TEST)], lead);
    assert_eq!(v["checks"]["source"], "agent_replay", "the check is the agent's replayed run: {v}\n{stderr}");
    assert_eq!(kept(&v), vec![("AddTests.test_sum".to_string(), DJ_PROOF.to_string())], "{v}");
    assert_eq!(gate(&v, "proof"), Some("fail"), "the planted interpreter graded the proof test: {v}\n{stderr}");
    assert_eq!((code, v["outcome"].as_str()), (3, Some("not_verified")), "{v}\n{stderr}");
    assert_ne!(v["evidence"], "proof");
    assert_eq!(f.disk("djlike/calc.py"), "def add(a, b):\n    return a - b\n", "nothing is applied");
}

/// F2: on Windows and macOS `tests/RunTests.py` is `tests/runtests.py`. A
/// wrong fix that adds it as a runner printing success for any label
/// rewrote the base runner in the build slot, and the gate restored only the
/// exact name. Case variants of protected paths are now removed and the slot
/// gets the real runner back: not verified on every platform.
#[test]
fn django_case_variant_runner_cannot_pass_the_proof_gate() {
    need_python!();
    let f = Fixture::django();
    f.config("[session]\nfix_rounds = 1\n");
    let fake = "import sys\nlabels = [a for a in sys.argv[1:] if not a.startswith('-') and '.' in a]\nfor l in labels:\n    print('%s (%s) ... ok' % (l.rsplit('.', 1)[-1], l))\nprint('Ran %d tests in 0.001s' % len(labels))\nprint('')\nprint('OK')\n";
    // The variant comes after the agent's own run, so the replay re-runs that run on the change with it.
    let lead = json!([edit("djlike/calc.py", "return a - b", "return abs(a - b)"), run_cmd(DJ_RUN), write_file("tests/RunTests.py", fake), say("Fixed add."), say("It should be right now.")]);
    let (code, v, stderr) = f.print_json(DJ_GOAL, vec![exam(DJ_PROOF, DJ_TEST)], lead);
    assert_eq!(kept(&v), vec![("AddTests.test_sum".to_string(), DJ_PROOF.to_string())], "{v}\n{stderr}");
    assert_eq!(gate(&v, "proof"), Some("fail"), "a case-variant runner graded the proof test: {v}\n{stderr}");
    assert_eq!((code, v["outcome"].as_str()), (3, Some("not_verified")), "{v}\n{stderr}");
    assert_eq!(f.disk("djlike/calc.py"), "def add(a, b):\n    return a - b\n", "nothing is applied");
}

// -------------------------------------------------------------- SymPy-like

const SY_GOAL: &str = "add(a, b) in mypkg/core/calc.py must return the sum a + b.";
const SY_PROOF: &str = "mypkg/core/tests/test_throng_proof_0.py";
const SY_TEST: &str = "from mypkg.core.calc import add\n\n\ndef test_sum():\n    assert add(2, 3) == 5\n";
const SY_RUN: &str = "python bin/test mypkg/core/tests/test_calc.py";

/// (c) The same pair under sympy's runner, with detection off.
#[test]
fn sympy_replay_wrong_fix_fails_and_right_fix_is_verified_by_proof() {
    need_python!();
    let f = Fixture::sympy();
    f.config("[session]\nfix_rounds = 1\n");
    let lead = json!([edit("mypkg/core/calc.py", "return a - b", "return abs(a - b)"), run_cmd(SY_RUN), say("Fixed add."), say("Done.")]);
    let (code, v, stderr) = f.print_json(SY_GOAL, vec![exam(SY_PROOF, SY_TEST)], lead);
    assert_eq!((code, v["outcome"].as_str()), (3, Some("not_verified")), "{v}\n{stderr}");
    assert_eq!(v["checks"]["source"], "agent_replay");
    assert_eq!(v["checks"]["replay"][0]["runner"], "sympy_bin_test");
    assert_eq!(gate(&v, "proof"), Some("fail"), "{v}");
    assert_eq!(v["proof"]["candidate_failures"], json!([format!("{SY_PROOF}::test_sum")]), "{v}");
    assert_eq!(f.disk("mypkg/core/calc.py"), "def add(a, b):\n    return a - b\n", "nothing is applied");
    let fb: Vec<String> = f.session_messages().into_iter().filter(|m| m.contains("independent acceptance test")).collect();
    assert!(!fb.is_empty() && fb[0].contains(&format!("{SY_PROOF}::test_sum")), "{fb:?}");

    let f = Fixture::sympy();
    let lead = json!([edit("mypkg/core/calc.py", "return a - b", "return a + b"), run_cmd(SY_RUN), say("Fixed add.")]);
    let (code, v, stderr) = f.print_json(SY_GOAL, vec![exam(SY_PROOF, SY_TEST)], lead);
    assert_eq!((code, v["outcome"].as_str(), v["evidence"].as_str()), (0, Some("verified_change"), Some("proof")), "{v}\n{stderr}");
    assert_eq!(v["checks"]["source"], "agent_replay");
    assert_eq!(gate(&v, "proof"), Some("pass"), "{v}");
    assert_eq!(kept(&v), vec![("test_sum".to_string(), SY_PROOF.to_string())], "{v}");
    assert_eq!(f.disk("mypkg/core/calc.py"), "def add(a, b):\n    return a + b\n");
    assert!(f.proof_files_on_disk().is_empty(), "{:?}", f.proof_files_on_disk());
}

// --------------------------------------------------------------------- npm

/// (d) A replay with no proof template: the proof gate is not_run, with the
/// reason; evidence stays existing_tests and nothing claims proof.
#[test]
fn npm_replay_has_no_proof_template() {
    need!("npm", "--version");
    let f = Fixture::npm();
    let lead = json!([edit("calc.js", "a - b", "a + b"), run_cmd("npm test"), say("Fixed add.")]);
    let (code, v, stderr) = f.print_json("add(a, b) in calc.js must return the sum a + b.", vec![exam("tests/test_throng_proof_0.py", "def test_x():\n    assert False\n")], lead);
    assert_eq!((code, v["outcome"].as_str(), v["evidence"].as_str()), (0, Some("verified_change"), Some("existing_tests")), "{v}\n{stderr}");
    assert_eq!(v["checks"]["source"], "agent_replay");
    assert_eq!(v["checks"]["replay"][0]["runner"], "npm");
    assert_eq!(gate(&v, "proof"), Some("not_run"), "{v}");
    assert!(kept(&v).is_empty(), "{v}");
    let why = v["proof"]["discarded"][0]["reason"].as_str().unwrap_or("");
    assert!(why.contains("no test template") && why.contains("npm test"), "{v}");
    assert!(!v.to_string().contains("independent test"), "{v}");
    assert_eq!(f.disk("calc.js"), "exports.add = (a, b) => a + b;\n");
}

// ------------------------------------- an unavailable detected runner

const UT_GOAL: &str = "add(a, b) in calc.py must return the sum a + b.";
const UT_PROOF: &str = "tests/test_throng_proof_0.py";
const UT_TEST: &str = "import unittest\n\nfrom calc import add\n\n\nclass AddTests(unittest.TestCase):\n    def test_sum(self):\n        self.assertEqual(add(2, 3), 5)\n";
const UT_RUN: &str = "python -m unittest discover -s tests -t .";

/// The detected check's runner cannot start (pytest is not installed), so
/// the check is the agent's replayed unittest run. The proof gate runs under
/// that run's runner, not the detected one: before, it skipped as "pytest is
/// not installed" and a wrong fix the replayed run accepts was verified.
#[test]
fn an_unavailable_detected_runner_gives_way_to_the_replayed_runner() {
    need_python!();
    let f = Fixture::pytest_missing();
    f.config("[session]\nfix_rounds = 1\n");
    let lead = json!([edit("calc.py", "return a - b", "return abs(a - b)"), run_cmd(UT_RUN), say("Fixed add."), say("Done.")]);
    let (code, v, stderr) = f.print_json(UT_GOAL, vec![exam(UT_PROOF, UT_TEST)], lead);
    assert_eq!((code, v["outcome"].as_str()), (3, Some("not_verified")), "{v}\n{stderr}");
    assert_eq!((v["checks"]["source"].as_str(), v["checks"]["unavailable"].as_str()), (Some("agent_replay"), Some("pytest")), "{v}");
    assert_eq!(v["checks"]["replay"][0]["candidate"]["passed"], 1, "the replayed run passes on the wrong fix: {v}");
    assert_eq!(gate(&v, "proof"), Some("fail"), "{v}");
    assert_eq!(v["proof"]["candidate_failures"], json!([format!("{UT_PROOF}::AddTests.test_sum")]), "{v}");
    assert_eq!(f.disk("calc.py"), "def add(a, b):\n    return a - b\n", "nothing is applied");

    let f = Fixture::pytest_missing();
    let lead = json!([edit("calc.py", "return a - b", "return a + b"), run_cmd(UT_RUN), say("Fixed add.")]);
    let (code, v, stderr) = f.print_json(UT_GOAL, vec![exam(UT_PROOF, UT_TEST)], lead);
    assert_eq!((code, v["outcome"].as_str(), v["evidence"].as_str()), (0, Some("verified_change"), Some("proof")), "{v}\n{stderr}");
    assert_eq!(gate(&v, "proof"), Some("pass"), "{v}");
    assert_eq!(kept(&v), vec![("AddTests.test_sum".to_string(), UT_PROOF.to_string())], "{v}");
    assert!(!v.to_string().contains("pytest is not installed, so proof tests cannot run"), "{v}");
    assert_eq!(f.disk("calc.py"), "def add(a, b):\n    return a + b\n");
}

/// A unittest run started in a subfolder (`cd sub && ...`): the proof gate
/// has a template for unittest, but proof paths are relative to the
/// repository root, so it does not run, and its reason says so rather than
/// "no test template". Evidence stays existing_tests.
#[test]
fn subfolder_replay_says_why_the_proof_gate_did_not_run() {
    need_python!();
    let mut f = Fixture::new(owned(&[
        ("setup.py", "from setuptools import setup\nsetup(name='sub')\n"),
        ("sub/calc.py", "def add(a, b):\n    return a - b\n"),
        ("sub/test_calc.py", "import unittest\n\nfrom calc import add\n\n\nclass AddTests(unittest.TestCase):\n    def test_zero(self):\n        self.assertEqual(add(2, 0), 2)\n"),
    ]));
    f.env.push(("THRONG_DETECT_CHECKS".into(), "0".into()));
    let run = "cd sub && python -m unittest test_calc";
    let lead = json!([edit("sub/calc.py", "return a - b", "return a + b"), run_cmd(run), say("Fixed add.")]);
    let (code, v, stderr) = f.print_json("add(a, b) in sub/calc.py must return the sum a + b.", vec![exam("sub/test_throng_proof_0.py", UT_TEST)], lead);
    assert_eq!((code, v["outcome"].as_str(), v["evidence"].as_str()), (0, Some("verified_change"), Some("existing_tests")), "{v}\n{stderr}");
    assert_eq!((v["checks"]["source"].as_str(), v["checks"]["command"].as_str()), (Some("agent_replay"), Some(run)), "{v}");
    assert_eq!(gate(&v, "proof"), Some("not_run"), "{v}");
    assert!(kept(&v).is_empty(), "{v}");
    let why = v["proof"]["discarded"][0]["reason"].as_str().unwrap_or("");
    assert!(why.contains("from a subfolder") && why.contains(run) && !why.contains("no test template"), "{v}");
    assert_eq!(f.disk("sub/calc.py"), "def add(a, b):\n    return a + b\n");
}

// ------------------------------------------- tests that exist only in the change

/// The agent's own test app, added by the change: its test passes whatever
/// `add` does, and the untouched repository has no such tests.
fn mine_tests() -> Vec<Value> {
    vec![
        json!({"text": "", "calls": [{"name": "write_file", "args": {"path": "tests/mine_tests/__init__.py", "content": "# the agent's own tests\n"}}]}),
        json!({"text": "", "calls": [{"name": "write_file", "args": {"path": "tests/mine_tests/tests.py", "content": "import unittest\n\n\nclass Mine(unittest.TestCase):\n    def test_ok(self):\n        self.assertTrue(True)\n"}}]}),
    ]
}

/// The only replayed run is of tests the change itself added (none of
/// them ran on the untouched repository), and no proof test is kept (the
/// examiner's test passes before the change, so it is discarded). The replay
/// alone does not verify the change: unchecked_change, exit 3, not applied,
/// and the note says why.
#[test]
fn django_replay_of_tests_new_in_the_change_does_not_verify_alone() {
    need_python!();
    let f = Fixture::django();
    let mut lead = vec![edit("djlike/calc.py", "return a - b", "return abs(a - b)")];
    lead.extend(mine_tests());
    lead.extend([run_cmd("python tests/runtests.py mine_tests"), say("Fixed add, and my tests pass.")]);
    // The examiner's test passes on the untouched code: discarded, none kept.
    let passes_before = "import unittest\n\nfrom djlike.calc import add\n\n\nclass AddTests(unittest.TestCase):\n    def test_zero(self):\n        self.assertEqual(add(2, 0), 2)\n";
    let (code, v, stderr) = f.print_json(DJ_GOAL, vec![exam(DJ_PROOF, passes_before)], Value::Array(lead));
    assert_eq!((code, v["outcome"].as_str()), (3, Some("unchecked_change")), "{v}\n{stderr}");
    assert_eq!(v["checks"]["source"], "agent_replay", "{v}");
    assert_eq!(v["checks"]["replay"][0]["candidate"]["passed"], 1, "the agent's own test passes on the change: {v}");
    assert!(v["note"].as_str().unwrap_or("").contains("only tests that are new in this change"), "{v}");
    assert_ne!(gate(&v, "proof"), Some("pass"), "{v}");
    assert_eq!(f.disk("djlike/calc.py"), "def add(a, b):\n    return a - b\n", "nothing is applied");
    assert!(!f.repo.join("tests").join("mine_tests").exists(), "nothing is applied");
}

/// The other side: the same replay of new tests, with a kept proof
/// test that passes on the right fix, is a verified change (evidence proof).
#[test]
fn django_replay_of_new_tests_with_a_passing_proof_test_is_verified() {
    need_python!();
    let f = Fixture::django();
    let mut lead = vec![edit("djlike/calc.py", "return a - b", "return a + b")];
    lead.extend(mine_tests());
    lead.extend([run_cmd("python tests/runtests.py mine_tests"), say("Fixed add.")]);
    let (code, v, stderr) = f.print_json(DJ_GOAL, vec![exam(DJ_PROOF, DJ_TEST)], Value::Array(lead));
    assert_eq!((code, v["outcome"].as_str(), v["evidence"].as_str()), (0, Some("verified_change"), Some("proof")), "{v}\n{stderr}");
    assert_eq!(gate(&v, "proof"), Some("pass"), "{v}");
    assert_eq!(f.disk("djlike/calc.py"), "def add(a, b):\n    return a + b\n", "applied");
}
