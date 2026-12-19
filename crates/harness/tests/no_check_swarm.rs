//! upgrade F3: a swarm on a repository with no main check (a Python suite of
//! more than 50 test files, or only lint and build checks) starts no agent,
//! since none of their work could be verified, and its result says why:
//! status "unchecked" and "no check: ... set [check.test] in throng.toml",
//! never a silent "no change passed". `throng ci`, MCP `throng_swarm` and
//! `throng run` report that result.

use serde_json::json;
use std::path::Path;
use std::sync::Arc;
use throng_engine::{Engine, EngineConfig};
use throng_harness::llm::sched::LlmScheduler;
use throng_harness::llm::ProviderConfig;
use throng_harness::session::mock::{call, reply, Scripted};
use throng_harness::swarm::{Pattern, Swarm, SwarmSpec, STATUS_UNCHECKED};

fn write(root: &Path, rel: &str, s: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, s).unwrap();
}

async fn run(kind: &str, repo: &Path) -> (Arc<Scripted>, throng_harness::swarm::SwarmResult) {
    let data = tempfile::tempdir().unwrap();
    let engine = Engine::new(EngineConfig::default_in(data.path().to_path_buf()));
    let m = Scripted::register(kind);
    m.script("agent w-", vec![call("edit_file", json!({"path": "calc.py", "old": "a - b", "new": "a + b"})), call("finish", json!({"summary": "done"}))]);
    m.script("", vec![reply("done")]);
    let pc = ProviderConfig { kind: kind.into(), base_url: None, api_key: None, model: "m".into(), concurrency: None, rpm: None, price_in: None, price_out: None };
    let mut spec = SwarmSpec::new(repo.to_path_buf(), "add must return the sum", Pattern::FanOut, 2, pc);
    spec.stream_tokens = false;
    spec.learn = false;
    spec.max_steps = 4;
    let sw = Swarm::prepare(spec, engine, Arc::new(LlmScheduler::new())).await.unwrap();
    let r = sw.run().await.unwrap();
    drop(data);
    (m, r)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_large_python_suite_starts_no_agent_and_says_why() {
    let repo = tempfile::tempdir().unwrap();
    write(repo.path(), "setup.py", "from setuptools import setup\nsetup(name='big')\n");
    write(repo.path(), "calc.py", "def add(a, b):\n    return a - b\n");
    for i in 0..51 {
        write(repo.path(), &format!("tests/test_{i}.py"), "def test_ok():\n    assert True\n");
    }
    let (m, r) = run("mock-nocheck-large", repo.path()).await;
    assert_eq!(r.status, STATUS_UNCHECKED, "{r:?}");
    assert_eq!(r.summary, "no check: the suite is too large to run on every change; set [check.test] in throng.toml");
    assert!(r.verified.is_none() && r.patch.is_none() && r.branch.is_none(), "{r:?}");
    assert!(m.requests.lock().is_empty(), "no agent started");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn lint_and_build_checks_alone_start_no_agent() {
    let repo = tempfile::tempdir().unwrap();
    let ok = if cfg!(windows) { "cmd /C exit 0" } else { "true" };
    write(repo.path(), "throng.toml", &format!("[check.lint]\nrun = \"{ok}\"\n\n[check.build]\nrun = \"{ok}\"\n"));
    write(repo.path(), "calc.py", "def add(a, b):\n    return a - b\n");
    let (m, r) = run("mock-nocheck-lint", repo.path()).await;
    assert_eq!(r.status, STATUS_UNCHECKED, "{r:?}");
    assert!(r.summary.starts_with("no check: this repository's checks (build, lint) run no tests"), "{}", r.summary);
    assert!(m.requests.lock().is_empty(), "no agent started");
}

/// A swarm whose setup fails (here the repository is gone before it runs)
/// reports its error result instead of hanging: the error result took the
/// snapshot lock twice in one statement, a deadlock.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_swarm_whose_setup_fails_reports_the_error() {
    let repo = tempfile::tempdir().unwrap();
    let gone = repo.path().join("repo");
    write(&gone, "calc.py", "def add(a, b):\n    return a - b\n");
    let data = tempfile::tempdir().unwrap();
    let engine = Engine::new(EngineConfig::default_in(data.path().to_path_buf()));
    let kind = "mock-nocheck-gone";
    Scripted::register(kind);
    let pc = ProviderConfig { kind: kind.into(), base_url: None, api_key: None, model: "m".into(), concurrency: None, rpm: None, price_in: None, price_out: None };
    let mut spec = SwarmSpec::new(gone.clone(), "add must return the sum", Pattern::FanOut, 1, pc);
    spec.stream_tokens = false;
    spec.learn = false;
    let sw = Swarm::prepare(spec, engine, Arc::new(LlmScheduler::new())).await.unwrap();
    std::fs::remove_dir_all(&gone).unwrap();
    let run = tokio::spawn(async move { sw.run().await });
    let r = tokio::time::timeout(std::time::Duration::from_secs(120), run).await.expect("the swarm hung on its error result").unwrap().unwrap();
    assert!(r.status.starts_with("error:"), "{r:?}");
    drop(data);
}
