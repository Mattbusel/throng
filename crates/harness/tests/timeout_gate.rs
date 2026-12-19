//! The hand-back gate never accepts a change whose check timed out. Here the
//! change makes the check print a passing summary and then hang (as a test
//! run does when a non-daemon thread or a child holding the output pipe keeps
//! it from exiting). The unit's result is the timeout: the gate must not read
//! "1 passed" from its partial output, compare it with the baseline, call it
//! "verified (0 pre-existing failures unchanged)" and, in verified mode,
//! write the change to the repository.

use serde_json::json;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use throng_engine::sandbox::Level;
use throng_engine::{Engine, EngineConfig};
use throng_harness::llm::sched::LlmScheduler;
use throng_harness::session::config::Config;
use throng_harness::session::mock::{call, reply, Scripted};
use throng_harness::session::verdict::Outcome;
use throng_harness::session::{Mode, Session, SessionOptions};

const LEAD: &str = "You are throng";

fn write(root: &Path, rel: &str, s: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, s).unwrap();
}

/// Prints a pytest-style passing summary; when `mode.txt` says `hang`, then
/// waits far past the time limit.
fn hanging_check() -> String {
    let run = if cfg!(windows) {
        "findstr hang mode.txt >NUL && (echo ===== 1 passed in 0.01s ===== & ping -n 60 127.0.0.1 >NUL) || echo ===== 1 passed in 0.01s ====="
    } else {
        "if grep -q hang mode.txt; then echo '===== 1 passed in 0.01s ====='; sleep 60; else echo '===== 1 passed in 0.01s ====='; fi"
    };
    format!("[check.test]\nrun = \"{}\"\n", run.replace('\\', "\\\\").replace('"', "\\\""))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_change_whose_check_hangs_after_a_passing_summary_is_not_accepted_or_applied() {
    let repo = tempfile::tempdir().unwrap();
    write(repo.path(), "throng.toml", &hanging_check());
    write(repo.path(), "mode.txt", "ok\n");
    let data = tempfile::tempdir().unwrap();
    let mut cfg = EngineConfig::default_in(data.path().to_path_buf());
    cfg.slots_per_project = 2;
    cfg.sandbox = Some(Level::Off);
    cfg.persist_cache = false;
    cfg.job_timeout = Duration::from_secs(3);
    let engine = Engine::new(cfg);
    let m = Scripted::register("mock-timeout-gate");
    m.script(LEAD, vec![call("edit_file", json!({"path": "mode.txt", "old": "ok\n", "new": "hang\n"})), reply("Done.")]);
    let config = Config::parse("[models]\nlead = \"mock-timeout-gate/lead-model\"\nworker = \"mock-timeout-gate/worker-model\"\n[session]\nfix_rounds = 0\n[proof]\nenabled = false\n").unwrap();
    let opts = SessionOptions {
        repo: repo.path().to_path_buf(),
        data_dir: data.path().to_path_buf(),
        config,
        mode: Some(Mode::Verified),
        model: None,
        resume: None,
        interactive: false,
        auto_approve: false,
        budget_usd: None,
    };
    let s = Session::open(opts, engine, Arc::new(LlmScheduler::new())).await.unwrap();
    let out = s.send("make mode hang").await.unwrap();
    let check = out.check.clone().expect("the hand-back check ran");
    assert!(check.units.iter().any(|u| u.timed_out), "the check timed out: {check:?}");
    assert!(!check.ok, "the gate accepted a timed-out check: {:?} / {:?}", check.summary, out.verify_note);
    assert!(out.applied.is_empty(), "a change whose check timed out was applied: {:?}", out.applied);
    assert_eq!(std::fs::read_to_string(repo.path().join("mode.txt")).unwrap(), "ok\n", "the repository was changed");
    let v = out.verdict.as_ref().expect("verdict");
    assert_eq!(v.outcome, Outcome::NotVerified, "{v:?}");
    assert!(v.note.as_deref().is_some_and(|n| n.contains("did not finish") && n.contains("timed out after 3 s")), "{:?}", v.note);
}
