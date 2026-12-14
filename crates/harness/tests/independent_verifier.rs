//! Independent verifier: a second model writes acceptance tests from the goal
//! alone, blind to every fix. A worker result that passes its own check but
//! fails those tests is rejected and the next wave gets the failure; tests that
//! do not fail on the untouched code are not used as a gate.

use serde_json::json;
use std::path::Path;
use std::sync::Arc;
use throng_engine::{Engine, EngineConfig};
use throng_harness::llm::sched::LlmScheduler;
use throng_harness::llm::ProviderConfig;
use throng_harness::session::mock::{call, reply, Scripted};
use throng_harness::swarm::{Escalation, Pattern, Swarm, SwarmResult, SwarmSpec};

fn write(root: &Path, rel: &str, s: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, s).unwrap();
}

fn pc(kind: &str, model: &str) -> ProviderConfig {
    ProviderConfig { kind: kind.into(), base_url: None, api_key: None, model: model.into(), concurrency: None, rpm: None, price_in: None, price_out: None }
}

fn setup() -> (tempfile::TempDir, tempfile::TempDir) {
    let repo = tempfile::tempdir().unwrap();
    write(repo.path(), "Cargo.toml", "[package]\nname = \"tiny\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\n");
    write(repo.path(), "src/lib.rs", "pub fn value() -> i32 {\n    1\n}\n");
    (repo, tempfile::tempdir().unwrap())
}

const WEAK: &str = "// value is computed here\npub fn value() -> i32 {\n    1\n}\n";
const RIGHT: &str = "pub fn value() -> i32 {\n    2\n}\n";

async fn run(kind: &str, acceptance_test: &str) -> (Arc<Scripted>, SwarmResult) {
    let (repo, data) = setup();
    let engine = Engine::new(EngineConfig::default_in(data.path().to_path_buf()));
    let m = Scripted::register(kind);
    m.script("agent v-0", vec![call("write_file", json!({"path": "tests/acceptance.rs", "content": acceptance_test})), call("finish", json!({"summary": "checks value() == 2"}))]);
    // Wave 1 hands in a change that passes the repo's (empty) tests but does not do the job.
    m.script("agent w-0", vec![call("write_file", json!({"path": "src/lib.rs", "content": WEAK})), call("finish", json!({"summary": "done"}))]);
    m.script("agent w-1", vec![call("write_file", json!({"path": "src/lib.rs", "content": RIGHT})), call("finish", json!({"summary": "done"}))]);
    m.script("", vec![reply("done")]);
    let mut spec = SwarmSpec::new(repo.path().to_path_buf(), "make value() return 2", Pattern::FanOut, 2, pc(kind, "cheap"));
    spec.stream_tokens = false;
    spec.learn = false;
    spec.max_steps = 6;
    spec.escalation = Escalation::Adaptive;
    spec.verifier = Some(pc(kind, "other"));
    let sw = Swarm::prepare(spec, engine, Arc::new(LlmScheduler::new())).await.unwrap();
    let r = sw.run().await.unwrap();
    drop(repo);
    (m, r)
}

fn worker_tasks(m: &Scripted, agent: &str) -> Vec<String> {
    m.requests.lock().iter().filter(|r| r.messages.iter().any(|x| x.content.contains(&format!("agent {agent}")))).flat_map(|r| r.messages.iter().map(|x| x.content.clone())).collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn result_failing_the_acceptance_tests_is_rejected_and_the_next_wave_gets_the_failure() {
    let (m, r) = run("mock-indep-a", "#[test]\nfn value_is_two() {\n    assert_eq!(tiny::value(), 2);\n}\n").await;
    let acc = r.acceptance.clone().expect("acceptance report");
    assert!(acc.active, "{acc:?}");
    assert_eq!(acc.files, vec!["tests/acceptance.rs".to_string()]);
    assert!(acc.failing_on_base.iter().any(|t| t.contains("value_is_two")), "{acc:?}");
    assert_eq!((acc.rejected, acc.accepted), (1, 1), "{acc:?}");
    assert_eq!(r.status, "verified", "{}", r.summary);
    assert_eq!(r.winner.as_deref(), Some("w-1"), "{}", r.summary);
    assert_eq!(r.false_done_caught, 1, "the weak wave-1 result is a false done caught");
    // Wave 2 was told why wave 1 failed: the acceptance test's name.
    let w1 = worker_tasks(&m, "w-1").join("\n");
    assert!(w1.contains("value_is_two"), "{w1}");
    // The acceptance tests are not part of the handed-back change.
    assert!(!std::fs::read_to_string(&r.patch.clone().unwrap_or_default()).unwrap_or_default().contains("tests/acceptance.rs"));
    assert_eq!(r.agents, 2, "the verifier is not counted as a worker");
    // ...but they are kept with the run.
    assert!(Path::new(&r.run_dir).join("acceptance/tests/acceptance.rs").exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn acceptance_tests_that_pass_on_the_untouched_code_are_not_a_gate() {
    let (_m, r) = run("mock-indep-b", "#[test]\nfn value_is_positive() {\n    assert!(tiny::value() > 0);\n}\n").await;
    let acc = r.acceptance.clone().expect("acceptance report");
    assert!(!acc.active, "{acc:?}");
    assert!(acc.note.contains("do not reproduce"), "{acc:?}");
    assert_eq!(r.status, "verified");
    assert_eq!(r.winner.as_deref(), Some("w-0"), "wave 1 wins when there is no gate");
}
