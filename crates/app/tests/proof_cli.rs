//! The proof gate through the real binary: `throng -p --json` on a Python
//! (pytest) repository with a scripted lead and examiner
//! (`THRONG_TEST_SCRIPT`), so no model is called. Covers the exit code, the
//! verdict's `proof` gate and field, `--no-proof` and `--examiner`.
//!
//! The fixture's `add` subtracts; its one existing test passes either way,
//! so only the examiner's test tells a wrong fix from a right one.

use serde_json::{json, Value};
use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

const EXE: &str = env!("CARGO_BIN_EXE_throng");
const MODEL: &str = "mock-proofcli/lead";
const EXAMINER: &str = "You are the examiner";
const KEPT: &str = "from calc import add\n\n\ndef test_sum():\n    assert add(2, 3) == 5\n";

fn pytest_available() -> bool {
    Command::new("python").args(["-m", "pytest", "--version"]).output().map(|o| o.status.success()).unwrap_or(false)
}

macro_rules! need_pytest {
    () => {
        if !pytest_available() {
            if std::env::var_os("CI").is_some() {
                panic!("CI must have python -m pytest");
            }
            println!("skipped: python -m pytest is not available");
            return;
        }
    };
}

struct Fixture {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    repo: PathBuf,
}

impl Fixture {
    fn new() -> Fixture {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_path_buf();
        let repo = root.join("repo");
        std::fs::create_dir_all(repo.join("tests")).unwrap();
        std::fs::write(repo.join("pytest.ini"), "[pytest]\n").unwrap();
        std::fs::write(repo.join("calc.py"), "def add(a, b):\n    return a - b\n").unwrap();
        std::fs::write(repo.join("tests").join("test_calc.py"), "from calc import add\n\n\ndef test_add_zero():\n    assert add(2, 0) == 2\n").unwrap();
        std::fs::create_dir_all(root.join("home")).unwrap();
        std::fs::write(root.join("home").join("config.toml"), "").unwrap();
        Fixture { _tmp: tmp, root, repo }
    }

    fn calc(&self) -> String {
        std::fs::read_to_string(self.repo.join("calc.py")).unwrap().replace("\r\n", "\n")
    }

    fn proof_files(&self) -> Vec<String> {
        std::fs::read_dir(self.repo.join("tests")).unwrap().flatten().map(|e| e.file_name().to_string_lossy().to_string()).filter(|n| n.contains("throng_proof")).collect()
    }

    /// `throng -p <goal> --json` isolated from the user's config, data and keys.
    fn print_json(&self, lead: Value, extra: &[&str]) -> (i32, Value, String) {
        let script = json!({"kind": "mock-proofcli", "scripts": [
            {"match": EXAMINER, "replies": [{"text": format!("<file path=\"tests/test_throng_proof_0.py\">\n{KEPT}</file>\n")}]},
            {"match": "You are throng", "replies": lead},
        ]});
        let sp = self.root.join("script.json");
        std::fs::write(&sp, script.to_string()).unwrap();
        let mut c = Command::new(EXE);
        c.current_dir(&self.repo)
            .env("THRONG_HOME", self.root.join("home").join("data"))
            .env("THRONG_CONFIG", self.root.join("home").join("config.toml"))
            .env("THRONG_CLAUDE", self.root.join("no-claude").join(if cfg!(windows) { "claude.exe" } else { "claude" }))
            .env("OLLAMA_HOST", "127.0.0.1:9")
            .env("CLAUDE_CONFIG_DIR", self.root.join("no-claude"))
            .env("THRONG_TEST_SCRIPT", &sp)
            .env_remove("CLAUDE_CODE_OAUTH_TOKEN")
            .stdin(Stdio::null());
        for (k, _) in std::env::vars() {
            if k.ends_with("_API_KEY") {
                c.env_remove(k);
            }
        }
        c.args(["-p", "add(a, b) in calc.py must return the sum a + b.", "--json", "--model", MODEL, "--repo"]).arg(&self.repo).args(extra);
        let o = run(c, 240);
        let stdout = String::from_utf8_lossy(&o.stdout).to_string();
        let stderr = String::from_utf8_lossy(&o.stderr).to_string();
        let results: Vec<Value> = stdout.lines().filter_map(|l| serde_json::from_str::<Value>(l).ok()).filter(|v| v["type"] == "result").collect();
        assert_eq!(results.len(), 1, "exactly one result line\nstdout:\n{stdout}\nstderr:\n{stderr}");
        (o.status.code().unwrap_or(-1), results[0].clone(), stderr)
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

fn edit(new: &str) -> Value {
    json!({"text": "", "calls": [{"name": "edit_file", "args": {"path": "calc.py", "old": "return a - b", "new": new}}]})
}

fn proof_gate(v: &Value) -> Option<String> {
    v["gates"].as_array()?.iter().find(|g| g["name"] == "proof").and_then(|g| g["status"].as_str()).map(String::from)
}

/// A wrong fix that the existing test accepts: exit 3, not_verified, the
/// proof gate failed, no proof file in the repository. Apply policy `best`
/// (the default) writes it as the turn's best attempt and the verdict says
/// so; `--apply verified` keeps it out of the files.
#[test]
fn wrong_fix_exits_3_on_the_proof_gate() {
    need_pytest!();
    let f = Fixture::new();
    // One fix round: the worker hears the failing test once, then the verdict.
    std::fs::write(f.root.join("home").join("config.toml"), "[session]\nfix_rounds = 1\n").unwrap();
    let (code, r, err) = f.print_json(json!([edit("return abs(a - b)"), {"text": "Fixed add."}, {"text": "Done."}]), &[]);
    let v = &r["verdict"];
    assert_eq!((code, v["outcome"].as_str()), (3, Some("not_verified")), "{r}\n{err}");
    assert_eq!(proof_gate(v).as_deref(), Some("fail"), "{v}");
    assert_eq!(v["evidence"], "existing_tests");
    assert_eq!(v["proof"]["kept"], json!([{"name": "test_sum", "file": "tests/test_throng_proof_0.py"}]), "{v}");
    assert_eq!(v["proof"]["candidate_failures"], json!(["tests/test_throng_proof_0.py::test_sum"]), "{v}");
    assert_eq!(v["proof"]["examiner_model"], MODEL, "the examiner defaults to the session's model");
    assert_eq!(v["applied"], true, "{v}");
    assert!(v["note"].as_str().unwrap_or("").contains("written to your files as the turn's best attempt"), "{v}");
    assert_eq!(f.calc(), "def add(a, b):\n    return abs(a - b)\n");
    assert!(f.proof_files().is_empty());

    let f = Fixture::new();
    std::fs::write(f.root.join("home").join("config.toml"), "[session]\nfix_rounds = 1\n").unwrap();
    let (code, r, err) = f.print_json(json!([edit("return abs(a - b)"), {"text": "Fixed add."}, {"text": "Done."}]), &["--apply", "verified"]);
    assert_eq!((code, r["verdict"]["applied"].as_bool()), (3, Some(false)), "{r}\n{err}");
    assert_eq!(f.calc(), "def add(a, b):\n    return a - b\n");
}

/// `--no-proof`: the old behaviour (the existing test accepts the wrong fix),
/// no examiner call, no proof gate.
#[test]
fn no_proof_flag_turns_the_gate_off() {
    need_pytest!();
    let f = Fixture::new();
    let (code, r, err) = f.print_json(json!([edit("return abs(a - b)"), {"text": "Fixed add."}]), &["--no-proof"]);
    let v = &r["verdict"];
    assert_eq!((code, v["outcome"].as_str()), (0, Some("verified_change")), "{r}\n{err}");
    assert_eq!(proof_gate(v), None, "{v}");
    assert!(v.get("proof").is_none(), "{v}");
}

/// The right fix with `--examiner`: exit 0, evidence proof, the examiner
/// named, the kept test absent from the repository and from files_changed.
#[test]
fn right_fix_exits_0_with_proof_evidence() {
    need_pytest!();
    let f = Fixture::new();
    let (code, r, err) = f.print_json(json!([edit("return a + b"), {"text": "Fixed add."}]), &["--examiner", "mock-proofcli/examiner"]);
    let v = &r["verdict"];
    assert_eq!((code, v["outcome"].as_str(), v["evidence"].as_str()), (0, Some("verified_change"), Some("proof")), "{r}\n{err}");
    assert_eq!(proof_gate(v).as_deref(), Some("pass"));
    assert_eq!(v["proof"]["examiner_model"], "mock-proofcli/examiner");
    assert_eq!(v["files_changed"], json!(["calc.py"]));
    assert!(f.calc().contains("return a + b"));
    assert!(f.proof_files().is_empty());
}
