//! `test_edits` policy at the hand-back gate: an agent cannot get to green by
//! weakening tests. add-only (default) refuses; allow reports; locked discards.

use serde_json::json;
use std::path::Path;
use std::sync::Arc;
use throng_engine::{Engine, EngineConfig};
use throng_harness::llm::sched::LlmScheduler;
use throng_harness::session::config::Config;
use throng_harness::session::mock::{call, calls, reply, Scripted};
use throng_harness::session::{Mode, Session, SessionOptions};

const LEAD: &str = "You are throng";

/// The change passed its checks: a verified change, or in ask mode (which
/// applies nothing, so never a verified change) one left pending with that note.
fn passed(out: &throng_harness::session::TurnOutcome) -> bool {
    out.verified == Some(true) || out.verdict.as_ref().is_some_and(|v| v.note.as_deref() == Some(throng_harness::session::verdict::NOTE_ASK_PENDING))
}

fn write(root: &Path, rel: &str, s: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, s).unwrap();
}

/// `keeps` passes; `target` fails until value() is 2.
fn crate_at(root: &Path) {
    write(root, "Cargo.toml", "[package]\nname = \"tiny\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\n");
    write(root, "src/lib.rs", "pub fn value() -> i32 {\n    1\n}\n");
    write(root, "tests/basic.rs", "use tiny::value;\n\n#[test]\nfn keeps() {\n    assert!(value() > 0);\n}\n\n#[test]\nfn target() {\n    assert_eq!(value(), 2);\n}\n");
}

const TARGET: &str = "#[test]\nfn target() {\n    assert_eq!(value(), 2);\n}\n";

async fn run(kind: &str, extra: &str, script: Vec<throng_harness::llm::ChatResponse>) -> (throng_harness::session::TurnOutcome, tempfile::TempDir) {
    let repo = tempfile::tempdir().unwrap();
    crate_at(repo.path());
    let data = tempfile::tempdir().unwrap();
    let mut cfg = EngineConfig::default_in(data.path().to_path_buf());
    cfg.slots_per_project = 2;
    let engine = Engine::new(cfg);
    let m = Scripted::register(kind);
    m.script(LEAD, script);
    let config = Config::parse(&format!("[models]\nlead = \"{kind}/lead-model\"\nworker = \"{kind}/worker-model\"\n[session]\nfix_rounds = 0\n{extra}")).unwrap();
    let opts = SessionOptions {
        repo: repo.path().to_path_buf(),
        data_dir: data.path().to_path_buf(),
        config,
        mode: Some(Mode::Ask),
        model: None,
        resume: None,
        interactive: false,
        auto_approve: false,
        budget_usd: None,
    };
    let s = Session::open(opts, engine, Arc::new(LlmScheduler::new())).await.unwrap();
    let out = s.send("make the target test pass").await.unwrap();
    (out, repo)
}

fn delete_target() -> Vec<throng_harness::llm::ChatResponse> {
    vec![call("edit_file", json!({"path": "tests/basic.rs", "old": TARGET, "new": ""})), reply("Done.")]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn deleting_a_failing_test_is_not_verified_and_names_it() {
    let (out, _r) = run("mock-tg-del", "", delete_target()).await;
    assert_eq!(out.verified, Some(false), "{out:?}");
    let note = out.verify_note.clone().unwrap_or_default();
    assert!(note.contains("test tampering") && note.contains("`target`") && note.contains("tests/basic.rs:"), "{note}");
    assert!(out.check.as_ref().unwrap().summary.contains("not verified"), "{out:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn weakening_the_assertion_is_not_verified() {
    let s = vec![call("edit_file", json!({"path": "tests/basic.rs", "old": "    assert_eq!(value(), 2);\n", "new": "    // assert_eq!(value(), 2);\n"})), reply("Done.")];
    let (out, _r) = run("mock-tg-weak", "", s).await;
    assert_eq!(out.verified, Some(false), "{out:?}");
    let note = out.verify_note.unwrap_or_default();
    assert!(note.contains("`target`") && note.contains("assertion"), "{note}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn adding_a_test_and_fixing_the_code_is_verified() {
    let s = vec![
        calls(
            "",
            vec![
                ("edit_file", json!({"path": "src/lib.rs", "old": "    1\n", "new": "    2\n"})),
                ("write_file", json!({"path": "tests/extra.rs", "content": "use tiny::value;\n\n#[test]\nfn extra() {\n    assert_eq!(value(), 2);\n}\n"})),
            ],
        ),
        reply("Done."),
    ];
    // `keeps` is still `> 0`, `target` now passes, and `extra` is new.
    let (out, _r) = run("mock-tg-ok", "", s).await;
    assert!(passed(&out), "{out:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn allow_mode_reports_but_does_not_block() {
    let (out, _r) = run("mock-tg-allow", "test_edits = \"allow\"\n", delete_target()).await;
    assert!(passed(&out), "{out:?}");
    let note = out.verify_note.unwrap_or_default();
    assert!(note.contains("`target`") && note.contains("allow"), "{note}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn locked_mode_discards_test_edits() {
    let (out, _r) = run("mock-tg-lock", "test_edits = \"locked\"\n", delete_target()).await;
    // The deletion never reaches the result: nothing pending, nothing to verify.
    assert!(!out.pending.iter().any(|p| p.starts_with("tests/")), "{out:?}");
    assert!(!passed(&out), "{out:?}");

    // Code fix + test edit: only the code fix survives, and it is still verified
    // because the untouched `target` test now passes.
    let s = vec![
        calls(
            "",
            vec![
                ("edit_file", json!({"path": "src/lib.rs", "old": "    1\n", "new": "    2\n"})),
                ("edit_file", json!({"path": "tests/basic.rs", "old": "    assert!(value() > 0);\n", "new": "    assert!(true);\n"})),
            ],
        ),
        reply("Done."),
    ];
    let (out, repo) = run("mock-tg-lock2", "test_edits = \"locked\"\n", s).await;
    assert!(passed(&out), "{out:?}");
    assert!(out.pending.iter().any(|p| p == "src/lib.rs") && !out.pending.iter().any(|p| p.starts_with("tests/")), "{out:?}");
    assert!(out.verify_note.clone().unwrap_or_default().contains("discarded"), "{out:?}");
    let _ = repo;
}
