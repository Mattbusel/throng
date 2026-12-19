//! Windows: a sandboxed check whose Python child runs a grandchild that
//! writes a per-user cache the way black does. Django's migration tests run
//! black through `subprocess.run`, and under the Windows sandbox they hit the
//! engine's time limit instead of finishing in a second.
//!
//! The cause: the job runs at low integrity, the user's cache folder (made by
//! an earlier unsandboxed run) is medium, so every file the job creates there
//! gets Access denied. CPython's `tempfile` takes Access denied in a folder
//! that exists for a name clash and tries the next name, up to `os.TMP_MAX`
//! (2^31 on Windows) times. The sandbox now points black's and pip's caches
//! into the slot's scratch dir; the user's folder stays read-only to the job.
//!
//! Nothing here touches the real user: the "user cache" is a fixture folder,
//! secrets come from a fake home, and jobs run on a test-only hidden desktop.

#![cfg(windows)]

use std::path::Path;
use std::time::{Duration, Instant};
use throng_engine::sandbox::Level;
use throng_engine::tree::{BaseTree, HashMemo, WorkspaceState};
use throng_engine::{Engine, EngineConfig, Priority};

fn write(p: &Path, s: &str) {
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, s).unwrap();
}

/// CI sets Python up (ci.yml), so there a missing python is a failure, not a
/// silent pass; elsewhere the test skips with a message.
fn have_python() -> bool {
    let ok = std::process::Command::new("python").args(["-c", "import tempfile, subprocess"]).output().map(|o| o.status.success()).unwrap_or(false);
    if !ok {
        assert!(std::env::var_os("CI").is_none(), "CI must have python on PATH: the sandbox's Python tests would pass without running");
        eprintln!("skipped: python is not on PATH");
    }
    ok
}

/// The child: runs the grandchild like Django's `run_formatters` runs black.
const CHILD: &str = r#"import subprocess, sys
r = subprocess.run([sys.executable, "grandchild.py"], capture_output=True, text=True)
print(r.stdout.strip())
print(r.stderr.strip()[-800:])
sys.exit(r.returncode)
"#;

/// The grandchild: black's cache write (black/cache.py): the folder from
/// BLACK_CACHE_DIR, else the per-user cache folder; a temporary file next to
/// the cache file, then a rename.
const GRANDCHILD: &str = r#"import os, tempfile
cache = os.environ.get("BLACK_CACHE_DIR") or r"@USER_CACHE@"
os.makedirs(cache, exist_ok=True)
with tempfile.NamedTemporaryFile(dir=cache, delete=False) as f:
    f.write(b"cache")
os.replace(f.name, os.path.join(cache, "cache.pickle"))
print("grandchild wrote its cache")
"#;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sandboxed_python_grandchild_that_writes_a_user_cache_finishes() {
    if std::env::var_os("THRONG_IN_SANDBOX").is_some() {
        eprintln!("skipped: nested inside a throng sandbox (this test needs a real user environment)");
        return;
    }
    if !have_python() {
        return;
    }
    std::env::set_var("THRONG_JOB_DESKTOP", format!("throng-jobs-test-{}", std::process::id()));
    // Not under temp: temp is writable by every job.
    let fx = tempfile::Builder::new().prefix("sbxpy").tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let (repo, home) = (fx.path().join("repo"), fx.path().join("home"));
    // The cache folder an earlier, unsandboxed black run left behind.
    let user_cache = fx.path().join("usercache").join("black").join("Cache").join("25.11.0");
    std::fs::create_dir_all(&user_cache).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    write(&repo.join("throng.toml"), "[check.test]\nrun = \"python child.py\"\n");
    write(&repo.join("child.py"), CHILD);
    write(&repo.join("grandchild.py"), &GRANDCHILD.replace("@USER_CACHE@", &user_cache.to_string_lossy()));
    let data = tempfile::tempdir().unwrap();
    let mut cfg = EngineConfig::default_in(data.path().to_path_buf());
    cfg.slots_per_project = 1;
    cfg.sandbox = Some(Level::Standard);
    cfg.sandbox_home = Some(home.clone());
    cfg.persist_cache = false;
    // The hang ran to this limit (and, before the retry policy, four times over).
    cfg.job_timeout = Duration::from_secs(30);
    let engine = Engine::new(cfg);
    let project = engine.open_project(&repo, "sbxpy").unwrap();
    let st = WorkspaceState::new(BaseTree::index(&repo, &HashMemo::default()).unwrap());
    let t = Instant::now();
    let r = engine.check(&project, &st, "test", "a1", Priority::Blocking, false).await.unwrap();
    let took = t.elapsed();
    let out = r.units.iter().map(|u| u.output.clone()).collect::<Vec<_>>().join("\n");
    eprintln!("check took {took:?}: {}\n{out}", r.summary);
    assert!(r.ok, "the check failed or hung ({took:?}): {}\n{out}", r.summary);
    assert!(out.contains("grandchild wrote its cache"), "{out}");
    assert!(took < Duration::from_secs(25), "the check took {took:?}");
    assert!(r.sandbox.starts_with("standard"), "{}", r.sandbox);
    // The job could not write the user's folder: its cache went to the slot.
    let left: Vec<_> = std::fs::read_dir(&user_cache).unwrap().flatten().map(|e| e.file_name()).collect();
    assert!(left.is_empty(), "the job wrote the user's cache folder: {left:?}");
}

/// A program that cannot start (here a missing DLL: `0xC0000135`, what a
/// python.exe copied away from its DLL exits with under the sandbox) fails
/// fast, and the check says what the code means instead of a bare number.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sandboxed_program_that_cannot_start_fails_fast_and_says_why() {
    if std::env::var_os("THRONG_IN_SANDBOX").is_some() {
        eprintln!("skipped: nested inside a throng sandbox (this test needs a real user environment)");
        return;
    }
    std::env::set_var("THRONG_JOB_DESKTOP", format!("throng-jobs-test-{}", std::process::id()));
    let fx = tempfile::Builder::new().prefix("sbxns").tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let (repo, home) = (fx.path().join("repo"), fx.path().join("home"));
    std::fs::create_dir_all(&home).unwrap();
    write(&repo.join("throng.toml"), "[check.test]\nrun = \"exit -1073741515\"\n");
    let data = tempfile::tempdir().unwrap();
    let mut cfg = EngineConfig::default_in(data.path().to_path_buf());
    cfg.slots_per_project = 1;
    cfg.sandbox = Some(Level::Standard);
    cfg.sandbox_home = Some(home);
    cfg.persist_cache = false;
    cfg.job_timeout = Duration::from_secs(30);
    let engine = Engine::new(cfg);
    let project = engine.open_project(&repo, "sbxns").unwrap();
    let st = WorkspaceState::new(BaseTree::index(&repo, &HashMemo::default()).unwrap());
    let t = Instant::now();
    let r = engine.check(&project, &st, "test", "a1", Priority::Blocking, false).await.unwrap();
    let took = t.elapsed();
    let out = r.units.iter().map(|u| u.output.clone()).collect::<Vec<_>>().join("\n");
    assert!(!r.ok, "{out}");
    assert!(took < Duration::from_secs(20), "took {took:?}: {out}");
    assert!(out.contains("0xC0000135") && out.contains("a DLL it needs was not found"), "{out}");
    assert!(r.timed_out.is_empty(), "{out}");
}

/// A tool whose cache throng does not know (no variable moves it) still
/// spins at low integrity; the check now costs one time limit instead of
/// four, and its output names the likely cause.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sandboxed_check_that_still_spins_times_out_once_and_names_the_cause() {
    if std::env::var_os("THRONG_IN_SANDBOX").is_some() {
        eprintln!("skipped: nested inside a throng sandbox (this test needs a real user environment)");
        return;
    }
    if !have_python() {
        return;
    }
    std::env::set_var("THRONG_JOB_DESKTOP", format!("throng-jobs-test-{}", std::process::id()));
    let fx = tempfile::Builder::new().prefix("sbxsp").tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let (repo, home) = (fx.path().join("repo"), fx.path().join("home"));
    let user_cache = fx.path().join("usercache").join("othertool");
    std::fs::create_dir_all(&user_cache).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    write(&repo.join("throng.toml"), "[check.test]\nrun = \"python child.py\"\n");
    write(&repo.join("child.py"), CHILD);
    // Always the user's folder: nothing redirects this tool's cache.
    write(&repo.join("grandchild.py"), &GRANDCHILD.replace("os.environ.get(\"BLACK_CACHE_DIR\") or ", "").replace("@USER_CACHE@", &user_cache.to_string_lossy()));
    let data = tempfile::tempdir().unwrap();
    let mut cfg = EngineConfig::default_in(data.path().to_path_buf());
    cfg.slots_per_project = 1;
    cfg.sandbox = Some(Level::Standard);
    cfg.sandbox_home = Some(home);
    cfg.persist_cache = false;
    cfg.job_timeout = Duration::from_secs(5);
    let engine = Engine::new(cfg);
    let project = engine.open_project(&repo, "sbxsp").unwrap();
    let st = WorkspaceState::new(BaseTree::index(&repo, &HashMemo::default()).unwrap());
    let t = Instant::now();
    let r = engine.check(&project, &st, "test", "a1", Priority::Blocking, false).await.unwrap();
    let took = t.elapsed();
    let out = r.units.iter().map(|u| u.output.clone()).collect::<Vec<_>>().join("\n");
    eprintln!("check took {took:?}: {}\n{out}", r.summary);
    assert!(!r.ok, "{out}");
    assert_eq!(r.timed_out, vec!["test".to_string()], "{}\n{out}", r.summary);
    assert!(took < Duration::from_secs(15), "ran more than once: {took:?}\n{out}");
    assert!(out.contains("timed out after 5 s") && out.contains("low integrity") && out.contains("not retried"), "{out}");
    let left: Vec<_> = std::fs::read_dir(&user_cache).unwrap().flatten().map(|e| e.file_name()).collect();
    assert!(left.is_empty(), "the job wrote the user's folder: {left:?}");
}
