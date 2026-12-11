//! Shared localization brief: one explorer per swarm, the brief reaches every
//! worker right after the shared prefix, bad entries are dropped, it is cached
//! per (repo state, goal), and goals that name files skip the explorer.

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

fn pc(kind: &str) -> ProviderConfig {
    ProviderConfig { kind: kind.into(), base_url: None, api_key: None, model: "m".into(), concurrency: None, rpm: None, price_in: None, price_out: None }
}

const BRIEF: &str = r#"{"files":[{"path":"src/lib.rs","why":"holds value()"},{"path":"src/ghost.rs","why":"does not exist"}],"symbols":[{"path":"src/lib.rs","name":"value","line":1},{"path":"src/lib.rs","name":"nope","line":999}],"root_cause":"value returns 1","plan":"return 2","tests_to_run":["cargo test"]}"#;

fn setup() -> (tempfile::TempDir, tempfile::TempDir) {
    let repo = tempfile::tempdir().unwrap();
    write(repo.path(), "Cargo.toml", "[package]\nname = \"tiny\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\n");
    write(repo.path(), "src/lib.rs", "pub fn value() -> i32 {\n    1\n}\n");
    (repo, tempfile::tempdir().unwrap())
}

async fn run(kind: &str, repo: &Path, data: &Path, goal: &str, workers: usize) -> (Arc<Scripted>, SwarmResult) {
    let engine = Engine::new(EngineConfig::default_in(data.to_path_buf()));
    let m = Scripted::register(kind);
    m.script("agent e-0", vec![call("finish", json!({"summary": format!("here you go: {BRIEF}")}))]);
    for i in 0..workers {
        m.script(&format!("agent w-{i}"), vec![call("edit_file", json!({"path": "src/lib.rs", "old": "    1\n", "new": "    2\n"})), call("finish", json!({"summary": "done"}))]);
    }
    m.script("", vec![reply("done")]);
    let mut spec = SwarmSpec::new(repo.to_path_buf(), goal, Pattern::FanOut, workers, pc(kind));
    spec.stream_tokens = false;
    spec.learn = false;
    spec.max_steps = 6;
    spec.shared_brief = true;
    spec.escalation = Escalation::AllAtOnce;
    spec.stop_on_first = false;
    let sw = Swarm::prepare(spec, engine, Arc::new(LlmScheduler::new())).await.unwrap();
    let r = sw.run().await.unwrap();
    (m, r)
}

fn explorer_runs(m: &Scripted) -> usize {
    m.requests.lock().iter().filter(|r| r.messages.first().map(|x| x.content.contains("agent e-0")).unwrap_or(false)).count()
}

fn worker_requests(m: &Scripted) -> Vec<throng_harness::llm::ChatRequest> {
    m.requests.lock().iter().filter(|r| r.messages.first().map(|x| x.content.contains("one worker agent")).unwrap_or(false)).cloned().collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn explorer_runs_once_and_every_worker_gets_the_validated_brief() {
    let (repo, data) = setup();
    let (m, r) = run("mock-brief-a", repo.path(), data.path(), "make value return 2", 3).await;
    assert_eq!(explorer_runs(&m), 1);
    let reqs = worker_requests(&m);
    assert!(reqs.len() >= 3);
    let mut first_prefix: Option<Vec<String>> = None;
    for req in &reqs {
        let msgs: Vec<&str> = req.messages.iter().map(|x| x.content.as_str()).collect();
        // system, goal (cache breakpoint), then the brief, then the agent's own task.
        assert!(msgs[1].starts_with("Goal of the swarm:"), "{msgs:?}");
        assert!(msgs[2].contains("Localization brief") && msgs[2].contains("src/lib.rs: holds value()"), "{}", msgs[2]);
        assert!(msgs[3].contains("Your task:"), "{}", msgs[3]);
        // Invalid entries were dropped.
        assert!(!msgs[2].contains("ghost") && !msgs[2].contains("nope"), "{}", msgs[2]);
        assert!(msgs[2].contains("value in src/lib.rs:1") && msgs[2].contains("Root cause: value returns 1"));
        let prefix = vec![msgs[0].to_string(), msgs[1].to_string()];
        match &first_prefix {
            None => first_prefix = Some(prefix),
            Some(p) => assert_eq!(*p, prefix, "shared prefix must stay byte-identical"),
        }
    }
    assert!(r.explorer_tokens > 0, "{r:?}");
    assert!(r.explorer_tokens <= r.tokens);
    assert!(!r.brief_cached);
    assert_eq!(r.agents, 3, "the explorer is not counted as a worker");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn second_run_with_same_state_and_goal_reuses_the_cached_brief() {
    let (repo, data) = setup();
    let (m1, r1) = run("mock-brief-b", repo.path(), data.path(), "make value return 2", 1).await;
    assert_eq!(explorer_runs(&m1), 1);
    assert!(!r1.brief_cached);
    let (m2, r2) = run("mock-brief-b2", repo.path(), data.path(), "make value return 2", 1).await;
    assert_eq!(explorer_runs(&m2), 0);
    assert!(r2.brief_cached && r2.explorer_tokens == 0, "{r2:?}");
    let reqs = worker_requests(&m2);
    assert!(reqs[0].messages[2].content.contains("Localization brief"));
    // A different goal explores again.
    let (m3, _) = run("mock-brief-b3", repo.path(), data.path(), "make value return 3", 1).await;
    assert_eq!(explorer_runs(&m3), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn goal_naming_files_skips_the_explorer() {
    let (repo, data) = setup();
    let (m, r) = run("mock-brief-c", repo.path(), data.path(), "in src/lib.rs make value() return 2", 1).await;
    assert_eq!(explorer_runs(&m), 0);
    assert_eq!(r.explorer_tokens, 0);
    let reqs = worker_requests(&m);
    assert!(!reqs.is_empty());
    assert!(reqs.iter().all(|q| !q.messages.iter().any(|x| x.content.contains("Localization brief"))));
}

#[test]
fn parse_and_validate() {
    use throng_harness::brief::Brief;
    assert!(Brief::parse("no json here").is_none());
    let b = Brief::parse(BRIEF).unwrap();
    assert_eq!((b.files.len(), b.symbols.len()), (2, 2));
}
