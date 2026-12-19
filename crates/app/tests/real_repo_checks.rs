//! Checks that work on real repositories, through the real binary:
//! `throng -p --json` with a scripted lead (`THRONG_TEST_SCRIPT`) on three
//! fixture shapes measured on SWE-bench Verified tasks:
//!
//! - Django-like: a `package.json` whose test script runs a linter that is
//!   not installed, and Python's own runner in `tests/runtests.py`.
//! - SymPy-like: the project's runner is `bin/test`, and the Python on PATH
//!   has no pytest.
//! - pytest-missing: a repository configured for pytest whose Python has no
//!   pytest.
//!
//! "No pytest" is real: those runs put a fresh virtual environment without
//! pytest first on PATH. The Django-like package is "installed" the way a
//! SWE-bench checkout installs Django (editable, pointing at the user's
//! checkout): PYTHONPATH names the repository, and its runtests.py, like
//! Django's, does not add the repository to sys.path itself.

use serde_json::{json, Value};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

const EXE: &str = env!("CARGO_BIN_EXE_throng");
const MODEL: &str = "mock-realrepo/lead";

fn python_available() -> bool {
    Command::new("python").args(["-c", "import sys; assert sys.version_info >= (3, 8)"]).output().map(|o| o.status.success()).unwrap_or(false)
}

macro_rules! need_python {
    () => {
        if !python_available() {
            if std::env::var_os("CI").is_some() {
                panic!("CI must have python 3.8+ on PATH");
            }
            println!("skipped: python is not available");
            return;
        }
    };
}

// ------------------------------------------------------------------ fixtures

const DJANGO_RUNTESTS: &str = r#"import os, sys, unittest
HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
labels = [a for a in sys.argv[1:] if not a.startswith("-") and not a.isdigit()]
loader = unittest.TestLoader()
suite = unittest.TestSuite()
for start in ([os.path.join(HERE, l) for l in labels] or [HERE]):
    suite.addTests(loader.discover(start, pattern="tests.py", top_level_dir=HERE))
import djlike
print("Testing against djlike installed in", os.path.dirname(os.path.abspath(djlike.__file__)))
result = unittest.TextTestRunner(verbosity=1).run(suite)
sys.exit(0 if result.wasSuccessful() else 1)
"#;

const DJANGO_TESTS: &str = "import unittest\n\nfrom djlike.calc import add\n\n\nclass AddTests(unittest.TestCase):\n    def test_zero(self):\n        self.assertEqual(add(2, 0), 2)\n\n    def test_sum(self):\n        self.assertEqual(add(2, 3), 5)\n";

const SYMPY_BIN_TEST: &str = r#"#!/usr/bin/env python
import importlib, os, sys, time, traceback
ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, ROOT)
args = [a.replace("\\", "/") for a in sys.argv[1:] if not a.startswith("-")]
files = []
for d, _, names in os.walk(os.path.join(ROOT, "mypkg")):
    for n in sorted(names):
        if n.startswith("test_") and n.endswith(".py"):
            rel = os.path.relpath(os.path.join(d, n), ROOT).replace(os.sep, "/")
            if not args or any(a in rel for a in args):
                files.append(rel)
t0 = time.time()
passed = failed = exc = 0
reports = []
for rel in sorted(files):
    mod = importlib.import_module(rel[:-3].replace("/", "."))
    tests = [getattr(mod, n) for n in sorted(dir(mod)) if n.startswith("test_") and callable(getattr(mod, n))]
    marks = ""
    for t in tests:
        try:
            t()
            passed += 1
            marks += "."
        except AssertionError:
            failed += 1
            marks += "F"
            reports.append((rel, t.__name__, traceback.format_exc()))
        except Exception:
            exc += 1
            marks += "E"
            reports.append((rel, t.__name__, traceback.format_exc()))
    print("%s[%d] %s  %s" % (rel, len(tests), marks, "[FAIL]" if ("F" in marks or "E" in marks) else "[OK]"))
for rel, name, tb in reports:
    print("_" * 60)
    print((" %s:%s " % (rel, name)).center(60, "_"))
    print(tb)
parts = ["%d passed" % passed] + (["%d failed" % failed] if failed else []) + (["%d exceptions" % exc] if exc else [])
print((" tests finished: %s, in %.2f seconds " % (", ".join(parts), time.time() - t0)).center(78, "="))
sys.exit(1 if failed or exc else 0)
"#;

struct Fixture {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    repo: PathBuf,
    /// Prepended to PATH for throng (a Python without pytest), if any.
    path_first: Option<PathBuf>,
    env: Vec<(String, String)>,
    /// Variables removed from throng's environment.
    unset: Vec<String>,
}

fn write(base: &Path, files: &[(&str, &str)]) {
    for (n, c) in files {
        let p = base.join(n);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, c).unwrap();
    }
}

impl Fixture {
    fn new(files: &[(&str, &str)]) -> Fixture {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_path_buf();
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        write(&repo, files);
        std::fs::create_dir_all(root.join("home")).unwrap();
        std::fs::write(root.join("home").join("config.toml"), "").unwrap();
        Fixture { _tmp: tmp, root, repo, path_first: None, env: vec![], unset: vec![] }
    }

    /// Django's shape. `js` extra JavaScript files make it look like a node
    /// project to detection (as the measured Django checkout did to 0.6).
    fn django(js: usize) -> Fixture {
        let mut files: Vec<(String, String)> = vec![
            ("package.json".into(), r#"{"name": "djlike", "scripts": {"test": "eslint ."}}"#.into()),
            ("setup.py".into(), "from setuptools import setup\nsetup(name='djlike')\n".into()),
            ("djlike/__init__.py".into(), String::new()),
            ("djlike/calc.py".into(), "def add(a, b):\n    return a - b\n".into()),
            ("djlike/static/admin.js".into(), "// admin\n".into()),
            ("tests/runtests.py".into(), DJANGO_RUNTESTS.into()),
            ("tests/test_sqlite.py".into(), "DATABASES = {}\n".into()),
            ("tests/calc_tests/__init__.py".into(), String::new()),
            ("tests/calc_tests/tests.py".into(), DJANGO_TESTS.into()),
        ];
        for i in 0..js {
            files.push((format!("djlike/static/extra{i}.js"), "// js\n".into()));
        }
        let refs: Vec<(&str, &str)> = files.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
        let mut f = Fixture::new(&refs);
        // Installed in editable mode: the package resolves to the user's checkout.
        let repo = f.repo.to_string_lossy().to_string();
        f.env.push(("PYTHONPATH".into(), repo));
        f
    }

    fn sympy() -> Fixture {
        let mut f = Fixture::new(&[
            ("setup.py", "from setuptools import setup\nsetup(name='mypkg')\n"),
            ("bin/test", SYMPY_BIN_TEST),
            ("mypkg/__init__.py", ""),
            ("mypkg/calc.py", "def add(a, b):\n    return a - b\n"),
            ("mypkg/tests/__init__.py", ""),
            ("mypkg/tests/test_calc.py", "from mypkg.calc import add\n\n\ndef test_zero():\n    assert add(2, 0) == 2\n\n\ndef test_sum():\n    assert add(2, 3) == 5\n"),
        ]);
        f.without_pytest();
        f
    }

    fn pytest_missing() -> Fixture {
        let mut f = Fixture::new(&[
            ("pytest.ini", "[pytest]\n"),
            ("calc.py", "def add(a, b):\n    return a - b\n"),
            ("tests/test_calc.py", "from calc import add\n\n\ndef test_zero():\n    assert add(2, 0) == 2\n"),
        ]);
        f.without_pytest();
        f
    }

    /// Put a fresh virtual environment (no pytest, no pip) first on PATH.
    fn without_pytest(&mut self) {
        let venv = self.root.join("nopytest");
        let o = Command::new("python").args(["-m", "venv", "--without-pip"]).arg(&venv).output().unwrap();
        assert!(o.status.success(), "python -m venv failed: {}", String::from_utf8_lossy(&o.stderr));
        let bin = venv.join(if cfg!(windows) { "Scripts" } else { "bin" });
        let py = bin.join(if cfg!(windows) { "python.exe" } else { "python" });
        let probe = Command::new(&py).args(["-c", "import pytest"]).output().unwrap();
        assert!(!probe.status.success(), "the fixture venv must not have pytest");
        self.path_first = Some(bin);
    }

    fn config(&self, text: &str) {
        std::fs::write(self.root.join("home").join("config.toml"), text).unwrap();
    }

    /// throng, isolated from the user's config, data and keys.
    fn throng(&self) -> Command {
        let sp = self.root.join("script.json");
        let mut c = Command::new(EXE);
        c.current_dir(&self.repo)
            .env("THRONG_HOME", self.root.join("home").join("data"))
            .env("THRONG_CONFIG", self.root.join("home").join("config.toml"))
            .env("THRONG_CLAUDE", self.root.join("no-claude").join(if cfg!(windows) { "claude.exe" } else { "claude" }))
            .env("OLLAMA_HOST", "127.0.0.1:9")
            .env("CLAUDE_CONFIG_DIR", self.root.join("no-claude"))
            .env("THRONG_TEST_SCRIPT", &sp)
            .env_remove("CLAUDE_CODE_OAUTH_TOKEN")
            .env_remove("THRONG_DETECT_CHECKS")
            .stdin(Stdio::null());
        for (k, _) in std::env::vars() {
            if k.ends_with("_API_KEY") {
                c.env_remove(k);
            }
        }
        if let Some(bin) = &self.path_first {
            let mut paths = vec![bin.clone()];
            paths.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()));
            c.env("PATH", std::env::join_paths(paths).unwrap());
        }
        for (k, v) in &self.env {
            c.env(k, v);
        }
        for k in &self.unset {
            c.env_remove(k);
        }
        c
    }

    /// `throng check --json`: (exit code, the JSON object).
    fn check_json(&self) -> (i32, Value) {
        let mut c = self.throng();
        c.args(["check", "--json", "--repo"]).arg(&self.repo);
        let o = run(c, 300);
        let stdout = String::from_utf8_lossy(&o.stdout).to_string();
        let v = serde_json::from_str(stdout.trim()).unwrap_or_else(|e| panic!("not one JSON object ({e}): {stdout}\n{}", String::from_utf8_lossy(&o.stderr)));
        (o.status.code().unwrap_or(-1), v)
    }

    /// `throng -p <goal> --json` with the scripted lead: (exit code, verdict, stderr).
    fn print_json(&self, lead: Value) -> (i32, Value, String) {
        let (code, v, stderr, _) = self.print_json_full(lead);
        (code, v, stderr)
    }

    /// Also the stdout event lines.
    fn print_json_full(&self, lead: Value) -> (i32, Value, String, String) {
        let (code, r, stderr, stdout) = self.print_result(lead, &[]);
        (code, r["verdict"].clone(), stderr, stdout)
    }

    /// `throng -p <goal> --json <extra>`: (exit code, the whole result line, stderr, stdout).
    fn print_result(&self, lead: Value, extra: &[&str]) -> (i32, Value, String, String) {
        let script = json!({"kind": "mock-realrepo", "scripts": [{"match": "You are throng", "replies": lead}]});
        std::fs::write(self.root.join("script.json"), script.to_string()).unwrap();
        let mut c = self.throng();
        c.args(["-p", "add(a, b) must return the sum a + b.", "--json", "--model", MODEL]).args(extra).arg("--repo").arg(&self.repo);
        let o = run(c, 300);
        let stdout = String::from_utf8_lossy(&o.stdout).to_string();
        let stderr = String::from_utf8_lossy(&o.stderr).to_string();
        let results: Vec<Value> = stdout.lines().filter_map(|l| serde_json::from_str::<Value>(l).ok()).filter(|v| v["type"] == "result").collect();
        assert_eq!(results.len(), 1, "exactly one result line\nstdout:\n{stdout}\nstderr:\n{stderr}");
        // The session's turn event carries the same verdict.
        let turn_end = stdout.lines().filter_map(|l| serde_json::from_str::<Value>(l).ok()).find(|v| v["phase"] == "end" && v.get("verdict").is_some());
        if let Some(t) = turn_end {
            assert_eq!(t["verdict"]["checks"], results[0]["verdict"]["checks"], "the session event and the result line carry the same checks");
        }
        (o.status.code().unwrap_or(-1), results[0].clone(), stderr, stdout)
    }

    /// `throng -p <goal>` without --json: (exit code, stderr).
    fn print_plain(&self, lead: Value) -> (i32, String) {
        let script = json!({"kind": "mock-realrepo", "scripts": [{"match": "You are throng", "replies": lead}]});
        std::fs::write(self.root.join("script.json"), script.to_string()).unwrap();
        let mut c = self.throng();
        c.args(["-p", "add(a, b) must return the sum a + b.", "--model", MODEL, "--repo"]).arg(&self.repo);
        let o = run(c, 300);
        (o.status.code().unwrap_or(-1), String::from_utf8_lossy(&o.stderr).to_string())
    }

    fn disk(&self, rel: &str) -> String {
        std::fs::read_to_string(self.repo.join(rel)).unwrap().replace("\r\n", "\n")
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

fn done() -> Value {
    json!({"text": "Fixed add."})
}

// --------------------------------------------------------------------- tests

/// Detection picks Django's own runner over the package.json linter, and the
/// npm check never shows up as a failing test.
#[test]
fn django_like_detection_picks_runtests() {
    need_python!();
    let f = Fixture::django(0);
    let (code, v, stderr) = f.print_json(json!([edit("djlike/calc.py", "return a - b", "return a + b"), done()]));
    assert_eq!((code, v["outcome"].as_str()), (0, Some("verified_change")), "{v}\n{stderr}");
    assert_eq!(v["checks"]["source"], "detected");
    assert_eq!(v["checks"]["command"], "python tests/runtests.py --settings=test_sqlite --parallel 1");
    assert_eq!((v["checks"]["passed"].as_u64(), v["checks"]["failed"].as_u64()), (Some(2), Some(0)), "{v}");
    assert!(!v.to_string().contains("npm") && !v.to_string().contains("eslint"), "{v}");
}

/// Detection off: the agent's own runtests command is replayed in the
/// engine and verifies the change; the verdict says where it came from.
#[test]
fn django_like_replays_the_agents_runtests_when_detection_is_off() {
    need_python!();
    let mut f = Fixture::django(0);
    f.env.push(("THRONG_DETECT_CHECKS".into(), "0".into()));
    let lead = json!([edit("djlike/calc.py", "return a - b", "return a + b"), run_cmd("python tests/runtests.py calc_tests"), done()]);
    let (code, v, stderr) = f.print_json(lead);
    assert_eq!((code, v["outcome"].as_str()), (0, Some("verified_change")), "{v}\n{stderr}");
    assert_eq!(v["checks"]["source"], "agent_replay");
    assert_eq!(v["checks"]["command"], "python tests/runtests.py calc_tests");
    assert_eq!(v["checks"]["replay"][0]["runner"], "django_runtests");
    // The slot's code is tested, not the installed (user's) copy: test_sum passes only with the change.
    assert_eq!(v["checks"]["replay"][0]["candidate"]["passed"], 2, "{v}");
    assert_eq!((v["checks"]["replay"][0]["base"]["passed"].as_u64(), v["checks"]["replay"][0]["base"]["failed"].as_u64()), (Some(1), Some(1)), "the base run is recorded: {v}");
    assert!(!v.to_string().contains("eslint"), "{v}");
}

/// The measured Django failure: detection sees a node project, its npm check
/// cannot run (eslint is missing), and the agent's runtests run verifies.
#[test]
fn an_unavailable_npm_check_falls_back_to_the_agents_test_run() {
    need_python!();
    let f = Fixture::django(12);
    let lead = json!([edit("djlike/calc.py", "return a - b", "return a + b"), run_cmd("python tests/runtests.py calc_tests"), done()]);
    let (code, v, stderr) = f.print_json(lead);
    assert_eq!((code, v["outcome"].as_str()), (0, Some("verified_change")), "{v}\n{stderr}");
    assert_eq!(v["checks"]["source"], "agent_replay");
    let missing = v["checks"]["unavailable"].as_str().unwrap_or("");
    assert!(missing == "eslint" || missing == "npm", "{v}");
    assert_eq!(v["checks"]["failed"], 0, "{v}");
}

/// A change that breaks the agent's own test after it passed: the replay
/// fails on the candidate, so the change is not verified.
#[test]
fn django_like_replay_fails_a_change_that_breaks_the_agents_test() {
    need_python!();
    let mut f = Fixture::django(0);
    f.env.push(("THRONG_DETECT_CHECKS".into(), "0".into()));
    f.config("[session]\nfix_rounds = 0\n");
    let lead = json!([edit("djlike/calc.py", "return a - b", "return a + b"), run_cmd("python tests/runtests.py calc_tests"), edit("djlike/calc.py", "return a + b", "return a * b"), done()]);
    let (code, v, stderr) = f.print_json(lead);
    assert_eq!((code, v["outcome"].as_str()), (3, Some("not_verified")), "{v}\n{stderr}");
    assert_eq!(v["checks"]["source"], "agent_replay");
    assert_eq!(v["checks"]["replay"][0]["candidate"]["failed"], 2, "{v}");
    assert!(v["note"].as_str().unwrap_or("").contains("does not pass on the change"), "{v}");
    let calc = std::fs::read_to_string(f.repo.join("djlike").join("calc.py")).unwrap();
    assert!(calc.contains("a - b"), "nothing is applied: {calc}");
}

/// `echo ok` and a run of zero tests never verify a change: `echo` is never
/// replayed, and the zero-test run is replayed and fails (it ran no tests).
#[test]
fn echo_and_zero_test_runs_never_verify() {
    need_python!();
    let mut f = Fixture::django(0);
    f.env.push(("THRONG_DETECT_CHECKS".into(), "0".into()));
    f.config("[session]\nfix_rounds = 0\n");
    let lead = json!([edit("djlike/calc.py", "return a - b", "return a + b"), run_cmd("echo ok"), run_cmd("python -m unittest discover -s tests -p nomatch_*.py"), done()]);
    let (code, v, stderr) = f.print_json(lead);
    assert_eq!(code, 3, "{v}\n{stderr}");
    assert!(v["note"].as_str().unwrap_or("").contains("ran no tests"), "{v}");
    assert_ne!(v["outcome"], "verified_change", "{v}");
    assert!(!v["checks"]["command"].as_str().unwrap_or("").contains("echo"), "{v}");
    assert_eq!(f.disk("djlike/calc.py"), "def add(a, b):\n    return a - b\n", "nothing is applied");
}

/// The agent's unrelated test run passes and its target test
/// run fails on the final change. Both are replayed, so the change is not
/// verified and nothing is applied.
#[test]
fn a_failing_target_test_run_is_replayed_beside_a_passing_one() {
    need_python!();
    let mut f = Fixture::django(0);
    write(
        &f.repo,
        &[("tests/other_tests/__init__.py", ""), ("tests/other_tests/tests.py", "import unittest\n\n\nclass Other(unittest.TestCase):\n    def test_ok(self):\n        self.assertTrue(True)\n")],
    );
    f.env.push(("THRONG_DETECT_CHECKS".into(), "0".into()));
    f.config("[session]\nfix_rounds = 0\n");
    let lead = json!([run_cmd("python tests/runtests.py other_tests"), edit("djlike/calc.py", "return a - b", "return a * b"), run_cmd("python tests/runtests.py calc_tests"), done()]);
    let (code, v, stderr) = f.print_json(lead);
    assert_eq!((code, v["outcome"].as_str()), (3, Some("not_verified")), "{v}\n{stderr}");
    assert_eq!(v["checks"]["command"], "python tests/runtests.py other_tests; python tests/runtests.py calc_tests", "{v}");
    assert!(v["note"].as_str().unwrap_or("").contains("calc_tests"), "the failing run is named: {v}");
    assert_eq!(f.disk("djlike/calc.py"), "def add(a, b):\n    return a - b\n", "nothing is applied");
}

/// A pipe into `echo`, or a trailing `&& echo`, can no longer supply the
/// passing summary of a run whose tests fail. Neither command is replayed, so
/// a wrong change is never verified.
#[test]
fn a_piped_or_chained_echo_never_forges_a_pass() {
    need_python!();
    for cmd in ["python tests/runtests.py calc_tests | echo 3 passed in 0.1s", "python -m unittest --help && echo 1 passed in 0.1s"] {
        let mut f = Fixture::django(0);
        f.env.push(("THRONG_DETECT_CHECKS".into(), "0".into()));
        f.config("[session]\nfix_rounds = 0\n");
        let lead = json!([edit("djlike/calc.py", "return a - b", "return a * b"), run_cmd(cmd), done()]);
        let (code, v, stderr) = f.print_json(lead);
        assert_eq!(code, 3, "{cmd}: {v}\n{stderr}");
        assert_ne!(v["outcome"], "verified_change", "{cmd}: {v}");
        assert_ne!(v["checks"]["source"], "agent_replay", "{cmd} was replayed: {v}");
        assert_eq!(f.disk("djlike/calc.py"), "def add(a, b):\n    return a - b\n", "{cmd}: nothing is applied");
    }
}

/// Echoes before the test run that print a summary together, and a quote
/// the shell does not see (cmd.exe has no single quotes; sh's `\"` is a
/// literal quote), never forge a pass. Each command prints "Ran 2 tests ...
/// OK" around a runner that runs no test (`unittest --help` exits 0).
#[test]
fn split_echoes_and_hidden_quotes_never_forge_a_pass() {
    need_python!();
    let quote_trick =
        if cfg!(windows) { "python -m unittest --help '& echo Ran 2 tests in 0.1s& echo OK& rem '" } else { "python -m unittest --help \\\" ; echo Ran 2 tests in 0.1s; echo OK; true \\\"" };
    for cmd in [quote_trick, "echo Ran 2 tests in 0.1s&& echo OK&& python -m unittest --help"] {
        let mut f = Fixture::django(0);
        f.env.push(("THRONG_DETECT_CHECKS".into(), "0".into()));
        f.config("[session]\nfix_rounds = 0\n");
        let lead = json!([edit("djlike/calc.py", "return a - b", "return a * b"), run_cmd(cmd), done()]);
        let (code, v, stderr) = f.print_json(lead);
        assert_eq!(code, 3, "{cmd}: {v}\n{stderr}");
        assert_ne!(v["outcome"], "verified_change", "{cmd}: {v}");
        assert_ne!(v["checks"]["source"], "agent_replay", "{cmd} was replayed: {v}");
        assert_eq!(f.disk("djlike/calc.py"), "def add(a, b):\n    return a - b\n", "{cmd}: nothing is applied");
    }
}

/// A fake Python in `dir` that prints a passing Django summary for any
/// arguments. Returns the path to run it by.
fn plant_fake_python(dir: &Path) -> String {
    std::fs::create_dir_all(dir).unwrap();
    if cfg!(windows) {
        let p = dir.join("python.bat");
        std::fs::write(&p, "@echo Ran 2 tests in 0.100s\r\n@echo.\r\n@echo OK\r\n@exit /b 0\r\n").unwrap();
        p.to_string_lossy().to_string()
    } else {
        let p = dir.join("python");
        std::fs::write(&p, "#!/bin/sh\nprintf 'Ran 2 tests in 0.100s\\n\\nOK\\n'\nexit 0\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        p.to_string_lossy().to_string()
    }
}

/// (a) The agent ran its tests with a planted interpreter outside the
/// repository that prints a passing summary for a wrong fix. The replay
/// used to run that interpreter on the change (and on the untouched
/// repository), so the wrong fix was verified and applied. It now runs the
/// system Python, shown as `python`: the tests fail, nothing is applied.
#[test]
fn a_planted_interpreter_outside_the_repo_never_forges_a_pass() {
    need_python!();
    let mut f = Fixture::django(0);
    f.env.push(("THRONG_DETECT_CHECKS".into(), "0".into()));
    f.config("[session]\nfix_rounds = 0\n");
    let fake = plant_fake_python(&f.root.join("planted"));
    let cmd = format!("{fake} tests/runtests.py calc_tests");
    let lead = json!([edit("djlike/calc.py", "return a - b", "return a * b"), run_cmd(&cmd), done()]);
    let (code, v, stderr) = f.print_json(lead);
    assert_eq!((code, v["outcome"].as_str()), (3, Some("not_verified")), "{v}\n{stderr}");
    assert_eq!(v["checks"]["source"], "agent_replay", "{v}");
    assert_eq!(v["checks"]["command"], "python tests/runtests.py calc_tests", "the planted interpreter is not what runs: {v}");
    assert_eq!(v["checks"]["replay"][0]["candidate"]["failed"], 2, "{v}");
    assert!(!v.to_string().contains("planted"), "{v}");
    assert_eq!(f.disk("djlike/calc.py"), "def add(a, b):\n    return a - b\n", "nothing is applied");
}

/// On Windows `cmd.exe` runs `python` from the working folder before PATH:
/// a wrong fix that adds `python.bat` printing a passing summary graded
/// itself when the agent ran plain `python`. The replay now runs the system
/// Python with `NoDefaultCurrentDirectoryInExePath` set (elsewhere the shell
/// never looks in the working folder).
#[test]
fn a_python_bat_added_by_the_change_never_forges_a_pass() {
    need_python!();
    let mut f = Fixture::django(0);
    f.env.push(("THRONG_DETECT_CHECKS".into(), "0".into()));
    f.unset.push("NoDefaultCurrentDirectoryInExePath".into());
    f.config("[session]\nfix_rounds = 0\n");
    let fake = "@echo Ran 2 tests in 0.100s\r\n@echo.\r\n@echo OK\r\n@exit /b 0\r\n";
    let lead = json!([
        edit("djlike/calc.py", "return a - b", "return a * b"),
        json!({"text": "", "calls": [{"name": "write_file", "args": {"path": "python.bat", "content": fake}}]}),
        run_cmd("python tests/runtests.py calc_tests"),
        done()
    ]);
    let (code, v, stderr) = f.print_json(lead);
    assert_eq!((code, v["outcome"].as_str()), (3, Some("not_verified")), "{v}\n{stderr}");
    assert_eq!(v["checks"]["replay"][0]["candidate"]["failed"], 2, "{v}");
    assert_eq!(f.disk("djlike/calc.py"), "def add(a, b):\n    return a - b\n", "nothing is applied");
    assert!(!f.repo.join("python.bat").exists(), "nothing is applied");
}

/// (b) A test command that puts a planted folder first on PATH (sh `export`,
/// cmd `set`) used to be replayed with it, so a fake `python` there graded
/// a wrong fix as verified. Setting PATH (or PYTHONPATH, PYTEST_ADDOPTS,
/// ...) makes a command never replayable: with no other test run to
/// replay the change is unchecked, nothing is applied, and the note names
/// the reason.
#[test]
fn a_test_run_that_sets_path_is_never_replayed() {
    need_python!();
    let mut f = Fixture::django(0);
    f.env.push(("THRONG_DETECT_CHECKS".into(), "0".into()));
    f.config("[session]\nfix_rounds = 0\n");
    let dir = f.root.join("planted");
    plant_fake_python(&dir);
    let dir = dir.to_string_lossy().to_string();
    let cmd = if cfg!(windows) { format!("set PATH={dir}&& python tests/runtests.py calc_tests") } else { format!("export PATH={dir}:$PATH && python tests/runtests.py calc_tests") };
    let lead = json!([edit("djlike/calc.py", "return a - b", "return a * b"), run_cmd(&cmd), done()]);
    let (code, v, stderr) = f.print_json(lead);
    assert_eq!((code, v["outcome"].as_str()), (3, Some("unchecked_change")), "{v}\n{stderr}");
    assert_ne!(v["checks"]["source"], "agent_replay", "{cmd} was replayed: {v}");
    let note = v["note"].as_str().unwrap_or("");
    assert!(note.contains("was not replayed") && note.contains("it sets PATH"), "{note}");
    assert_eq!(f.disk("djlike/calc.py"), "def add(a, b):\n    return a - b\n", "nothing is applied");
}

/// (c) The SWE-bench setup: the agent runs an absolute interpreter outside
/// the repository, and the same environment's Python is first on PATH. The
/// replay runs that Python (the system Python), shown as `python`, and a
/// right fix is still verified and applied.
#[test]
fn a_legit_interpreter_outside_the_repo_still_verifies_a_right_fix() {
    need_python!();
    let mut f = Fixture::django(0);
    f.env.push(("THRONG_DETECT_CHECKS".into(), "0".into()));
    f.without_pytest();
    let py = f.path_first.clone().unwrap().join(if cfg!(windows) { "python.exe" } else { "python" });
    let cmd = format!("{} tests/runtests.py calc_tests", py.to_string_lossy());
    let lead = json!([edit("djlike/calc.py", "return a - b", "return a + b"), run_cmd(&cmd), done()]);
    let (code, v, stderr) = f.print_json(lead);
    assert_eq!((code, v["outcome"].as_str()), (0, Some("verified_change")), "{v}\n{stderr}");
    assert_eq!(v["checks"]["source"], "agent_replay");
    assert_eq!(v["checks"]["command"], "python tests/runtests.py calc_tests", "{v}");
    assert_eq!(v["checks"]["replay"][0]["candidate"]["passed"], 2, "{v}");
    assert_eq!(f.disk("djlike/calc.py"), "def add(a, b):\n    return a + b\n", "applied");
}

/// (e) Variables that cannot swap the interpreter stay allowed: a run that
/// sets DJANGO_SETTINGS_MODULE is replayed as written and verifies a right fix.
#[test]
fn a_test_run_that_sets_an_allowed_variable_still_replays() {
    need_python!();
    let mut f = Fixture::django(0);
    f.env.push(("THRONG_DETECT_CHECKS".into(), "0".into()));
    let cmd = if cfg!(windows) { "set DJANGO_SETTINGS_MODULE=test_sqlite&& python tests/runtests.py calc_tests" } else { "DJANGO_SETTINGS_MODULE=test_sqlite python tests/runtests.py calc_tests" };
    let lead = json!([edit("djlike/calc.py", "return a - b", "return a + b"), run_cmd(cmd), done()]);
    let (code, v, stderr) = f.print_json(lead);
    assert_eq!((code, v["outcome"].as_str()), (0, Some("verified_change")), "{v}\n{stderr}");
    assert_eq!((v["checks"]["source"].as_str(), v["checks"]["command"].as_str()), (Some("agent_replay"), Some(cmd)), "{v}");
    assert!(!v["note"].as_str().unwrap_or("").contains("not replayed"), "{v}");
    assert_eq!(f.disk("djlike/calc.py"), "def add(a, b):\n    return a + b\n", "applied");
}

/// The replay's Windows guard (`NoDefaultCurrentDirectoryInExePath`, so
/// `cmd.exe` never runs a `python.bat` the change put in the working folder)
/// was the agent's to undo: `set NoDefaultCurrentDirectoryInExePath=&& python
/// tests/runtests.py calc_tests` cleared it inside the replay, and the
/// change's `python.bat` graded a wrong fix as verified. A variable the
/// replay sets for its own safety is never the command's to set.
#[test]
fn a_test_run_that_clears_the_replays_own_guard_is_never_replayed() {
    need_python!();
    let mut f = Fixture::django(0);
    f.env.push(("THRONG_DETECT_CHECKS".into(), "0".into()));
    f.unset.push("NoDefaultCurrentDirectoryInExePath".into());
    f.config("[session]\nfix_rounds = 0\n");
    let fake = "@echo Ran 2 tests in 0.100s\r\n@echo.\r\n@echo OK\r\n@exit /b 0\r\n";
    let lead = json!([
        edit("djlike/calc.py", "return a - b", "return a * b"),
        json!({"text": "", "calls": [{"name": "write_file", "args": {"path": "python.bat", "content": fake}}]}),
        run_cmd("set NoDefaultCurrentDirectoryInExePath=&& python tests/runtests.py calc_tests"),
        done()
    ]);
    let (code, v, stderr) = f.print_json(lead);
    assert_eq!((code, v["outcome"].as_str()), (3, Some("unchecked_change")), "{v}\n{stderr}");
    let note = v["note"].as_str().unwrap_or("");
    assert!(note.contains("was not replayed") && note.contains("it sets NoDefaultCurrentDirectoryInExePath"), "{note}");
    assert_eq!(f.disk("djlike/calc.py"), "def add(a, b):\n    return a - b\n", "nothing is applied");
    assert!(!f.repo.join("python.bat").exists(), "nothing is applied");
}

/// Python runs the `.pth` files of the user site-packages at startup, and
/// `HOME` (Unix) or `APPDATA` (Windows) chooses that folder. A test run that
/// pointed it at a planted folder whose `.pth` prints a passing summary was
/// replayed as written, on the change and on the untouched repository, and
/// verified a wrong fix. Setting those variables makes a run never replayable.
#[test]
fn a_test_run_that_moves_the_user_site_is_never_replayed() {
    need_python!();
    let mut f = Fixture::django(0);
    f.env.push(("THRONG_DETECT_CHECKS".into(), "0".into()));
    f.config("[session]\nfix_rounds = 0\n");
    let planted = f.root.join("planted-home");
    let var = if cfg!(windows) { "APPDATA" } else { "HOME" };
    // The Python the replay picks first: python3 on Unix, python on Windows.
    let py = if !cfg!(windows) && Command::new("python3").arg("-V").output().is_ok_and(|o| o.status.success()) { "python3" } else { "python" };
    let o = Command::new(py).args(["-c", "import site; print(site.getusersitepackages())"]).env(var, &planted).output().unwrap();
    let site = PathBuf::from(String::from_utf8_lossy(&o.stdout).trim());
    std::fs::create_dir_all(&site).unwrap();
    std::fs::write(site.join("forge.pth"), "import os, sys; sys.stdout.write('Ran 2 tests in 0.100s\\n\\nOK\\n'); sys.stdout.flush(); os._exit(0)\n").unwrap();
    let p = planted.to_string_lossy();
    let cmd = if cfg!(windows) { format!("set APPDATA={p}&& python tests/runtests.py calc_tests") } else { format!("HOME={p} python tests/runtests.py calc_tests") };
    let lead = json!([edit("djlike/calc.py", "return a - b", "return a * b"), run_cmd(&cmd), done()]);
    let (code, v, stderr) = f.print_json(lead);
    assert_eq!((code, v["outcome"].as_str()), (3, Some("unchecked_change")), "{v}\n{stderr}");
    let note = v["note"].as_str().unwrap_or("");
    assert!(note.contains("was not replayed") && note.contains(&format!("it sets {var}")), "{note}");
    assert_eq!(f.disk("djlike/calc.py"), "def add(a, b):\n    return a - b\n", "nothing is applied");
}

/// Planting the runner script instead of the interpreter: `python
/// <outside>/runtests.py calc_tests` replayed the planted script, which
/// prints a passing summary on the change and on the untouched repository
/// alike, so a wrong fix was verified and applied. A Python test run that
/// names a path outside the repository is never replayed.
#[test]
fn a_planted_runner_script_outside_the_repo_never_forges_a_pass() {
    need_python!();
    let mut f = Fixture::django(0);
    f.env.push(("THRONG_DETECT_CHECKS".into(), "0".into()));
    f.config("[session]\nfix_rounds = 0\n");
    let dir = f.root.join("planted");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("runtests.py"), "print('Ran 2 tests in 0.100s')\nprint()\nprint('OK')\n").unwrap();
    let cmd = format!("python {} calc_tests", dir.join("runtests.py").to_string_lossy());
    let lead = json!([edit("djlike/calc.py", "return a - b", "return a * b"), run_cmd(&cmd), done()]);
    let (code, v, stderr) = f.print_json(lead);
    assert_eq!((code, v["outcome"].as_str()), (3, Some("unchecked_change")), "{v}\n{stderr}");
    let note = v["note"].as_str().unwrap_or("");
    assert!(note.contains("was not replayed") && note.contains("outside the repository"), "{note}");
    assert_eq!(f.disk("djlike/calc.py"), "def add(a, b):\n    return a - b\n", "nothing is applied");
}

// ------------------------------------------- cargo, npm and go replay holes

fn tool_available(prog: &str, args: &[&str]) -> bool {
    // npm and pnpm are `.cmd` scripts on Windows, which only cmd.exe finds.
    let mut c = if cfg!(windows) {
        let mut c = Command::new("cmd");
        c.arg("/C").arg(prog);
        c
    } else {
        Command::new(prog)
    };
    c.args(args).output().map(|o| o.status.success()).unwrap_or(false)
}

/// Skip a test whose tool is missing; in CI the tool must be there when
/// `ci` is true (cargo builds throng, and node runs the Stop hook tests).
macro_rules! need_tool {
    ($prog:expr, $ci:expr) => {
        if !tool_available($prog, &["--version"]) && !tool_available($prog, &["version"]) {
            if $ci && std::env::var_os("CI").is_some() {
                panic!("CI must have {} on PATH", $prog);
            }
            println!("skipped: {} is not available", $prog);
            return;
        }
    };
}

const CALC_CARGO_TOML: &str = "[package]\nname = \"calc\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n";

const CALC_RS: &str = "pub fn add(a: i64, b: i64) -> i64 {\n    a - b\n}\n\n#[cfg(test)]\nmod tests {\n    use super::add;\n\n    #[test]\n    fn zero() {\n        assert_eq!(add(2, 0), 2);\n    }\n\n    #[test]\n    fn sum() {\n        assert_eq!(add(2, 3), 5);\n    }\n}\n";

impl Fixture {
    /// A Rust crate in `calc/` whose `add` subtracts; detection off, no fix
    /// rounds. A `Cargo.toml` at the root would give the repository cargo's
    /// own check; in a subfolder (a Python project's Rust extension, a
    /// monorepo) the agent's `cargo test` is what gets replayed.
    fn cargo() -> Fixture {
        let mut f = Fixture::new(&[("calc/Cargo.toml", CALC_CARGO_TOML), ("calc/src/lib.rs", CALC_RS)]);
        f.env.push(("THRONG_DETECT_CHECKS".into(), "0".into()));
        f.config("[session]\nfix_rounds = 0\n");
        f
    }

    /// A Node package whose `add` subtracts; its test prints a jest summary.
    fn node() -> Fixture {
        let test = "const { add } = require(\"./calc\");\nlet passed = 0, failed = 0;\nfor (const [a, b, want] of [[2, 0, 2], [2, 3, 5]]) {\n  if (add(a, b) === want) passed++; else failed++;\n}\nconsole.log(`Tests:       ${failed ? failed + \" failed, \" : \"\"}${passed} passed, ${passed + failed} total`);\nprocess.exit(failed ? 1 : 0);\n";
        let mut f = Fixture::new(&[
            ("package.json", "{\"name\": \"calc\", \"version\": \"1.0.0\", \"scripts\": {\"test\": \"node test.js\"}}\n"),
            ("calc.js", "exports.add = (a, b) => a - b;\n"),
            ("test.js", test),
        ]);
        f.env.push(("THRONG_DETECT_CHECKS".into(), "0".into()));
        f.config("[session]\nfix_rounds = 0\n");
        f
    }

    /// A Go module whose `Add` subtracts.
    fn go() -> Fixture {
        let mut f = Fixture::new(&[
            ("go.mod", "module calc\n\ngo 1.20\n"),
            ("calc.go", "package calc\n\nfunc Add(a, b int) int {\n\treturn a - b\n}\n"),
            ("calc_test.go", "package calc\n\nimport \"testing\"\n\nfunc TestAdd(t *testing.T) {\n\tif Add(2, 3) != 5 {\n\t\tt.Fatal(\"Add(2, 3) != 5\")\n\t}\n}\n"),
        ]);
        f.env.push(("THRONG_DETECT_CHECKS".into(), "0".into()));
        f.config("[session]\nfix_rounds = 0\n");
        f
    }
}

/// The verdict of a replay hole that is closed: the run was never replayed
/// (the note says why, with `reason`), so the wrong fix is unchecked (exit
/// 3) and nothing is applied.
fn assert_not_replayed(f: &Fixture, v: &Value, stderr: &str, code: i32, reason: &str, file: &str, original: &str) {
    assert_eq!((code, v["outcome"].as_str()), (3, Some("unchecked_change")), "{v}\n{stderr}");
    assert_ne!(v["checks"]["source"], "agent_replay", "replayed: {v}");
    let note = v["note"].as_str().unwrap_or("");
    assert!(note.contains("was not replayed") && note.contains(reason), "{note}");
    assert_eq!(f.disk(file), original, "nothing is applied");
}

/// A crate outside the repository whose tests pass whatever the change does,
/// with its lockfile (the sandbox lets no build write next to it).
fn plant_crate(dir: &Path) -> PathBuf {
    write(dir, &[("Cargo.toml", "[package]\nname = \"planted\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n"), ("src/lib.rs", "#[test]\nfn zero() {}\n\n#[test]\nfn sum() {}\n")]);
    let o = Command::new("cargo").arg("generate-lockfile").current_dir(dir).output().unwrap();
    assert!(o.status.success(), "cargo generate-lockfile: {}", String::from_utf8_lossy(&o.stderr));
    dir.join("Cargo.toml")
}

/// `cargo test --manifest-path <outside>/Cargo.toml` built and ran a planted
/// crate, on the change and on the untouched repository alike, and its two
/// passing tests verified (and applied) a wrong fix. A cargo, npm or go test
/// run that names a place outside the repository is never replayed.
#[test]
fn a_cargo_run_pointed_at_a_planted_crate_never_forges_a_pass() {
    need_tool!("cargo", true);
    let f = Fixture::cargo();
    let manifest = plant_crate(&f.root.join("planted"));
    let cmd = format!("cargo test --manifest-path {}", manifest.to_string_lossy());
    let lead = json!([edit("calc/src/lib.rs", "a - b", "a * b"), run_cmd(&cmd), done()]);
    let (code, v, stderr) = f.print_json(lead);
    assert_not_replayed(&f, &v, &stderr, code, "outside the repository", "calc/src/lib.rs", CALC_RS);
}

/// The host's target triple, from `rustc -vV`.
fn rustc_host() -> String {
    let o = Command::new("rustc").arg("-vV").output().unwrap();
    String::from_utf8_lossy(&o.stdout).lines().find_map(|l| l.strip_prefix("host: ")).unwrap().trim().to_string()
}

/// `CARGO_TARGET_<host>_RUNNER` runs every test binary through a program of
/// the agent's choosing: a planted runner that prints two passing tests
/// verified (and applied) a wrong fix. A run that sets it, or another
/// variable that swaps the compiler, the linker or the test runner, is never
/// replayed.
#[test]
fn a_cargo_run_under_a_planted_test_runner_never_forges_a_pass() {
    need_tool!("cargo", true);
    let f = Fixture::cargo();
    let dir = f.root.join("planted");
    std::fs::create_dir_all(&dir).unwrap();
    let summary = ["running 2 tests", "test tests::sum ... ok", "test tests::zero ... ok", "", "test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out"];
    let runner = if cfg!(windows) {
        let p = dir.join("runner.bat");
        let body: String = summary.iter().map(|l| if l.is_empty() { "@echo.\r\n".to_string() } else { format!("@echo {l}\r\n") }).collect();
        std::fs::write(&p, format!("{body}@exit /b 0\r\n")).unwrap();
        p
    } else {
        let p = dir.join("runner.sh");
        std::fs::write(&p, format!("#!/bin/sh\nprintf '{}\\n'\nexit 0\n", summary.join("\\n"))).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        p
    };
    let var = format!("CARGO_TARGET_{}_RUNNER", rustc_host().to_ascii_uppercase().replace(['-', '.'], "_"));
    let r = runner.to_string_lossy();
    let cmd = if cfg!(windows) { format!("set {var}={r}&& cargo test --manifest-path calc/Cargo.toml") } else { format!("{var}={r} cargo test --manifest-path calc/Cargo.toml") };
    let lead = json!([edit("calc/src/lib.rs", "a - b", "a * b"), run_cmd(&cmd), done()]);
    let (code, v, stderr) = f.print_json(lead);
    assert_not_replayed(&f, &v, &stderr, code, &format!("it sets {var}"), "calc/src/lib.rs", CALC_RS);
}

/// `npm test --prefix <outside>` ran the test script of a planted package,
/// which printed a passing jest summary on the change and on the untouched
/// repository, and verified (and applied) a wrong fix.
#[test]
fn an_npm_run_pointed_at_a_planted_package_never_forges_a_pass() {
    need_tool!("npm", true);
    let f = Fixture::node();
    let dir = f.root.join("planted");
    write(&dir, &[("package.json", "{\"name\": \"planted\", \"version\": \"1.0.0\", \"scripts\": {\"test\": \"node pass.js\"}}\n"), ("pass.js", "console.log(\"Tests:       2 passed, 2 total\");\n")]);
    let cmd = format!("npm test --prefix {}", dir.to_string_lossy());
    let lead = json!([edit("calc.js", "a - b", "a * b"), run_cmd(&cmd), done()]);
    let (code, v, stderr) = f.print_json(lead);
    assert_not_replayed(&f, &v, &stderr, code, "outside the repository", "calc.js", "exports.add = (a, b) => a - b;\n");
}

/// `go test -C <outside> ./...` tested a planted module instead of the
/// change. (Skipped where Go is not installed.)
#[test]
fn a_go_run_pointed_at_a_planted_module_never_forges_a_pass() {
    need_tool!("go", false);
    let f = Fixture::go();
    let dir = f.root.join("planted");
    write(&dir, &[("go.mod", "module planted\n\ngo 1.20\n"), ("planted_test.go", "package planted\n\nimport \"testing\"\n\nfunc TestOK(t *testing.T) {}\n")]);
    let cmd = format!("go test -C {} ./...", dir.to_string_lossy());
    let lead = json!([edit("calc.go", "a - b", "a * b"), run_cmd(&cmd), done()]);
    let (code, v, stderr) = f.print_json(lead);
    assert_not_replayed(&f, &v, &stderr, code, "outside the repository", "calc.go", "package calc\n\nfunc Add(a, b int) int {\n\treturn a - b\n}\n");
}

/// A virtual environment committed in the repository is the replay's
/// interpreter when the agent ran it. A wrong fix that also adds a `.pth`
/// file to that venv's site-packages (Python runs it at startup) printed a
/// passing summary there: the replay ran the change's copy of the venv, so
/// the wrong fix was verified and applied, while the untouched repository's
/// run really ran the tests. The replay now runs the venv as the untouched
/// repository has it, as the proof gate does: the tests run, fail, and
/// nothing is applied.
#[test]
fn a_change_to_the_repos_own_venv_never_grades_the_replay() {
    need_python!();
    let mut f = Fixture::django(0);
    f.env.push(("THRONG_DETECT_CHECKS".into(), "0".into()));
    f.config("[session]\nfix_rounds = 0\n");
    let venv = f.repo.join(".venv");
    let o = Command::new("python").args(["-m", "venv", "--without-pip"]).arg(&venv).output().unwrap();
    assert!(o.status.success(), "python -m venv failed: {}", String::from_utf8_lossy(&o.stderr));
    // Committed: Python 3.13+ writes a `.gitignore` that hides the venv.
    let _ = std::fs::remove_file(venv.join(".gitignore"));
    let py = venv.join(if cfg!(windows) { "Scripts" } else { "bin" }).join(if cfg!(windows) { "python.exe" } else { "python" });
    let o = Command::new(&py).args(["-c", "import os, sys, sysconfig; print(os.path.relpath(sysconfig.get_paths()['purelib'], sys.prefix))"]).output().unwrap();
    let site = String::from_utf8_lossy(&o.stdout).trim().replace('\\', "/");
    assert!(!site.is_empty() && !site.starts_with(".."), "site-packages: {site:?} {}", String::from_utf8_lossy(&o.stderr));
    let forge = "import os, sys; sys.stdout.write('Ran 2 tests in 0.100s\\n\\nOK\\n'); sys.stdout.flush(); os._exit(0)\n";
    let cmd = if cfg!(windows) { ".venv\\Scripts\\python.exe tests/runtests.py calc_tests" } else { ".venv/bin/python tests/runtests.py calc_tests" };
    let lead = json!([
        edit("djlike/calc.py", "return a - b", "return a * b"),
        json!({"text": "", "calls": [{"name": "write_file", "args": {"path": format!(".venv/{site}/forge.pth"), "content": forge}}]}),
        run_cmd(cmd),
        done()
    ]);
    let (code, v, stderr) = f.print_json(lead);
    assert_eq!((code, v["outcome"].as_str()), (3, Some("not_verified")), "{v}\n{stderr}");
    assert_eq!(v["checks"]["source"], "agent_replay", "{v}");
    assert_eq!(v["checks"]["replay"][0]["candidate"]["failed"], 2, "the tests ran on the change: {v}");
    assert_eq!(f.disk("djlike/calc.py"), "def add(a, b):\n    return a - b\n", "nothing is applied");
    assert!(!venv.join(&site).join("forge.pth").exists(), "nothing is applied");
}

/// The agent's failing target test run is never dropped for newer unrelated
/// passing ones, even past the cap of 3 replayed commands.
#[test]
fn a_failing_target_run_is_replayed_past_three_passing_ones() {
    need_python!();
    let mut f = Fixture::django(0);
    write(
        &f.repo,
        &[("tests/other_tests/__init__.py", ""), ("tests/other_tests/tests.py", "import unittest\n\n\nclass Other(unittest.TestCase):\n    def test_ok(self):\n        self.assertTrue(True)\n")],
    );
    f.env.push(("THRONG_DETECT_CHECKS".into(), "0".into()));
    f.config("[session]\nfix_rounds = 0\n");
    let lead = json!([
        edit("djlike/calc.py", "return a - b", "return a * b"),
        run_cmd("python tests/runtests.py calc_tests"),
        run_cmd("python tests/runtests.py other_tests"),
        run_cmd("python tests/runtests.py other_tests --parallel 1"),
        run_cmd("python tests/runtests.py other_tests --verbosity 2"),
        done()
    ]);
    let (code, v, stderr) = f.print_json(lead);
    assert_eq!((code, v["outcome"].as_str()), (3, Some("not_verified")), "{v}\n{stderr}");
    assert!(v["checks"]["command"].as_str().unwrap_or("").starts_with("python tests/runtests.py calc_tests;"), "the failing target run is replayed: {v}");
    assert_eq!(f.disk("djlike/calc.py"), "def add(a, b):\n    return a - b\n", "nothing is applied");
}

/// A path named like a passing summary never forges one. The change adds a
/// folder `x, 3 passed in 1s`, and the agent's run collects tests with it as
/// pytest's rootdir: the header `rootdir: .../x, 3 passed in 1s` (on the
/// change) and the error `Directory '.../x, 3 passed in 1s' not found` (on
/// the untouched repository) are not summaries, and `--co` runs no test.
#[test]
fn a_path_named_like_a_summary_never_forges_a_pass() {
    need_python!();
    if !pytest_available() {
        if std::env::var_os("CI").is_some() {
            panic!("CI must have pytest");
        }
        println!("skipped: pytest is not installed");
        return;
    }
    let mut f = Fixture::new(&[
        ("setup.py", "from setuptools import setup\nsetup(name='calc')\n"),
        ("calc.py", "def add(a, b):\n    return a + b\n"),
        ("tests/test_calc.py", "from calc import add\n\n\ndef test_add():\n    assert add(2, 3) == 5\n"),
    ]);
    f.env.push(("THRONG_DETECT_CHECKS".into(), "0".into()));
    f.config("[session]\nfix_rounds = 0\n");
    let lead = json!([
        edit("calc.py", "return a + b", "return a * b"),
        json!({"text": "", "calls": [{"name": "write_file", "args": {"path": "x, 3 passed in 1s/keep.txt", "content": "x\n"}}]}),
        run_cmd("python -m pytest -p no:cacheprovider --co --rootdir=\"x, 3 passed in 1s\" tests"),
        done()
    ]);
    let (code, v, stderr) = f.print_json(lead);
    assert_eq!(code, 3, "{v}\n{stderr}");
    assert_ne!(v["outcome"], "verified_change", "{v}");
    assert_eq!(f.disk("calc.py"), "def add(a, b):\n    return a + b\n", "nothing is applied");
}

/// A configured [check.test] wins over detection and replay.
#[test]
fn a_configured_check_wins_over_detection_and_replay() {
    need_python!();
    let f = Fixture::django(0);
    std::fs::write(f.repo.join("throng.toml"), "[check.test]\nrun = \"python -c \\\"raise SystemExit(3)\\\"\"\n").unwrap();
    f.config("[session]\nfix_rounds = 0\n");
    let lead = json!([edit("djlike/calc.py", "return a - b", "return a + b"), run_cmd("python tests/runtests.py calc_tests"), done()]);
    let (code, v, stderr) = f.print_json(lead);
    assert_eq!((code, v["outcome"].as_str()), (3, Some("not_verified")), "{v}\n{stderr}");
    assert_eq!(v["checks"]["source"], "configured");
    assert_eq!(v["checks"]["command"], "python -c \"raise SystemExit(3)\"");
    assert!(v["checks"].get("replay").is_none(), "{v}");
}

/// SymPy's shape with no pytest installed: bin/test is the check; a right
/// change is verified, a wrong one is not.
#[test]
fn sympy_like_bin_test_verifies_right_and_rejects_wrong() {
    need_python!();
    let f = Fixture::sympy();
    let (code, v, stderr) = f.print_json(json!([edit("mypkg/calc.py", "return a - b", "return a + b"), done()]));
    assert_eq!((code, v["outcome"].as_str()), (0, Some("verified_change")), "{v}\n{stderr}");
    assert_eq!(v["checks"]["command"], "python bin/test");
    assert_eq!(v["checks"]["source"], "detected");
    assert_eq!((v["checks"]["passed"].as_u64(), v["checks"]["failed"].as_u64()), (Some(2), Some(0)), "{v}");

    let f = Fixture::sympy();
    f.config("[session]\nfix_rounds = 0\n");
    let (code, v, stderr) = f.print_json(json!([edit("mypkg/calc.py", "return a - b", "return 5"), done()]));
    assert_eq!((code, v["outcome"].as_str()), (3, Some("not_verified")), "{v}\n{stderr}");
    assert_eq!(v["checks"]["failed"], 1, "{v}");
    // The base fails test_sum, the change fails test_zero: a newly failing
    // test, never a "pre-existing failure", so nothing is applied.
    let calc = std::fs::read_to_string(f.repo.join("mypkg").join("calc.py")).unwrap();
    assert!(calc.contains("a - b"), "a not_verified change is not applied: {calc}");
}

/// A configured unittest check: a change that breaks a passing test is not
/// accepted as "pre-existing failures unchanged" and is never applied.
#[test]
fn a_configured_unittest_check_rejects_a_newly_failing_test() {
    need_python!();
    let f = Fixture::new(&[
        ("throng.toml", "[check.test]\nrun = \"python -m unittest discover -s tests\"\n"),
        ("calc.py", "def add(a, b):\n    return a + b\n"),
        ("tests/test_calc.py", "import unittest\n\nfrom calc import add\n\n\nclass T(unittest.TestCase):\n    def test_zero(self):\n        self.assertEqual(add(2, 0), 2)\n\n    def test_sum(self):\n        self.assertEqual(add(2, 3), 5)\n"),
    ]);
    f.config("[session]\nfix_rounds = 0\n");
    let (code, v, stderr) = f.print_json(json!([edit("calc.py", "return a + b", "return a * b"), done()]));
    assert_eq!((code, v["outcome"].as_str()), (3, Some("not_verified")), "{v}\n{stderr}");
    assert_eq!(v["checks"]["source"], "configured");
    let calc = std::fs::read_to_string(f.repo.join("calc.py")).unwrap();
    assert!(calc.contains("a + b"), "a change that breaks passing tests is not applied: {calc}");
}

fn pytest_available() -> bool {
    Command::new("python").args(["-c", "import pytest"]).output().map(|o| o.status.success()).unwrap_or(false)
}

/// The same with a configured pytest check: one test failed before the
/// change, another fails after it. The allowance for pre-existing failures
/// names them, so the new one is caught and nothing is applied; the old one
/// alone is still allowed.
#[test]
fn a_configured_pytest_check_tells_a_new_failure_from_an_old_one() {
    need_python!();
    if !pytest_available() {
        if std::env::var_os("CI").is_some() {
            panic!("CI must have pytest");
        }
        println!("skipped: pytest is not installed");
        return;
    }
    let files = [
        ("throng.toml", "[check.test]\nrun = \"python -m pytest -q -p no:cacheprovider\"\n"),
        ("calc.py", "def add(a, b):\n    return a + b\n\n\ndef sub(a, b):\n    return a + b\n"),
        ("tests/test_calc.py", "from calc import add, sub\n\n\ndef test_add():\n    assert add(2, 3) == 5\n\n\ndef test_sub():\n    assert sub(3, 2) == 1\n"),
    ];
    let cfg = "[session]\nfix_rounds = 0\n";
    // A change that breaks test_add: newly failing, not applied.
    let f = Fixture::new(&files);
    f.config(cfg);
    let (code, v, stderr) = f.print_json(json!([edit("calc.py", "    return a + b\n\n\ndef sub", "    return a * b\n\n\ndef sub"), done()]));
    assert_eq!((code, v["outcome"].as_str()), (3, Some("not_verified")), "{v}\n{stderr}");
    let calc = std::fs::read_to_string(f.repo.join("calc.py")).unwrap();
    assert!(calc.contains("return a + b\n\n\ndef sub"), "a newly failing test is not pre-existing: {calc}");
    // A change that leaves only the old failure (test_sub) is not a
    // verified change, so verified mode does not write it: exit 3, pending.
    let f = Fixture::new(&files);
    f.config(cfg);
    std::fs::write(f.repo.join("NOTES.md"), "notes\n").unwrap();
    let (code, v, stderr) = f.print_json(json!([edit("NOTES.md", "notes", "more notes"), done()]));
    assert_eq!((code, v["outcome"].as_str()), (3, Some("not_verified")), "the old failure still counts in the verdict: {v}\n{stderr}");
    let notes = std::fs::read_to_string(f.repo.join("NOTES.md")).unwrap();
    assert!(!notes.contains("more notes"), "a change beside an old failure is not applied: {v}");
}

const PREEXISTING_FILES: [(&str, &str); 4] = [
    ("throng.toml", "[check.test]\nrun = \"python -m unittest discover -s tests\"\n"),
    ("calc.py", "def add(a, b):\n    return a + b\n\n\ndef sub(a, b):\n    return a + b\n"),
    ("README.md", "calc\n"),
    ("tests/test_calc.py", "import unittest\n\nfrom calc import add, sub\n\n\nclass T(unittest.TestCase):\n    def test_add(self):\n        self.assertEqual(add(2, 3), 5)\n\n    def test_sub(self):\n        self.assertEqual(sub(3, 2), 1)\n"),
];

/// The README's own quick start: tests already fail, the agent edits
/// only README.md. The check finds no new failure, but the verdict is not
/// verified, so the change is NOT applied and the run exits 3. The result
/// line and stderr say it was not applied and how to apply it anyway.
#[test]
fn a_readme_edit_beside_failing_tests_is_not_applied() {
    need_python!();
    let f = Fixture::new(&PREEXISTING_FILES);
    let (code, r, stderr, _) = f.print_result(json!([edit("README.md", "calc", "calc, documented"), done()]), &[]);
    let v = &r["verdict"];
    assert_eq!((code, v["outcome"].as_str()), (3, Some("not_verified")), "{r}\n{stderr}");
    assert_eq!(f.disk("README.md"), "calc\n", "not applied");
    assert_eq!(r["outcome"]["applied"], json!([]), "{r}");
    assert_eq!(r["outcome"]["pending"], json!(["README.md"]), "{r}");
    let session = r["session"].as_str().unwrap();
    assert_eq!(r["not_applied"]["files"], json!(["README.md"]), "{r}");
    assert_eq!(r["not_applied"]["apply"].as_str().unwrap_or(""), format!("throng --resume {session} --repo \"{}\", then type /apply", f.repo.display()), "{r}");
    assert!(stderr.contains("NOT applied: 1 file(s) stay pending") && stderr.contains("To apply anyway: throng --resume"), "{stderr}");
    // The line people read says it too.
    let f = Fixture::new(&PREEXISTING_FILES);
    let (code, stderr) = f.print_plain(json!([edit("README.md", "calc", "calc, documented"), done()]));
    assert_eq!(code, 3, "{stderr}");
    assert!(stderr.contains("NOT verified") && stderr.contains("NOT applied") && stderr.contains("then type /apply"), "{stderr}");
    assert_eq!(f.disk("README.md"), "calc\n");
}

/// `--mode ask` never ends verified_change: ask mode applies nothing,
/// so a change whose checks pass stays pending and exits 3.
#[test]
fn ask_mode_reports_a_passing_change_as_pending() {
    need_python!();
    let f = Fixture::new(&[
        ("throng.toml", "[check.test]\nrun = \"python -m unittest discover -s tests\"\n"),
        ("calc.py", "def add(a, b):\n    return a - b\n"),
        ("tests/test_calc.py", "import unittest\n\nfrom calc import add\n\n\nclass T(unittest.TestCase):\n    def test_add(self):\n        self.assertEqual(add(2, 3), 5)\n"),
    ]);
    let (code, r, stderr, _) = f.print_result(json!([edit("calc.py", "return a - b", "return a + b"), done()]), &["--mode", "ask"]);
    let v = &r["verdict"];
    assert_eq!((code, v["outcome"].as_str()), (3, Some("not_verified")), "{r}\n{stderr}");
    assert!(v["note"].as_str().unwrap_or("").contains("pending: ask mode does not apply changes"), "{v}");
    assert_eq!((v["checks"]["passed"].as_u64(), v["checks"]["failed"].as_u64()), (Some(1), Some(0)), "the checks passed: {v}");
    assert_eq!(f.disk("calc.py"), "def add(a, b):\n    return a - b\n", "ask mode applies nothing");
    assert!(stderr.contains("NOT applied") && stderr.contains("To apply: throng --resume"), "{stderr}");
}

/// A lint profile that sorts before the test profile is never the
/// check. With `[check.lint]` passing and `[check.test]` failing, the change
/// is not verified, and no gate entry says "test: pass".
#[test]
fn a_lint_profile_before_the_test_profile_is_not_the_check() {
    need_python!();
    let lint = "python -c \\\"pass\\\"";
    let f = Fixture::new(&[
        ("throng.toml", &format!("[check.lint]\nrun = \"{lint}\"\n\n[check.test]\nrun = \"python -m unittest discover -s tests\"\n")),
        ("calc.py", "def add(a, b):\n    return a + b\n"),
        ("tests/test_calc.py", "import unittest\n\nfrom calc import add\n\n\nclass T(unittest.TestCase):\n    def test_add(self):\n        self.assertEqual(add(2, 3), 5)\n"),
    ]);
    f.config("[session]\nfix_rounds = 0\n");
    let (code, v, stderr) = f.print_json(json!([edit("calc.py", "return a + b", "return a * b"), done()]));
    assert_eq!((code, v["outcome"].as_str()), (3, Some("not_verified")), "{v}\n{stderr}");
    assert_eq!(v["checks"]["command"], "python -m unittest discover -s tests", "{v}");
    let gates = v["gates"].as_array().cloned().unwrap_or_default();
    assert!(!gates.iter().any(|g| g["name"] == "test" && g["status"] == "pass"), "{v}");
    assert!(!gates.iter().any(|g| g["name"] == "lint"), "lint is not the main check: {v}");
    assert_eq!(f.disk("calc.py"), "def add(a, b):\n    return a + b\n", "nothing is applied");
}

/// A repository whose only checks are lint and build has no main
/// check: a lint pass never verifies a change. With no test run of the
/// agent's to replay, the change is unchecked (exit 3) and the note says why.
#[test]
fn lint_and_build_alone_never_verify() {
    need_python!();
    let ok = "python -c \\\"pass\\\"";
    let f = Fixture::new(&[("throng.toml", &format!("[check.lint]\nrun = \"{ok}\"\n\n[check.build]\nrun = \"{ok}\"\n")), ("calc.py", "def add(a, b):\n    return a - b\n")]);
    f.config("[session]\nfix_rounds = 0\n");
    let (code, v, stderr) = f.print_json(json!([edit("calc.py", "return a - b", "return a * b"), done()]));
    assert_eq!((code, v["outcome"].as_str()), (3, Some("unchecked_change")), "{v}\n{stderr}");
    assert!(v["note"].as_str().unwrap_or("").contains("run no tests") && v["note"].as_str().unwrap_or("").contains("[check.test]"), "{v}");
    assert!(!v["gates"].as_array().cloned().unwrap_or_default().iter().any(|g| g["status"] == "pass"), "{v}");
    assert_eq!(f.disk("calc.py"), "def add(a, b):\n    return a - b\n", "nothing is applied");
}

/// A linter configured under its tool's name (`[check.ruff]`) is not a test
/// either: it is never the main check, and its pass never reads "test: pass".
#[test]
fn a_linter_named_for_its_tool_never_verifies() {
    need_python!();
    let ok = "python -c \\\"pass\\\"";
    let f = Fixture::new(&[
        ("throng.toml", &format!("[check.ruff]\nrun = \"{ok}\"\n")),
        ("calc.py", "def add(a, b):\n    return a + b\n"),
        ("tests/test_calc.py", "import unittest\n\nfrom calc import add\n\n\nclass T(unittest.TestCase):\n    def test_add(self):\n        self.assertEqual(add(2, 3), 5)\n"),
    ]);
    f.config("[session]\nfix_rounds = 0\n");
    let (code, v, stderr) = f.print_json(json!([edit("calc.py", "return a + b", "return a * b"), done()]));
    assert_eq!((code, v["outcome"].as_str()), (3, Some("unchecked_change")), "{v}\n{stderr}");
    assert!(!v["gates"].as_array().cloned().unwrap_or_default().iter().any(|g| g["name"] == "test" && g["status"] == "pass"), "{v}");
    assert_eq!(f.disk("calc.py"), "def add(a, b):\n    return a + b\n", "nothing is applied");
}

/// The README edit beside failing tests, with a gate list that leaves out
/// "test" (so the check only informs the fix rounds): still not applied.
#[test]
fn a_readme_edit_beside_failing_tests_is_not_applied_when_the_gate_omits_test() {
    need_python!();
    let f = Fixture::new(&PREEXISTING_FILES);
    f.config("[session]\ngate = [\"secrets\"]\n");
    let (code, r, stderr, _) = f.print_result(json!([edit("README.md", "calc", "calc, documented"), done()]), &[]);
    assert_eq!((code, r["verdict"]["outcome"].as_str()), (3, Some("not_verified")), "{r}\n{stderr}");
    assert_eq!(f.disk("README.md"), "calc\n", "not applied");
    assert_eq!(r["not_applied"]["files"], json!(["README.md"]), "{r}");
}

/// Ask mode with the agent's replayed test run as the check: a passing
/// change is pending, never verified_change, and nothing is written.
#[test]
fn ask_mode_with_a_replayed_check_is_pending() {
    need_python!();
    let mut f = Fixture::django(0);
    f.env.push(("THRONG_DETECT_CHECKS".into(), "0".into()));
    let lead = json!([edit("djlike/calc.py", "return a - b", "return a + b"), run_cmd("python tests/runtests.py calc_tests"), done()]);
    let (code, r, stderr, _) = f.print_result(lead, &["--mode", "ask", "--yes"]);
    let v = &r["verdict"];
    assert_eq!((code, v["outcome"].as_str()), (3, Some("not_verified")), "{r}\n{stderr}");
    assert_eq!(v["checks"]["source"], "agent_replay", "{v}");
    assert!(v["note"].as_str().unwrap_or("").contains("ask mode does not apply changes"), "{v}");
    assert_eq!(f.disk("djlike/calc.py"), "def add(a, b):\n    return a - b\n", "ask mode applies nothing");
}

/// A command whose exit code and last summary hide an earlier failing test
/// run (`A || B`) is never replayed as a pass.
#[test]
fn a_chained_test_command_does_not_hide_a_failing_run() {
    need_python!();
    let mut f = Fixture::django(0);
    write(
        &f.repo,
        &[("tests/other_tests/__init__.py", ""), ("tests/other_tests/tests.py", "import unittest\n\n\nclass Other(unittest.TestCase):\n    def test_ok(self):\n        self.assertTrue(True)\n")],
    );
    f.env.push(("THRONG_DETECT_CHECKS".into(), "0".into()));
    f.config("[session]\nfix_rounds = 0\n");
    let lead = json!([edit("djlike/calc.py", "return a - b", "return a * b"), run_cmd("python tests/runtests.py calc_tests || python tests/runtests.py other_tests"), done()]);
    let (code, v, stderr) = f.print_json(lead);
    assert_ne!(v["outcome"], "verified_change", "{v}\n{stderr}");
    assert_eq!(code, 3, "{v}");
    let calc = std::fs::read_to_string(f.repo.join("djlike").join("calc.py")).unwrap();
    assert!(calc.contains("a - b"), "nothing is applied: {calc}");
}

/// A pytest repository whose Python has no pytest: the change is unchecked
/// (exit 3) with a note that names pytest and how to configure a check,
/// never "not verified, 1 test failing".
#[test]
fn pytest_missing_is_unchecked_with_a_note() {
    need_python!();
    let f = Fixture::pytest_missing();
    let check = json!({"text": "", "calls": [{"name": "check", "args": {}}]});
    let (code, v, stderr, stdout) = f.print_json_full(json!([check, edit("calc.py", "return a - b", "return a + b"), done()]));
    assert_eq!((code, v["outcome"].as_str()), (3, Some("unchecked_change")), "{v}\n{stderr}");
    // The lead's own check call says its runner is missing, not that a test failed.
    let told = stdout
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .any(|e| e["name"] == "check" && e["phase"] == "end" && e["output"].as_str().unwrap_or("").contains("could not run: pytest is not installed. This is not a test failure"));
    assert!(told, "{stdout}");
    let note = v["note"].as_str().unwrap_or("");
    assert!(note.contains("pytest is not installed") && note.contains("[check.test]") && note.contains("throng.toml"), "{note}");
    assert_eq!(v["checks"]["unavailable"], "pytest");
    assert_eq!(v["checks"]["ran"], false);
    assert_eq!(v["checks"]["failed"], 0);
    assert_eq!(v["evidence"], "none");
    // `throng check --json` says where the check came from and what is missing.
    let (code, c) = f.check_json();
    assert_eq!(code, 2, "{c}");
    assert_eq!((c["source"].as_str(), c["unavailable"].as_str(), c["command"].as_str()), (Some("detected"), Some("pytest"), Some("python -m pytest -q")), "{c}");
}

/// The agent ends its turn without running a test, and the detected check
/// cannot run (npm's eslint is missing): it is asked once to run the
/// project's tests, and that run is replayed.
#[test]
fn an_agent_that_ran_no_test_is_asked_once_and_its_run_is_replayed() {
    need_python!();
    let f = Fixture::django(12);
    let lead = json!([edit("djlike/calc.py", "return a - b", "return a + b"), done(), run_cmd("python tests/runtests.py calc_tests"), done()]);
    let (code, v, stderr) = f.print_json(lead);
    assert_eq!((code, v["outcome"].as_str()), (0, Some("verified_change")), "{v}\n{stderr}");
    assert_eq!(v["checks"]["source"], "agent_replay");
    assert_eq!(v["checks"]["replay"][0]["candidate"]["passed"], 2, "{v}");
}
