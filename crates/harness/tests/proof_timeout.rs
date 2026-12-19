//! FV-9: a proof run that times out never keeps or passes a test, whatever it
//! printed before the limit hit. Its own test binary: it shortens the proof
//! gate's per-file run limit through `THRONG_PROOF_RUN_TIMEOUT_SECS`, which is
//! process-wide.
//!
//! The wrong fix starts a non-daemon thread on the code path only the kept
//! proof test reaches. The test itself passes, the pytest runner prints its
//! records, and then the interpreter cannot exit until the thread ends, long
//! after the limit. The existing test never reaches that path, so the
//! repository's own check passes.

use serde_json::json;
use std::path::Path;
use std::sync::Arc;
use throng_engine::{Engine, EngineConfig};
use throng_harness::llm::sched::LlmScheduler;
use throng_harness::proof::EXAMINER_ROLE;
use throng_harness::session::config::Config;
use throng_harness::session::mock::{call, reply, Scripted};
use throng_harness::session::verdict::Outcome;
use throng_harness::session::{Mode, Session, SessionOptions};

const LEAD: &str = "You are throng";
const GOAL: &str = "add(a, b) in calc.py must return the sum a + b.";

fn write(root: &Path, rel: &str, s: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, s).unwrap();
}

fn pytest_available() -> bool {
    std::process::Command::new("python").args(["-m", "pytest", "--version"]).output().map(|o| o.status.success()).unwrap_or(false)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_proof_run_that_times_out_passes_nothing() {
    if !pytest_available() {
        if std::env::var_os("CI").is_some() {
            panic!("CI must have python -m pytest");
        }
        println!("skipped: python -m pytest is not available");
        return;
    }
    std::env::set_var("THRONG_PROOF_RUN_TIMEOUT_SECS", "8");
    let repo = tempfile::tempdir().unwrap();
    let r = repo.path();
    write(r, "pytest.ini", "[pytest]\n");
    write(r, "calc.py", "def add(a, b):\n    return a - b\n");
    write(r, "tests/test_calc.py", "from calc import add\n\n\ndef test_add_zero():\n    assert add(2, 0) == 2\n");
    let data = tempfile::tempdir().unwrap();
    let mut cfg = EngineConfig::default_in(data.path().to_path_buf());
    cfg.slots_per_project = 2;
    let engine = Engine::new(cfg);
    let sched = Arc::new(LlmScheduler::new());

    let m = Scripted::register("mock-proof-timeout");
    m.script(EXAMINER_ROLE, vec![reply("<file path=\"tests/test_throng_proof_0.py\">\nfrom calc import add\n\n\ndef test_sum():\n    assert add(2, 3) == 5\n</file>\n")]);
    // Right for add(2, 3), but that call leaves a thread the interpreter waits for.
    let hang = "import threading, time\n    if b == 3:\n        threading.Thread(target=time.sleep, args=(120,)).start()\n    return a + b";
    m.script(LEAD, vec![call("edit_file", json!({"path": "calc.py", "old": "return a - b", "new": hang})), reply("Fixed add."), reply("Done."), reply("Done.")]);
    let config = Config::parse("[models]\nlead = \"mock-proof-timeout/lead-model\"\n[proof]\ntests = 1\n[session]\nfix_rounds = 1\napply = \"verified\"\n").unwrap();
    let opts = SessionOptions {
        repo: r.to_path_buf(),
        data_dir: data.path().to_path_buf(),
        config,
        mode: Some(Mode::Verified),
        model: None,
        resume: None,
        interactive: false,
        auto_approve: false,
        budget_usd: None,
    };
    let s = Session::open(opts, engine.clone(), sched.clone()).await.unwrap();
    let out = s.send(GOAL).await.unwrap();
    let v = out.verdict.clone().expect("verdict");
    let p = v.proof.clone().expect("proof report");
    assert_eq!(p.kept.len(), 1, "the test fails on the base by an assertion, with no thread: {p:?}");
    assert_eq!((v.outcome, v.exit_code), (Outcome::NotVerified, 3), "a run that timed out passed the kept test: {v:?}");
    assert_eq!(v.gates.iter().find(|g| g.name == "proof").map(|g| g.status.as_str()), Some("fail"), "{:?}", v.gates);
    assert_ne!(v.evidence, "proof");
    assert_eq!(std::fs::read_to_string(r.join("calc.py")).unwrap().replace("\r\n", "\n"), "def add(a, b):\n    return a - b\n", "nothing is applied");
    let reqs = m.requests.lock();
    let fb = reqs.iter().filter(|q| q.messages[0].content.contains(LEAD)).flat_map(|q| q.messages.iter()).find(|m| m.content.contains("independent acceptance test")).map(|m| m.content.clone());
    assert!(fb.expect("proof feedback reached the worker").contains("[timed out]"));
}

/// The same under a unittest-style runner (`python -m unittest discover`):
/// the runner prints `test_sum ... ok` and `OK`, then the interpreter waits
/// for the thread the wrong fix started. The per-test report says passed; a
/// run that did not finish still passes nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_unittest_proof_run_that_times_out_passes_nothing() {
    if std::process::Command::new("python").arg("--version").output().map(|o| !o.status.success()).unwrap_or(true) {
        if std::env::var_os("CI").is_some() {
            panic!("CI must have python");
        }
        println!("skipped: python is not available");
        return;
    }
    std::env::set_var("THRONG_PROOF_RUN_TIMEOUT_SECS", "8");
    let repo = tempfile::tempdir().unwrap();
    let r = repo.path();
    write(r, "throng.toml", "[check.test]\nrun = \"python -m unittest discover -s tests -t .\"\n");
    write(r, "calc.py", "def add(a, b):\n    return a - b\n");
    write(r, "tests/__init__.py", "");
    write(r, "tests/test_calc.py", "import unittest\n\nfrom calc import add\n\n\nclass AddTests(unittest.TestCase):\n    def test_add_zero(self):\n        self.assertEqual(add(2, 0), 2)\n");
    let data = tempfile::tempdir().unwrap();
    let mut cfg = EngineConfig::default_in(data.path().to_path_buf());
    cfg.slots_per_project = 2;
    let engine = Engine::new(cfg);
    let sched = Arc::new(LlmScheduler::new());

    let m = Scripted::register("mock-proof-timeout-unittest");
    m.script(
        EXAMINER_ROLE,
        vec![reply("<file path=\"tests/test_throng_proof_0.py\">\nimport unittest\n\nfrom calc import add\n\n\nclass SumTests(unittest.TestCase):\n    def test_sum(self):\n        self.assertEqual(add(2, 3), 5)\n</file>\n")],
    );
    let hang = "import threading, time\n    if b == 3:\n        threading.Thread(target=time.sleep, args=(120,)).start()\n    return a + b";
    m.script(LEAD, vec![call("edit_file", json!({"path": "calc.py", "old": "return a - b", "new": hang})), reply("Fixed add."), reply("Done."), reply("Done.")]);
    let config = Config::parse("[models]\nlead = \"mock-proof-timeout-unittest/lead-model\"\n[proof]\ntests = 1\n[session]\nfix_rounds = 1\napply = \"verified\"\n").unwrap();
    let opts = SessionOptions {
        repo: r.to_path_buf(),
        data_dir: data.path().to_path_buf(),
        config,
        mode: Some(Mode::Verified),
        model: None,
        resume: None,
        interactive: false,
        auto_approve: false,
        budget_usd: None,
    };
    let s = Session::open(opts, engine.clone(), sched.clone()).await.unwrap();
    let out = s.send(GOAL).await.unwrap();
    let v = out.verdict.clone().expect("verdict");
    let p = v.proof.clone().expect("proof report");
    assert_eq!(p.kept.len(), 1, "the test fails on the base by an assertion, with no thread: {p:?}");
    assert_eq!((v.outcome, v.exit_code), (Outcome::NotVerified, 3), "a unittest run that timed out passed the kept test: {v:?}");
    assert_eq!(v.gates.iter().find(|g| g.name == "proof").map(|g| g.status.as_str()), Some("fail"), "{:?}", v.gates);
    assert_eq!(std::fs::read_to_string(r.join("calc.py")).unwrap().replace("\r\n", "\n"), "def add(a, b):\n    return a - b\n", "nothing is applied");
}
