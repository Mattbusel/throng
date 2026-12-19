//! `mutation_gate` makes the hand-back gate require a mutation score on the
//! changed lines: a change whose test is too weak is not verified.

use serde_json::json;
use std::path::Path;
use std::sync::Arc;
use throng_engine::{Engine, EngineConfig};
use throng_harness::llm::sched::LlmScheduler;
use throng_harness::session::config::Config;
use throng_harness::session::mock::{call, reply, Scripted};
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

fn crate_at(root: &Path) {
    write(root, "Cargo.toml", "[package]\nname = \"tiny\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\n");
    write(root, "src/lib.rs", "pub fn value() -> i32 {\n    1\n}\n\n#[cfg(test)]\nmod tests {\n    use super::*;\n    #[test]\n    fn weak() {\n        assert!(value() > 0);\n    }\n}\n");
}

async fn run(kind: &str, extra: &str) -> throng_harness::session::TurnOutcome {
    let repo = tempfile::tempdir().unwrap();
    crate_at(repo.path());
    let data = tempfile::tempdir().unwrap();
    let mut cfg = EngineConfig::default_in(data.path().to_path_buf());
    cfg.slots_per_project = 2;
    let engine = Engine::new(cfg);
    let m = Scripted::register(kind);
    // value() becomes 5 and the only test is `> 0`: most mutants survive.
    m.script(
        LEAD,
        vec![call("edit_file", json!({"path": "src/lib.rs", "old": "    1\n", "new": "    let base = 5;\n    if base > 3 {\n        base + 2\n    } else {\n        base\n    }\n"})), reply("Done.")],
    );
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
    s.send("change value").await.unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn weak_test_is_not_verified_under_a_strict_gate() {
    let out = run("mock-mg-strict", "mutation_gate = 0.9\n").await;
    assert_eq!(out.verified, Some(false), "{out:?}");
    let note = out.verify_note.clone().unwrap_or_default();
    assert!(note.contains("mutation") && note.contains("killed") && note.contains("src/lib.rs:"), "{note}");
    assert!(out.check.as_ref().unwrap().summary.contains("mutation"), "{out:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn without_the_gate_the_same_change_is_verified() {
    let out = run("mock-mg-off", "").await;
    assert!(passed(&out), "{out:?}");
}
