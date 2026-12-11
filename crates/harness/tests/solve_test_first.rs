//! Solve pattern, wave 1: one test-first agent that the engine proves alone;
//! the reproduction + patch flow runs only when that fails.

use serde_json::json;
use std::path::Path;
use std::sync::Arc;
use throng_engine::{Engine, EngineConfig};
use throng_harness::llm::sched::LlmScheduler;
use throng_harness::llm::{ChatResponse, ProviderConfig};
use throng_harness::session::mock::{call, reply, Scripted};
use throng_harness::swarm::{Pattern, Swarm, SwarmResult, SwarmSpec};

fn write(root: &Path, rel: &str, s: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, s).unwrap();
}

const LIB: &str = "pub fn add(a: i32, b: i32) -> i32 {\n    a - b\n}\n\npub fn double(x: i32) -> i32 {\n    x * 2\n}\n";
const FAILING: &str = "use tiny::*;\n#[test]\nfn adds() {\n    assert_eq!(add(2, 3), 5);\n}\n";
const PASSING: &str = "use tiny::*;\n#[test]\nfn adds_zero() {\n    assert_eq!(add(0, 0), 0);\n}\n";

fn pc(kind: &str, model: &str) -> ProviderConfig {
    ProviderConfig { kind: kind.into(), base_url: None, api_key: None, model: model.into(), concurrency: None, rpm: None, price_in: None, price_out: None }
}

fn edit(old: &str, new: &str) -> serde_json::Value {
    json!({"path": "src/lib.rs", "old": old, "new": new})
}

fn finish() -> ChatResponse {
    call("finish", json!({"summary": "done"}))
}

fn first_message(r: &throng_harness::llm::ChatRequest) -> String {
    r.messages.iter().take(3).map(|m| m.content.clone()).collect::<Vec<_>>().join("\n")
}

struct Run {
    r: SwarmResult,
    m: Arc<Scripted>,
}

impl Run {
    fn requests_of(&self, agent: &str) -> Vec<throng_harness::llm::ChatRequest> {
        self.m.requests.lock().iter().filter(|q| first_message(q).contains(&format!("agent {agent}"))).cloned().collect()
    }
}

async fn run(kind: &str, scripts: Vec<(&str, Vec<ChatResponse>)>, tweak: impl FnOnce(&mut SwarmSpec)) -> Run {
    let repo = tempfile::tempdir().unwrap();
    write(repo.path(), "Cargo.toml", "[package]\nname = \"tiny\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\n");
    write(repo.path(), "src/lib.rs", LIB);
    write(repo.path(), "tests/existing.rs", "use tiny::*;\n#[test]\nfn doubles() {\n    assert_eq!(double(4), 8);\n}\n");
    let data = tempfile::tempdir().unwrap();
    let engine = Engine::new(EngineConfig::default_in(data.path().to_path_buf()));
    let m = Scripted::register(kind);
    for (agent, replies) in scripts {
        m.script(&format!("agent {agent}"), replies);
    }
    m.script("", vec![reply("done")]);
    let mut spec = SwarmSpec::new(repo.path().to_path_buf(), "add() subtracts instead of adding", Pattern::Solve, 4, pc(kind, "main-model"));
    spec.stream_tokens = false;
    spec.learn = false;
    spec.max_steps = 8;
    spec.solve_repro = Some(1);
    spec.solve_patch = Some(2);
    tweak(&mut spec);
    let sw = Swarm::prepare(spec, engine, Arc::new(LlmScheduler::new())).await.unwrap();
    let r = sw.run().await.unwrap();
    drop((repo, data));
    Run { r, m }
}

fn test_first(test: &str, fix: Vec<serde_json::Value>) -> Vec<ChatResponse> {
    let mut v = vec![call("write_file", json!({"path": "tests/repro.rs", "content": test}))];
    for e in fix {
        v.push(call("edit_file", e));
    }
    v.push(finish());
    v
}

fn patches() -> Vec<(&'static str, Vec<ChatResponse>)> {
    vec![("patch-0", vec![call("edit_file", edit("a - b", "a + b")), finish()]), ("patch-1", vec![call("edit_file", edit("a - b", "a + b")), finish()])]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_correct_test_first_attempt_is_proven_by_one_agent() {
    let run = run("mock-tf-a", vec![("testfirst-0", test_first(FAILING, vec![edit("a - b", "a + b")]))], |_| {}).await;
    let s = run.r.solve.clone().expect("solve report");
    assert!(s.wave1_proved, "{}", run.r.summary);
    assert_eq!((s.waves_used, s.agents_started), (1, 1));
    assert_eq!(s.phases.len(), 1);
    assert_eq!(s.phases[0].phase, "test-first");
    assert!(s.phases[0].tokens > 0);
    assert_eq!(run.r.winner.as_deref(), Some("testfirst-0"));
    assert!(run.requests_of("repro-").is_empty() && run.requests_of("patch-").is_empty());
    assert!(run.r.verified.as_ref().map(|v| v.ok).unwrap_or(false), "{:?}", run.r.verified);
    assert!(run.r.summary.contains("wave 1 alone proved it: yes"), "{}", run.r.summary);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_test_that_passes_on_base_is_rejected_and_the_fallback_gets_its_output() {
    let mut scripts = vec![("testfirst-0", test_first(PASSING, vec![edit("a - b", "a + b")]))];
    scripts.extend(patches());
    let run = run("mock-tf-b", scripts, |_| {}).await;
    let s = run.r.solve.clone().unwrap();
    assert!(!s.wave1_proved);
    assert!(s.phases.iter().any(|p| p.phase == "reproduce") && s.phases.iter().any(|p| p.phase.starts_with("patch-wave")), "{s:?}");
    assert!(s.agents_started >= 3, "{s:?}");
    for agent in ["repro-0", "patch-0"] {
        let reqs = run.requests_of(agent);
        assert!(!reqs.is_empty(), "{agent} did not run");
        let text: String = reqs.iter().flat_map(|q| q.messages.iter().map(|m| m.content.clone())).collect::<Vec<_>>().join("\n");
        assert!(text.contains("Earlier test-first attempt testfirst-0"), "{agent}: {text}");
        assert!(text.contains("does not reproduce"), "{agent}");
        assert!(text.contains("a + b"), "{agent} should see wave 1's diff");
        assert!(text.contains("fn adds_zero"), "{agent} should see wave 1's test");
    }
    assert_ne!(run.r.winner.as_deref(), Some("testfirst-0"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fix_that_breaks_an_existing_test_is_rejected() {
    let mut scripts = vec![("testfirst-0", test_first(FAILING, vec![edit("a - b", "a + b"), edit("x * 2", "x * 3")]))];
    scripts.extend(patches());
    let run = run("mock-tf-c", scripts, |_| {}).await;
    let s = run.r.solve.clone().unwrap();
    assert!(!s.wave1_proved, "{}", run.r.summary);
    assert_ne!(run.r.winner.as_deref(), Some("testfirst-0"));
    let text: String = run.requests_of("patch-0").iter().flat_map(|q| q.messages.iter().map(|m| m.content.clone())).collect::<Vec<_>>().join("\n");
    assert!(text.contains("Earlier test-first attempt"), "{text}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reproduction_agents_use_the_cheapest_model_when_roles_are_not_set() {
    // No planner role: the cheapest ladder rung is used.
    let run1 = run("mock-tf-d", patches(), |s| s.ladder = vec![pc("mock-tf-d", "cheap-model"), pc("mock-tf-d", "strong-model")]).await;
    let repro = run1.requests_of("repro-0");
    assert!(!repro.is_empty() && repro.iter().all(|q| q.model == "cheap-model"), "{:?}", repro.iter().map(|q| q.model.clone()).collect::<Vec<_>>());
    // An explicit planner (explorer) model wins.
    let run2 = run("mock-tf-e", patches(), |s| s.planner = Some(pc("mock-tf-e", "planner-model"))).await;
    let repro = run2.requests_of("repro-0");
    assert!(!repro.is_empty() && repro.iter().all(|q| q.model == "planner-model"));
}
