//! Per-role models: planner, worker and reviewer agents run on their role's
//! model and lane; with no overrides everything runs on the main model, and
//! token totals are kept per model.

use serde_json::json;
use std::path::Path;
use std::sync::Arc;
use throng_engine::{Engine, EngineConfig};
use throng_harness::llm::sched::LlmScheduler;
use throng_harness::llm::ProviderConfig;
use throng_harness::session::mock::{call, reply, Scripted};
use throng_harness::swarm::{Pattern, Swarm, SwarmSpec};

fn write(root: &Path, rel: &str, s: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, s).unwrap();
}

fn pc(kind: &str, model: &str) -> ProviderConfig {
    ProviderConfig { kind: kind.into(), base_url: None, api_key: None, model: model.into(), concurrency: None, rpm: None, price_in: None, price_out: None }
}

async fn run(kind: &str, tweak: impl FnOnce(&mut SwarmSpec)) -> (Arc<Scripted>, Arc<Swarm>) {
    let repo = tempfile::tempdir().unwrap();
    write(repo.path(), "Cargo.toml", "[package]\nname = \"tiny\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\n");
    write(repo.path(), "src/lib.rs", "pub fn value() -> i32 {\n    1\n}\n");
    let data = tempfile::tempdir().unwrap();
    let engine = Engine::new(EngineConfig::default_in(data.path().to_path_buf()));
    let m = Scripted::register(kind);
    m.script("planner-0", vec![call("finish", json!({"summary": "[\"change value() to 2 in src/lib.rs\"]"}))]);
    m.script(
        "agent w-",
        vec![call("edit_file", json!({"path": "src/lib.rs", "old": "    1\n", "new": "    2\n"})), call("check", json!({})), call("finish", json!({"summary": "done"}))],
    );
    m.script("agent r-", vec![call("check", json!({})), call("finish", json!({"summary": "ok"}))]);
    m.script("", vec![reply("done")]);
    let mut spec = SwarmSpec::new(repo.path().to_path_buf(), "make value 2", Pattern::Pipeline, 1, pc(kind, "main-model"));
    spec.stream_tokens = false;
    spec.learn = false;
    spec.max_steps = 6;
    tweak(&mut spec);
    let sw = Swarm::prepare(spec, engine, Arc::new(LlmScheduler::new())).await.unwrap();
    sw.run().await.unwrap();
    // keep the temp dirs alive until the run ends
    drop((repo, data));
    (m, sw)
}

fn models_for(m: &Scripted, needle: &str) -> Vec<String> {
    m.requests.lock().iter().filter(|r| r.messages.first().map(|x| x.content.contains(needle)).unwrap_or(false)).map(|r| r.model.clone()).collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn roles_run_on_their_own_models() {
    let (m, sw) = run("mock-roles", |s| {
        s.planner = Some(pc("mock-roles", "planner-model"));
        s.worker = Some(pc("mock-roles", "worker-model"));
        s.reviewer = Some(pc("mock-roles", "reviewer-model"));
    })
    .await;
    let plan = models_for(&m, "agent planner-0");
    let work = models_for(&m, "agent w-");
    assert!(!plan.is_empty() && plan.iter().all(|x| x == "planner-model"), "{plan:?}");
    assert!(!work.is_empty() && work.iter().all(|x| x == "worker-model"), "{work:?}");
    let rev = models_for(&m, "agent r-");
    assert!(rev.iter().all(|x| x == "reviewer-model"), "{rev:?}");
    assert!(!m.requests.lock().iter().any(|r| r.model == "main-model"));
    // Tokens are attributed per model, and are separate.
    assert!(sw.budget.model_tokens("planner-model") > 0);
    assert!(sw.budget.model_tokens("worker-model") > 0);
    assert_eq!(sw.budget.model_tokens("main-model"), 0);
    let sum: u64 = sw.budget.models().values().map(|v| v.0).sum();
    assert_eq!(sum, sw.budget.tokens());
    // Each model has its own scheduler lane.
    assert!(sw.sched.lane("mock-roles::planner-model").is_some());
    assert!(sw.sched.lane("mock-roles::worker-model").is_some());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn without_overrides_everything_uses_the_main_model() {
    let (m, sw) = run("mock-main", |_| {}).await;
    let reqs = m.requests.lock();
    assert!(!reqs.is_empty());
    assert!(reqs.iter().all(|r| r.model == "main-model"));
    drop(reqs);
    assert_eq!(sw.budget.models().len(), 1);
    assert_eq!(sw.budget.model_tokens("main-model"), sw.budget.tokens());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_the_overridden_role_changes() {
    let (m, _) = run("mock-partial", |s| s.worker = Some(pc("mock-partial", "cheap-model"))).await;
    assert!(models_for(&m, "agent planner-0").iter().all(|x| x == "main-model"));
    assert!(models_for(&m, "agent w-").iter().all(|x| x == "cheap-model"));
}
