//! The hand-back gate judges against a baseline of the untouched workspace:
//! a repo whose suite already fails is still verifiable when the change
//! breaks nothing that passed before. `strict_verify` keeps the old rule.

use serde_json::json;
use std::path::Path;
use std::sync::Arc;
use throng_engine::{Engine, EngineConfig};
use throng_harness::llm::sched::LlmScheduler;
use throng_harness::session::config::Config;
use throng_harness::session::mock::{call, reply, Scripted};
use throng_harness::session::{Mode, Session, SessionOptions};

const LEAD: &str = "You are throng";

fn write(root: &Path, rel: &str, s: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, s).unwrap();
}

/// One crate, three tests: `keeps` passes, `target` fails until value() is 2,
/// `preexisting` always fails.
fn crate_at(root: &Path) {
    write(root, "Cargo.toml", "[package]\nname = \"tiny\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\n");
    write(
        root,
        "src/lib.rs",
        "pub fn value() -> i32 {\n    1\n}\n\n#[cfg(test)]\nmod tests {\n    use super::*;\n    #[test]\n    fn keeps() {\n        assert!(value() > 0);\n    }\n    #[test]\n    fn target() {\n        assert_eq!(value(), 2);\n    }\n    #[test]\n    fn preexisting() {\n        assert!(false, \"was already broken\");\n    }\n}\n",
    );
}

async fn run(kind: &str, extra: &str, new_value: &str) -> throng_harness::session::TurnOutcome {
    let repo = tempfile::tempdir().unwrap();
    crate_at(repo.path());
    let data = tempfile::tempdir().unwrap();
    let mut cfg = EngineConfig::default_in(data.path().to_path_buf());
    cfg.slots_per_project = 2;
    let engine = Engine::new(cfg);
    let m = Scripted::register(kind);
    m.script(
        LEAD,
        vec![call("edit_file", json!({"path": "src/lib.rs", "old": "    1\n", "new": format!("    {new_value}\n")})), reply("Done.")],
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
    s.send("make target pass").await.unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fixing_the_target_without_breaking_others_is_verified() {
    let out = run("mock-bg-ok", "", "2").await;
    assert_eq!(out.verified, Some(true), "{out:?}");
    let note = out.verify_note.unwrap_or_default();
    assert!(note.contains("verified (1 pre-existing failure unchanged)"), "{note}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn breaking_a_passing_test_is_not_verified_and_names_it() {
    let out = run("mock-bg-break", "", "0").await;
    assert_eq!(out.verified, Some(false), "{out:?}");
    let note = out.verify_note.unwrap_or_default();
    assert!(note.contains("newly failing") && note.contains("keeps"), "{note}");
    assert!(!note.contains("preexisting"), "{note}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn strict_mode_rejects_the_preexisting_failure() {
    let out = run("mock-bg-strict", "strict_verify = true\n", "2").await;
    assert_eq!(out.verified, Some(false), "{out:?}");
}
