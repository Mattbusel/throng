//! A check unit that hits the engine's time limit is not cached, and the
//! check used to run it again up to four times: a check that timed out at
//! 20 minutes took 80. Now it is retried at most once, and only when it was
//! still running tests when the limit hit; the result says it timed out.

use std::path::Path;
use std::time::{Duration, Instant};
use throng_engine::sandbox::Level;
use throng_engine::tree::{BaseTree, HashMemo, WorkspaceState};
use throng_engine::{CheckResult, Engine, EngineConfig, Priority};

fn write(p: &Path, s: &str) {
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, s).unwrap();
}

/// A check that appends a line to `counter`, prints `progress`, then waits
/// past the time limit.
fn hanging_check(counter: &Path, progress: &str) -> String {
    let c = counter.display();
    let run = if cfg!(windows) {
        // The fixture path has no spaces (it lives under the target dir).
        format!("echo started>> {c} & {progress} ping -n 60 127.0.0.1 >NUL")
    } else {
        format!("echo started >> '{c}'; {progress} sleep 60")
    };
    format!("[check.test]\nrun = \"{}\"\n", run.replace('\\', "\\\\").replace('"', "\\\""))
}

async fn check_with_limit(repo: &Path, limit: Duration) -> (CheckResult, Duration) {
    let data = tempfile::tempdir().unwrap();
    let mut cfg = EngineConfig::default_in(data.path().to_path_buf());
    cfg.slots_per_project = 1;
    cfg.sandbox = Some(Level::Off);
    cfg.persist_cache = false;
    cfg.job_timeout = limit;
    let engine = Engine::new(cfg);
    let project = engine.open_project(repo, "timeout").unwrap();
    let st = WorkspaceState::new(BaseTree::index(repo, &HashMemo::default()).unwrap());
    let t = Instant::now();
    let r = engine.check(&project, &st, "test", "a1", Priority::Blocking, false).await.unwrap();
    (r, t.elapsed())
}

fn runs(counter: &Path) -> usize {
    std::fs::read_to_string(counter).map(|s| s.lines().filter(|l| l.trim() == "started").count()).unwrap_or(0)
}

fn dump(r: &CheckResult) -> String {
    format!("{}\n{}", r.summary, r.units.iter().map(|u| format!("[{}] exit {} {}", u.unit, u.exit_code, u.output)).collect::<Vec<_>>().join("\n"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_timeout_before_any_test_ran_is_not_retried() {
    let fx = tempfile::Builder::new().prefix("tmo").tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let (repo, counter) = (fx.path().join("repo"), fx.path().join("runs.txt"));
    write(&repo.join("throng.toml"), &hanging_check(&counter, if cfg!(windows) { "echo collecting tests &" } else { "echo collecting tests;" }));
    let (r, took) = check_with_limit(&repo, Duration::from_secs(3)).await;
    assert!(!r.ok, "{}", dump(&r));
    assert_eq!(runs(&counter), 1, "ran {} time(s) in {took:?}: {}", runs(&counter), dump(&r));
    assert_eq!(r.timed_out, vec!["test".to_string()], "{}", dump(&r));
    let out = &r.units[0].output;
    assert!(out.contains("timed out after 3 s"), "{out}");
    assert!(out.contains("not retried"), "{out}");
    assert!(!out.contains("low integrity"), "no sandbox, no sandbox hint: {out}");
    assert!(r.summary.contains("timed out"), "{}", r.summary);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_timeout_while_tests_were_running_is_retried_once() {
    let fx = tempfile::Builder::new().prefix("tmo").tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let (repo, counter) = (fx.path().join("repo"), fx.path().join("runs.txt"));
    write(&repo.join("throng.toml"), &hanging_check(&counter, if cfg!(windows) { "echo test_one ... ok &" } else { "echo 'test_one ... ok';" }));
    let (r, took) = check_with_limit(&repo, Duration::from_secs(3)).await;
    assert!(!r.ok, "{}", dump(&r));
    assert_eq!(runs(&counter), 2, "ran {} time(s) in {took:?}: {}", runs(&counter), dump(&r));
    assert_eq!(r.timed_out, vec!["test".to_string()], "{}", dump(&r));
    let out = &r.units[0].output;
    assert!(out.contains("timed out after 3 s"), "{out}");
    assert!(out.contains("retried once"), "{out}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_command_that_times_out_says_so() {
    let fx = tempfile::Builder::new().prefix("tmo").tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let repo = fx.path().join("repo");
    write(&repo.join("a.txt"), "a\n");
    let data = tempfile::tempdir().unwrap();
    let mut cfg = EngineConfig::default_in(data.path().to_path_buf());
    cfg.slots_per_project = 1;
    cfg.sandbox = Some(Level::Off);
    cfg.persist_cache = false;
    let engine = Engine::new(cfg);
    let project = engine.open_project(&repo, "timeout").unwrap();
    let st = WorkspaceState::new(BaseTree::index(&repo, &HashMemo::default()).unwrap());
    let cmd = if cfg!(windows) { "ping -n 60 127.0.0.1 >NUL" } else { "sleep 60" };
    let out = engine.run_command(&project, &st, "a1", vec![cmd.to_string()], Duration::from_secs(2), false).await.unwrap();
    assert!(out.timed_out, "{}", out.output);
    assert!(out.output.contains("[throng: timed out after 2 s]"), "{}", out.output);
}
