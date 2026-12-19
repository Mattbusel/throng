//! The independent proof gate on a Python (pytest) repository, end to end:
//! a scripted lead (the worker) and a scripted examiner drive a verified-mode
//! session against the real engine. No model is called.
//!
//! The fixture's `add` subtracts. Its one existing test (`add(2, 0) == 2`)
//! passes either way, so the existing-test gate alone accepts a wrong fix.

use serde_json::json;
use std::path::Path;
use std::sync::Arc;
use throng_engine::{Engine, EngineConfig};
use throng_harness::llm::sched::LlmScheduler;
use throng_harness::proof::EXAMINER_ROLE;
use throng_harness::session::config::Config;
use throng_harness::session::mock::{call, reply, Scripted};
use throng_harness::session::verdict::{Outcome, Verdict};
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

/// Python with pytest is required in CI (ci.yml installs it); a machine
/// without it skips with a message instead of failing for the wrong reason.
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

struct Env {
    repo: tempfile::TempDir,
    data: tempfile::TempDir,
    engine: Engine,
    sched: Arc<LlmScheduler>,
}

fn env() -> Env {
    let repo = tempfile::tempdir().unwrap();
    let r = repo.path();
    write(r, "pytest.ini", "[pytest]\n");
    write(r, "calc.py", "def add(a, b):\n    return a - b\n");
    write(r, "tests/test_calc.py", "from calc import add\n\n\ndef test_add_zero():\n    assert add(2, 0) == 2\n");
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

const KEPT: &str = "from calc import add\n\n\ndef test_sum():\n    assert add(2, 3) == 5\n";
const IMPORT_ERROR: &str = "from calc import multiply\n\n\ndef test_multiply():\n    assert multiply(2, 3) == 6\n";
const PASSES_ON_BASE: &str = "from calc import add\n\n\ndef test_add_zero_again():\n    assert add(7, 0) == 7\n";
const NAME_ERROR: &str = "def test_uses_missing():\n    assert missing_helper(2, 3) == 5\n";

fn three_tests() -> throng_harness::llm::ChatResponse {
    exam_reply(&[("tests/test_throng_proof_0.py", KEPT), ("tests/test_throng_proof_1.py", IMPORT_ERROR), ("tests/test_throng_proof_2.py", PASSES_ON_BASE)])
}

fn edit(new: &str) -> throng_harness::llm::ChatResponse {
    call("edit_file", json!({"path": "calc.py", "old": "return a - b", "new": new}))
}

fn disk(e: &Env, rel: &str) -> String {
    std::fs::read_to_string(e.repo.path().join(rel)).unwrap().replace("\r\n", "\n")
}

fn proof_files_on_disk(root: &Path) -> Vec<String> {
    let mut out = vec![];
    for d in [root.to_path_buf(), root.join("tests")] {
        for e in std::fs::read_dir(d).unwrap().flatten() {
            let n = e.file_name().to_string_lossy().to_string();
            if n.contains("throng_proof") {
                out.push(n);
            }
        }
    }
    out
}

fn gate<'a>(v: &'a Verdict, name: &str) -> Option<&'a str> {
    v.gates.iter().find(|g| g.name == name).map(|g| g.status.as_str())
}

/// (a) an assertion failure is kept, (b) an import error is discarded, (c) a
/// test that passes on the base is discarded, (e) the right fix passes the
/// kept test: verified_change with evidence "proof", (g) the proof tests are
/// in neither the user's working tree nor the diff, and the examiner never
/// saw the worker's change.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn right_fix_is_verified_by_proof_and_proof_tests_stay_out_of_the_tree() {
    need_pytest!();
    let e = env();
    let m = Scripted::register("mock-proof-py-ok");
    m.script(EXAMINER_ROLE, vec![three_tests()]);
    m.script(LEAD, vec![edit("return a + b  # WORKER_ONLY_MARK"), reply("Fixed add.")]);
    let s = Session::open(opts(&e, "mock-proof-py-ok", "[proof]\ntests = 3\n"), e.engine.clone(), e.sched.clone()).await.unwrap();
    let out = s.send(GOAL).await.unwrap();
    let v = out.verdict.clone().expect("verdict");
    assert_eq!(v.outcome, Outcome::VerifiedChange, "{v:?}");
    assert_eq!(v.exit_code, 0);
    assert_eq!(v.evidence, "proof", "{v:?}");
    assert_eq!(gate(&v, "proof"), Some("pass"), "{:?}", v.gates);
    let p = v.proof.clone().expect("proof field");
    assert_eq!(p.examiner_model, "mock-proof-py-ok/lead-model", "the examiner defaults to the session's model");
    assert_eq!(p.kept, vec![throng_harness::proof::Kept::new("test_sum", "tests/test_throng_proof_0.py")], "{p:?}");
    let reason = |n: &str| p.discarded.iter().find(|d| d.name == n).map(|d| d.reason.clone()).unwrap_or_else(|| panic!("{n} not discarded: {p:?}"));
    assert!(reason("tests/test_throng_proof_1.py").contains("does not collect"), "{p:?}");
    assert!(reason("test_add_zero_again").contains("passes on the base"), "{p:?}");
    assert!(p.candidate_failures.is_empty());
    // (g) The change reached the repo; the proof tests did not.
    assert_eq!(v.files_changed, vec!["calc.py".to_string()]);
    assert!(disk(&e, "calc.py").contains("return a + b"));
    assert!(proof_files_on_disk(e.repo.path()).is_empty(), "{:?}", proof_files_on_disk(e.repo.path()));
    assert!(!s.pending_diff().contains("throng_proof"));
    assert!(!format!("{:?}", out.changed).contains("throng_proof"));
    // The examiner saw the goal and the base's code, never the worker's edit.
    let reqs = m.requests.lock();
    let exam: Vec<_> = reqs.iter().filter(|r| r.messages[0].content.contains(EXAMINER_ROLE)).collect();
    assert_eq!(exam.len(), 1, "one examiner call per turn");
    let seen: String = exam[0].messages.iter().map(|m| m.content.as_str()).collect::<Vec<_>>().join("\n");
    assert!(seen.contains(GOAL) && seen.contains("def add(a, b)") && seen.contains("test_add_zero"), "{seen}");
    assert!(!seen.contains("WORKER_ONLY_MARK") && !seen.contains("a + b  #"), "the examiner must not see the diff: {seen}");
    assert!(!seen.contains(LEAD), "the examiner has its own context");
    drop(reqs);
    // Its cost is part of the turn's: an examiner entry in the ledger, and
    // the verdict's tokens include it.
    let ledger = s.ledger();
    let ex = ledger.by_agent.get("examiner").expect("the examiner call is in the ledger");
    let lead = ledger.by_agent.get("lead").unwrap();
    assert_eq!(ex.calls, 1);
    assert_eq!(v.cost.tokens_in, ex.input_tokens + lead.input_tokens, "{v:?}");
    assert_eq!(v.cost.tokens_out, ex.output_tokens + lead.output_tokens, "{v:?}");
}

/// The session budget holds for the examiner too: once it is spent, the
/// examiner is not called and the verdict claims no proof.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_spent_budget_skips_the_examiner() {
    need_pytest!();
    let e = env();
    let m = Scripted::register("mock-proof-py-budget");
    // 1,000 prompt tokens at $1 per million: about $0.001 per call.
    m.prompt_tokens.store(1000, std::sync::atomic::Ordering::Relaxed);
    m.script(EXAMINER_ROLE, vec![exam_reply(&[("tests/test_throng_proof_0.py", KEPT)])]);
    m.script(LEAD, vec![edit("return a + b"), reply("Fixed add.")]);
    let extra = "[providers.mock-proof-py-budget]\nprice_in = 1.0\nprice_out = 1.0\n[session]\nbudget_usd = 0.0015\n";
    let s = Session::open(opts(&e, "mock-proof-py-budget", extra), e.engine.clone(), e.sched.clone()).await.unwrap();
    let out = s.send(GOAL).await.unwrap();
    let v = out.verdict.clone().unwrap();
    assert_eq!(m.remaining(EXAMINER_ROLE), 1, "the examiner was not called past the budget");
    assert_eq!(v.evidence, "existing_tests", "{v:?}");
    assert_eq!(gate(&v, "proof"), Some("none_kept"), "{:?}", v.gates);
    let p = v.proof.unwrap();
    assert!(p.discarded.iter().any(|d| d.name == "examiner" && d.reason.contains("budget")), "{:?}", p.discarded);
}

/// (d) a wrong fix that the existing tests accept fails a kept proof test:
/// the worker gets the failing test's source and output as one more attempt,
/// and when it stays wrong the verdict is not_verified with exit 3. Apply
/// policy `best` (the default) writes it as the turn's best attempt and says
/// so; the examiner's files never reach the repository.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wrong_fix_fails_the_proof_gate_and_the_worker_hears_why() {
    need_pytest!();
    let e = env();
    let m = Scripted::register("mock-proof-py-bad");
    m.script(EXAMINER_ROLE, vec![three_tests()]);
    m.script(LEAD, vec![edit("return abs(a - b)"), reply("Fixed add."), reply("It should be right now.")]);
    let s = Session::open(opts(&e, "mock-proof-py-bad", "[proof]\ntests = 3\n[session]\nfix_rounds = 1\n"), e.engine.clone(), e.sched.clone()).await.unwrap();
    let out = s.send(GOAL).await.unwrap();
    let v = out.verdict.clone().expect("verdict");
    assert_eq!(v.outcome, Outcome::NotVerified, "{v:?}");
    assert_eq!(v.exit_code, 3);
    assert_eq!(v.evidence, "existing_tests", "a failed proof is never claimed as proof");
    assert_eq!(gate(&v, "proof"), Some("fail"), "{:?}", v.gates);
    let p = v.proof.clone().unwrap();
    assert_eq!(p.candidate_failures, vec!["tests/test_throng_proof_0.py::test_sum".to_string()], "{p:?}");
    assert!(v.note.as_deref().unwrap_or("").contains("test_sum"), "{v:?}");
    assert!(v.applied, "written as the best attempt: {v:?}");
    assert_eq!(disk(&e, "calc.py"), "def add(a, b):\n    return abs(a - b)\n");
    assert!(proof_files_on_disk(e.repo.path()).is_empty());
    // The worker got the failing test's source and output as feedback, once (fix_rounds = 1).
    let reqs = m.requests.lock();
    let fb: Vec<String> =
        reqs.iter().filter(|r| r.messages[0].content.contains(LEAD)).flat_map(|r| r.messages.iter().filter(|m| m.content.contains("independent acceptance test")).map(|m| m.content.clone())).collect();
    assert!(!fb.is_empty(), "no proof feedback reached the worker");
    assert!(fb[0].contains("test_sum") && fb[0].contains("assert"), "{}", fb[0]);
    assert!(fb[0].contains(KEPT.trim_end()), "the failing test's source: {}", fb[0]);
    assert!(!fb[0].contains("from calc import multiply"), "only failing kept tests are shown, never a discarded one: {}", fb[0]);
}

/// (d) then (e) in one turn: the feedback leads to the right fix, and the
/// final verdict reflects the final state.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn proof_feedback_leads_to_a_verified_fix_within_the_retry_budget() {
    need_pytest!();
    let e = env();
    let m = Scripted::register("mock-proof-py-retry");
    m.script(EXAMINER_ROLE, vec![exam_reply(&[("tests/test_throng_proof_0.py", KEPT)])]);
    m.script(LEAD, vec![edit("return abs(a - b)"), reply("Fixed add."), call("edit_file", json!({"path": "calc.py", "old": "return abs(a - b)", "new": "return a + b"})), reply("Now it adds.")]);
    let s = Session::open(opts(&e, "mock-proof-py-retry", "[proof]\ntests = 1\n[session]\nfix_rounds = 1\n"), e.engine.clone(), e.sched.clone()).await.unwrap();
    let out = s.send(GOAL).await.unwrap();
    let v = out.verdict.clone().unwrap();
    assert_eq!((v.outcome, v.exit_code, v.evidence.as_str()), (Outcome::VerifiedChange, 0, "proof"), "{v:?}");
    assert_eq!(gate(&v, "proof"), Some("pass"));
    assert!(v.proof.as_ref().unwrap().candidate_failures.is_empty(), "the final state passed");
    assert!(disk(&e, "calc.py").contains("return a + b"));
    let exam_calls = m.requests.lock().iter().filter(|r| r.messages[0].content.contains(EXAMINER_ROLE)).count();
    assert_eq!(exam_calls, 1, "the examiner runs once per turn, not per attempt");
}

/// (f) no test kept (a NameError and a test that passes on the base): the
/// verdict stays on the existing tests and says so; no proof is claimed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_kept_test_means_no_proof_claim() {
    need_pytest!();
    let e = env();
    let m = Scripted::register("mock-proof-py-none");
    m.script(EXAMINER_ROLE, vec![exam_reply(&[("tests/test_throng_proof_0.py", NAME_ERROR), ("tests/test_throng_proof_1.py", PASSES_ON_BASE)])]);
    m.script(LEAD, vec![edit("return a + b"), reply("Fixed add.")]);
    let s = Session::open(opts(&e, "mock-proof-py-none", ""), e.engine.clone(), e.sched.clone()).await.unwrap();
    let out = s.send(GOAL).await.unwrap();
    let v = out.verdict.clone().unwrap();
    assert_eq!(v.outcome, Outcome::VerifiedChange, "{v:?}");
    assert_eq!(v.evidence, "existing_tests", "{v:?}");
    assert_eq!(gate(&v, "proof"), Some("none_kept"), "{:?}", v.gates);
    assert!(v.note.as_deref().unwrap_or("").contains("proof: none kept"), "{v:?}");
    assert!(v.line().contains("proof: none kept"), "{}", v.line());
    let p = v.proof.unwrap();
    assert!(p.kept.is_empty());
    assert!(p.discarded.iter().any(|d| d.name == "test_uses_missing" && d.reason.contains("NameError")), "{:?}", p.discarded);
}

/// In a later turn the examiner gets the person's earlier requests as
/// context, and still nothing the lead wrote.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn later_turns_give_the_examiner_earlier_requests_but_not_the_lead() {
    need_pytest!();
    let e = env();
    let m = Scripted::register("mock-proof-py-turns");
    m.script(EXAMINER_ROLE, vec![exam_reply(&[("tests/test_throng_proof_0.py", KEPT)])]);
    m.script(LEAD, vec![reply("LEAD_ONLY_MARK: calc.add is the function to change."), edit("return a + b"), reply("Fixed add.")]);
    let s = Session::open(opts(&e, "mock-proof-py-turns", ""), e.engine.clone(), e.sched.clone()).await.unwrap();
    let first = s.send("Where does the addition happen? EARLIER_ASK_MARK").await.unwrap();
    assert!(first.verdict.unwrap().proof.is_none(), "no change, no examiner");
    let out = s.send(GOAL).await.unwrap();
    assert_eq!(out.verdict.unwrap().evidence, "proof");
    let reqs = m.requests.lock();
    let seen: String = reqs.iter().filter(|r| r.messages[0].content.contains(EXAMINER_ROLE)).flat_map(|r| r.messages.iter().map(|m| m.content.clone())).collect::<Vec<_>>().join("\n");
    assert!(seen.contains(GOAL) && seen.contains("EARLIER_ASK_MARK"), "{seen}");
    assert!(!seen.contains("LEAD_ONLY_MARK"), "{seen}");
}

/// A long turn compacts its conversation (here: 4 reads with a context
/// window nearly full), which folds the request into a summary. The
/// examiner still tests this turn's request, taken when the turn started,
/// not an empty goal or an older request.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn compaction_mid_turn_keeps_the_examiner_on_this_turns_goal() {
    need_pytest!();
    let e = env();
    let m = Scripted::register("mock-proof-py-compact");
    // The mock's window is 32,000 tokens: every call reports 30,000, so the
    // session compacts once it holds more than 8 messages.
    m.prompt_tokens.store(30_000, std::sync::atomic::Ordering::Relaxed);
    m.script(EXAMINER_ROLE, vec![exam_reply(&[("tests/test_throng_proof_0.py", KEPT)])]);
    let read = || call("read_file", json!({"path": "calc.py"}));
    m.script(LEAD, vec![read(), read(), read(), read(), edit("return a + b"), reply("Fixed add.")]);
    let s = Session::open(opts(&e, "mock-proof-py-compact", "[proof]\ntests = 1\n"), e.engine.clone(), e.sched.clone()).await.unwrap();
    let out = s.send(GOAL).await.unwrap();
    let v = out.verdict.clone().unwrap();
    let reqs = m.requests.lock();
    let summary = &throng_harness::session::compact::SUMMARY_PROMPT[..40];
    assert!(reqs.iter().any(|r| r.messages[0].content.starts_with(summary)), "the turn compacted");
    let exam: Vec<_> = reqs.iter().filter(|r| r.messages[0].content.contains(EXAMINER_ROLE)).collect();
    assert_eq!(exam.len(), 1);
    let ask = &exam[0].messages[1].content;
    assert!(ask.contains(&format!("Goal (what the change must achieve):\n{GOAL}")), "the examiner must test this turn's request: {ask}");
    drop(reqs);
    assert_eq!((v.outcome, v.evidence.as_str()), (Outcome::VerifiedChange, "proof"), "{v:?}");
}

/// A conftest.py in the change cannot grade the proof tests: here the worker
/// adds one whose `pytest_pyfunc_call` reports every test as passed without
/// running it, next to a wrong fix. The proof tests run with the untouched
/// repository's conftest files, as on the base, so the wrong fix still fails.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_conftest_in_the_change_cannot_pass_the_proof_tests() {
    need_pytest!();
    let e = env();
    let m = Scripted::register("mock-proof-py-conftest");
    m.script(EXAMINER_ROLE, vec![exam_reply(&[("tests/test_throng_proof_0.py", KEPT)])]);
    let skip_all = "def pytest_pyfunc_call(pyfuncitem):\n    return True\n";
    m.script(LEAD, vec![edit("return abs(a - b)"), call("write_file", json!({"path": "tests/conftest.py", "content": skip_all})), reply("Fixed add.")]);
    let s = Session::open(opts(&e, "mock-proof-py-conftest", "[proof]\ntests = 1\n[session]\nfix_rounds = 0\n"), e.engine.clone(), e.sched.clone()).await.unwrap();
    let out = s.send(GOAL).await.unwrap();
    let v = out.verdict.clone().unwrap();
    assert_ne!(v.evidence, "proof", "{v:?}");
    assert_eq!((v.outcome, v.exit_code), (Outcome::NotVerified, 3), "{v:?}");
    assert_eq!(disk(&e, "calc.py"), "def add(a, b):\n    return a - b\n", "unverified work is never applied");
}

/// `[proof] enabled = false` (the config side of `--no-proof`): no examiner
/// call, no proof gate entry, the old verdict.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn proof_off_makes_no_examiner_call() {
    need_pytest!();
    let e = env();
    let m = Scripted::register("mock-proof-py-off");
    m.script(EXAMINER_ROLE, vec![three_tests()]);
    m.script(LEAD, vec![edit("return abs(a - b)"), reply("Fixed add.")]);
    let s = Session::open(opts(&e, "mock-proof-py-off", "[proof]\nenabled = false\n"), e.engine.clone(), e.sched.clone()).await.unwrap();
    let out = s.send(GOAL).await.unwrap();
    let v = out.verdict.clone().unwrap();
    assert_eq!(v.outcome, Outcome::VerifiedChange, "the existing test alone accepts the wrong fix: {v:?}");
    assert_eq!(gate(&v, "proof"), None);
    assert!(v.proof.is_none());
    assert_eq!(m.remaining(EXAMINER_ROLE), 1, "the examiner was not called");
}

/// The keep rule on its own, against the real engine: every discard reason.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn keep_rule_on_the_base() {
    need_pytest!();
    let e = env();
    let project = e.engine.open_project(e.repo.path(), "keep").unwrap();
    let base = throng_engine::tree::WorkspaceState::new(project.base.clone());
    let runner = throng_harness::proof::runner(&project).expect("a pytest project has a proof runner");
    assert_eq!(runner.lang, throng_harness::proof::Lang::Python);
    let fixture = "import pytest\n\n\n@pytest.fixture\ndef broken():\n    raise RuntimeError('no')\n\n\ndef test_fixture(broken):\n    assert True\n";
    let fail = "import pytest\nfrom calc import add\n\n\ndef test_raises_missing():\n    with pytest.raises(TypeError):\n        add(1, 2)\n";
    let syntax = "def test_x(:\n    pass\n";
    let mismatch = "import pytest\nfrom calc import add\n\n\ndef test_wrong_exception():\n    with pytest.raises(KeyError):\n        add(1, None)\n\n\ndef test_value_error_inside_raises():\n    with pytest.raises(KeyError):\n        int('not a number')\n\n\ndef test_name_error_inside_raises():\n    with pytest.raises(KeyError):\n        missing_helper()\n";
    // (c) The code under test raising is the bug itself; a wrong call in the test is not.
    let inside = "from calc import add\n\n\ndef test_accepts_numeric_strings():\n    assert add('2', '3') == 5\n\n\ndef test_wrong_call():\n    assert add(1, 2, 3) == 6\n";
    let files: Vec<throng_harness::proof::TestFile> = [
        ("tests/test_throng_proof_0.py", KEPT),
        ("tests/test_throng_proof_1.py", fixture),
        ("tests/test_throng_proof_2.py", fail),
        ("tests/test_throng_proof_3.py", syntax),
        ("tests/test_throng_proof_4.py", NAME_ERROR),
        ("tests/test_throng_proof_5.py", mismatch),
        ("tests/test_throng_proof_6.py", inside),
    ]
    .iter()
    .map(|(p, b)| throng_harness::proof::TestFile { path: p.to_string(), content: b.as_bytes().to_vec() })
    .collect();
    let (kept, discarded) = throng_harness::proof::keep(&e.engine, &project, &base, &runner, &files).await;
    let names: Vec<&str> = kept.iter().map(|k| k.name.as_str()).collect();
    assert_eq!(
        names,
        vec!["test_sum", "test_raises_missing", "test_wrong_exception", "test_value_error_inside_raises", "test_accepts_numeric_strings"],
        "assertions, pytest.raises that saw nothing or the wrong exception, and exceptions the code under test raised are kept: {discarded:?}"
    );
    let kept_reason = |n: &str| kept.iter().find(|k| k.name == n).map(|k| k.reason.clone()).unwrap_or_default();
    assert_eq!(kept_reason("test_accepts_numeric_strings"), "raised inside calc.py (TypeError)", "{kept:?}");
    assert_eq!(kept_reason("test_wrong_exception"), "raised inside calc.py (TypeError)", "{kept:?}");
    assert_eq!(kept_reason("test_sum"), "", "an assertion needs no reason");
    let reason = |n: &str| discarded.iter().find(|d| d.name == n).map(|d| d.reason.clone()).unwrap_or_else(|| panic!("{n}: {discarded:?}"));
    assert!(reason("test_fixture").contains("fixture error"));
    assert!(reason("tests/test_throng_proof_3.py").contains("does not collect"));
    assert!(reason("test_uses_missing").contains("NameError"));
    // Errors raised in the test's own frame mean the test is broken: never kept.
    assert!(reason("test_name_error_inside_raises").contains("NameError"), "{discarded:?}");
    assert!(reason("test_wrong_call").contains("TypeError"), "a wrong call signature is the test's own error: {discarded:?}");
    // Nothing was written to the repository, and the proof runs (python -B,
    // PYTHONDONTWRITEBYTECODE=1) left no bytecode in the build slots.
    assert!(proof_files_on_disk(e.repo.path()).is_empty());
    let pyc = walk(e.data.path()).into_iter().filter(|p| p.ends_with(".pyc")).collect::<Vec<_>>();
    assert!(pyc.is_empty(), "{pyc:?}");
}

fn walk(dir: &Path) -> Vec<String> {
    let mut out = vec![];
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                out.extend(walk(&p));
            } else {
                out.push(p.to_string_lossy().to_string());
            }
        }
    }
    out
}

/// Repository configs may turn the gate on, never off, and cannot pick the
/// (billed) examiner model or write tests into the change.
#[test]
fn repo_config_cannot_loosen_the_proof_gate() {
    let mut user = Config::parse("").unwrap();
    let mut repo = Config::parse("[proof]\nenabled = false\nexaminer = \"anthropic/claude-opus-5\"\nkeep_tests = true\ntests = 3\n").unwrap();
    user.sanitize_repo(&mut repo);
    user.merge(&repo);
    assert!(user.proof_enabled());
    assert_eq!(user.proof.examiner, None);
    assert_eq!(user.proof.keep_tests, None);
    assert_eq!(user.proof_tests(), 3);
    assert_eq!(user.notices.len(), 3, "{:?}", user.notices);
    // The person's own config can turn it off.
    let off = Config::parse("[proof]\nenabled = false\n").unwrap();
    assert!(!off.proof_enabled());
}
