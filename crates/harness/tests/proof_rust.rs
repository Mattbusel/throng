//! The independent proof gate on a Rust (cargo test) repository, end to end:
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
const GOAL: &str = "tiny::add(a, b) must return the sum a + b.";

fn write(root: &Path, rel: &str, s: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, s).unwrap();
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
    write(r, "Cargo.toml", "[package]\nname = \"tiny\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\n");
    write(r, "src/lib.rs", "pub fn add(a: i64, b: i64) -> i64 {\n    a - b\n}\n");
    write(r, "tests/basic.rs", "use tiny::add;\n\n#[test]\nfn adds_zero() {\n    assert_eq!(add(2, 0), 2);\n}\n");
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

fn exam_reply(files: &[(&str, &str)]) -> throng_harness::llm::ChatResponse {
    reply(&files.iter().map(|(p, b)| format!("<file path=\"{p}\">\n```rust\n{b}```\n</file>\n")).collect::<String>())
}

const KEPT: &str = "use tiny::add;\n\n#[test]\nfn sums_two_numbers() {\n    assert_eq!(add(2, 3), 5);\n}\n";
const COMPILE_ERROR: &str = "use tiny::multiply;\n\n#[test]\nfn multiplies() {\n    assert_eq!(multiply(2, 3), 6);\n}\n";
const PASSES_ON_BASE: &str = "use tiny::add;\n\n#[test]\nfn adds_zero_again() {\n    assert_eq!(add(7, 0), 7);\n}\n";

fn three_tests() -> throng_harness::llm::ChatResponse {
    exam_reply(&[("tests/throng_proof_0.rs", KEPT), ("tests/throng_proof_1.rs", COMPILE_ERROR), ("tests/throng_proof_2.rs", PASSES_ON_BASE)])
}

fn edit(new: &str) -> throng_harness::llm::ChatResponse {
    call("edit_file", json!({"path": "src/lib.rs", "old": "    a - b\n", "new": new}))
}

fn disk(e: &Env, rel: &str) -> String {
    std::fs::read_to_string(e.repo.path().join(rel)).unwrap().replace("\r\n", "\n")
}

fn proof_files_on_disk(root: &Path) -> Vec<String> {
    std::fs::read_dir(root.join("tests")).unwrap().flatten().map(|e| e.file_name().to_string_lossy().to_string()).filter(|n| n.contains("throng_proof")).collect()
}

fn gate<'a>(v: &'a Verdict, name: &str) -> Option<&'a str> {
    v.gates.iter().find(|g| g.name == name).map(|g| g.status.as_str())
}

/// (a) a panicking assertion is kept, (b) a compile error is discarded, (c) a
/// test that passes on the base is discarded, (e) the right fix passes:
/// verified_change with evidence "proof", (g) the proof tests stay out of the
/// user's tree and diff.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn right_fix_is_verified_by_proof_and_proof_tests_stay_out_of_the_tree() {
    let e = env();
    let m = Scripted::register("mock-proof-rs-ok");
    m.script(EXAMINER_ROLE, vec![three_tests()]);
    m.script(LEAD, vec![edit("    a + b // WORKER_ONLY_MARK\n"), reply("Fixed add.")]);
    let s = Session::open(opts(&e, "mock-proof-rs-ok", "[proof]\ntests = 3\n"), e.engine.clone(), e.sched.clone()).await.unwrap();
    let out = s.send(GOAL).await.unwrap();
    let v = out.verdict.clone().expect("verdict");
    assert_eq!(v.outcome, Outcome::VerifiedChange, "{v:?}");
    assert_eq!(v.evidence, "proof", "{v:?}");
    assert_eq!(gate(&v, "proof"), Some("pass"), "{:?}", v.gates);
    let p = v.proof.clone().unwrap();
    assert_eq!(p.kept, vec![throng_harness::proof::Kept { name: "sums_two_numbers".into(), file: "tests/throng_proof_0.rs".into() }], "{p:?}");
    let reason = |n: &str| p.discarded.iter().find(|d| d.name == n).map(|d| d.reason.clone()).unwrap_or_else(|| panic!("{n} not discarded: {p:?}"));
    assert!(reason("tests/throng_proof_1.rs").contains("does not compile"), "{p:?}");
    assert!(reason("adds_zero_again").contains("passes on the base"), "{p:?}");
    assert_eq!(v.files_changed, vec!["src/lib.rs".to_string()]);
    assert!(disk(&e, "src/lib.rs").contains("a + b"));
    assert!(proof_files_on_disk(e.repo.path()).is_empty());
    assert!(!s.pending_diff().contains("throng_proof"));
    let reqs = m.requests.lock();
    let seen: String = reqs.iter().filter(|r| r.messages[0].content.contains(EXAMINER_ROLE)).flat_map(|r| r.messages.iter().map(|m| m.content.clone())).collect::<Vec<_>>().join("\n");
    assert!(seen.contains("pub fn add") && seen.contains("`tiny`"), "{seen}");
    assert!(!seen.contains("WORKER_ONLY_MARK"), "the examiner must not see the diff");
}

/// (d) a wrong fix the existing test accepts fails the kept proof test:
/// not_verified, exit 3, the worker hears the panic, nothing is applied.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wrong_fix_fails_the_proof_gate() {
    let e = env();
    let m = Scripted::register("mock-proof-rs-bad");
    m.script(EXAMINER_ROLE, vec![exam_reply(&[("tests/throng_proof_0.rs", KEPT)])]);
    m.script(LEAD, vec![edit("    (a - b).abs()\n"), reply("Fixed add."), reply("Should be fine.")]);
    let s = Session::open(opts(&e, "mock-proof-rs-bad", "[proof]\ntests = 1\n[session]\nfix_rounds = 1\n"), e.engine.clone(), e.sched.clone()).await.unwrap();
    let out = s.send(GOAL).await.unwrap();
    let v = out.verdict.clone().unwrap();
    assert_eq!((v.outcome, v.exit_code), (Outcome::NotVerified, 3), "{v:?}");
    assert_eq!(gate(&v, "proof"), Some("fail"));
    assert_eq!(v.proof.as_ref().unwrap().candidate_failures, vec!["tests/throng_proof_0.rs::sums_two_numbers".to_string()]);
    assert_eq!(disk(&e, "src/lib.rs"), "pub fn add(a: i64, b: i64) -> i64 {\n    a - b\n}\n");
    let reqs = m.requests.lock();
    let fb = reqs.iter().filter(|r| r.messages[0].content.contains(LEAD)).flat_map(|r| r.messages.iter()).find(|m| m.content.contains("independent acceptance test")).map(|m| m.content.clone());
    let fb = fb.expect("proof feedback reached the worker");
    assert!(fb.contains("sums_two_numbers") && fb.contains("panicked"), "{fb}");
}

/// (f) nothing kept (a compile error and a passing test): evidence stays on
/// the existing tests and the verdict says "proof: none kept".
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_kept_test_means_no_proof_claim() {
    let e = env();
    let m = Scripted::register("mock-proof-rs-none");
    m.script(EXAMINER_ROLE, vec![exam_reply(&[("tests/throng_proof_0.rs", COMPILE_ERROR), ("tests/throng_proof_1.rs", PASSES_ON_BASE)])]);
    m.script(LEAD, vec![edit("    a + b\n"), reply("Fixed add.")]);
    let s = Session::open(opts(&e, "mock-proof-rs-none", ""), e.engine.clone(), e.sched.clone()).await.unwrap();
    let out = s.send(GOAL).await.unwrap();
    let v = out.verdict.clone().unwrap();
    assert_eq!(v.outcome, Outcome::VerifiedChange, "{v:?}");
    assert_eq!(v.evidence, "existing_tests");
    assert_eq!(gate(&v, "proof"), Some("none_kept"));
    assert!(v.note.as_deref().unwrap_or("").contains("proof: none kept"), "{v:?}");
    assert!(v.proof.unwrap().kept.is_empty());
}

/// `--keep-proof-tests` (`[proof] keep_tests = true`): the kept test joins the change.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn keep_proof_tests_adds_the_kept_test_to_the_change() {
    let e = env();
    let m = Scripted::register("mock-proof-rs-keep");
    m.script(EXAMINER_ROLE, vec![exam_reply(&[("tests/throng_proof_0.rs", KEPT), ("tests/throng_proof_1.rs", PASSES_ON_BASE)])]);
    m.script(LEAD, vec![edit("    a + b\n"), reply("Fixed add.")]);
    let s = Session::open(opts(&e, "mock-proof-rs-keep", "[proof]\nkeep_tests = true\n"), e.engine.clone(), e.sched.clone()).await.unwrap();
    let out = s.send(GOAL).await.unwrap();
    let v = out.verdict.clone().unwrap();
    assert_eq!((v.outcome, v.evidence.as_str()), (Outcome::VerifiedChange, "proof"), "{v:?}");
    assert_eq!(proof_files_on_disk(e.repo.path()), vec!["throng_proof_0.rs".to_string()], "only the kept test is added");
    assert!(v.files_changed.contains(&"tests/throng_proof_0.rs".to_string()), "{:?}", v.files_changed);
}
