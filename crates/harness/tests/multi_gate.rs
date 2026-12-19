//! The hand-back gate needs every profile in `gate`: tests pass but an added
//! key means the change is not verified; an uninstalled tool listed in the
//! gate fails; the default gate is test + secrets.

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
    write(root, "src/lib.rs", "pub fn value() -> i32 {\n    1\n}\n\n#[cfg(test)]\nmod tests {\n    use super::*;\n    #[test]\n    fn ok() {\n        assert!(value() > 0);\n    }\n}\n");
}

async fn run(kind: &str, extra: &str, new: &str) -> throng_harness::session::TurnOutcome {
    let repo = tempfile::tempdir().unwrap();
    crate_at(repo.path());
    let data = tempfile::tempdir().unwrap();
    let mut cfg = EngineConfig::default_in(data.path().to_path_buf());
    cfg.slots_per_project = 2;
    let engine = Engine::new(cfg);
    let m = Scripted::register(kind);
    m.script(LEAD, vec![call("edit_file", json!({"path": "src/lib.rs", "old": "    1\n", "new": new})), reply("Done.")]);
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

const CLEAN: &str = "    2\n";
const KEYED: &str = "    let _k = \"sk-proj-Ab3dE5gH7jK9mN1pQ3sT5vX7zB\";\n    2\n";

#[test]
fn default_gate_is_test_plus_secrets() {
    assert_eq!(Config::default().gate(), vec!["test".to_string(), "secrets".to_string()]);
    let c = Config::parse("gate = [\"test\", \"clippy\"]\n").unwrap();
    assert_eq!(c.gate(), vec!["test".to_string(), "clippy".to_string()]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn clean_change_passes_default_gate() {
    let out = run("mock-mg-clean", "", CLEAN).await;
    assert!(passed(&out), "{out:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn added_key_makes_a_passing_change_not_verified() {
    let out = run("mock-mg-key", "", KEYED).await;
    assert_eq!(out.verified, Some(false), "{out:?}");
    let note = out.verify_note.unwrap_or_default();
    assert!(note.contains("secrets") && note.contains("src/lib.rs"), "{note}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn key_passes_when_secrets_is_not_in_the_gate() {
    let out = run("mock-mg-nosecrets", "gate = [\"test\"]\n", KEYED).await;
    assert!(passed(&out), "{out:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn listed_tool_that_is_not_installed_fails() {
    std::env::set_var("THRONG_TOOLS_HIDDEN", "semgrep");
    let out = run("mock-mg-semgrep", "gate = [\"test\", \"secrets\", \"semgrep\"]\n", CLEAN).await;
    assert_eq!(out.verified, Some(false), "{out:?}");
    let note = out.verify_note.unwrap_or_default();
    assert!(note.contains("not installed"), "{note}");
}
