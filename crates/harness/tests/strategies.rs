//! Swarm workers are a team: each gets a distinct strategy in the per-agent
//! part of the prompt, recorded in results and knowledge stats.

use serde_json::json;
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;
use throng_engine::{Engine, EngineConfig};
use throng_harness::llm::sched::LlmScheduler;
use throng_harness::llm::{ChatRequest, ProviderConfig, Role};
use throng_harness::session::mock::{call, Scripted};
use throng_harness::strategy::{assign, STRATEGIES};
use throng_harness::swarm::{Pattern, Swarm, SwarmSpec};

const AGENTS: usize = 4;

fn write(root: &Path, rel: &str, s: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, s).unwrap();
}

fn pc(kind: &str) -> ProviderConfig {
    ProviderConfig { kind: kind.into(), base_url: None, api_key: None, model: "m".into(), concurrency: None, rpm: None, price_in: None, price_out: None }
}

struct Run {
    firsts: Vec<ChatRequest>,
    /// (agent id, strategy in its result file)
    results: Vec<(String, Option<String>)>,
    sw: Arc<Swarm>,
}

async fn run(kind: &str, seed: &[(&str, u64, u64)]) -> Run {
    let repo = tempfile::tempdir().unwrap();
    write(repo.path(), "Cargo.toml", "[package]\nname = \"tiny\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\n");
    write(repo.path(), "src/lib.rs", "pub fn value() -> i32 {\n    1\n}\n");
    let data = tempfile::tempdir().unwrap();
    let engine = Engine::new(EngineConfig::default_in(data.path().to_path_buf()));
    let m = Scripted::register(kind);
    m.script("agent w-", (0..AGENTS).map(|_| call("finish", json!({"summary": "nothing to do"}))).collect());
    let mut spec = SwarmSpec::new(repo.path().to_path_buf(), "make value() return 2", Pattern::FanOut, AGENTS, pc(kind));
    spec.stream_tokens = false;
    spec.learn = true;
    spec.max_steps = 4;
    spec.stop_on_first = false;
    let sw = Swarm::prepare(spec, engine, Arc::new(LlmScheduler::new())).await.unwrap();
    for (name, attempts, verified) in seed {
        for i in 0..*attempts {
            sw.knowledge.note_strategy(name, i < *verified);
        }
    }
    sw.run().await.unwrap();
    let firsts: Vec<ChatRequest> = m
        .requests
        .lock()
        .iter()
        .filter(|r| r.messages.len() == 3 && r.messages[2].role == Role::User && r.messages[2].content.starts_with("You are agent w-"))
        .cloned()
        .collect();
    let mut results = Vec::new();
    for i in 0..AGENTS {
        let t = std::fs::read_to_string(sw.run_dir.join(format!("w-{i}.json"))).unwrap();
        let v: serde_json::Value = serde_json::from_str(&t).unwrap();
        results.push((format!("w-{i}"), v["strategy"].as_str().map(String::from)));
    }
    drop((repo, data));
    Run { firsts, results, sw }
}

fn strategy_of(q: &ChatRequest) -> &'static str {
    let own = &q.messages[2].content;
    STRATEGIES.iter().find(|s| own.contains(s.text)).map(|s| s.name).unwrap_or_else(|| panic!("no strategy in {own}"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn four_workers_get_four_strategies_after_the_shared_prefix() {
    let r = run("mock-strat-a", &[]).await;
    assert_eq!(r.firsts.len(), AGENTS);
    let names: BTreeSet<&str> = r.firsts.iter().map(strategy_of).collect();
    assert_eq!(names.len(), AGENTS, "{names:?}");
    for q in &r.firsts {
        for s in &STRATEGIES {
            assert!(!q.messages[0].content.contains(s.text) && !q.messages[1].content.contains(s.text), "strategy leaked into the shared prefix");
        }
        assert_eq!(q.messages[0].content.as_bytes(), r.firsts[0].messages[0].content.as_bytes());
        assert_eq!(q.messages[1].content.as_bytes(), r.firsts[0].messages[1].content.as_bytes());
    }
    // Round-robin by worker index.
    for q in &r.firsts {
        let id = q.messages[2].content.strip_prefix("You are agent w-").unwrap().split('.').next().unwrap().parse::<usize>().unwrap();
        assert_eq!(strategy_of(q), STRATEGIES[id % 4].name);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn results_carry_the_strategy_and_stats_update() {
    let r = run("mock-strat-b", &[]).await;
    for (i, (id, s)) in r.results.iter().enumerate() {
        assert_eq!(s.as_deref(), Some(STRATEGIES[i % 4].name), "{id}");
    }
    for s in &STRATEGIES {
        assert_eq!(r.sw.knowledge.strategy_stats(s.name), (1, 0), "{}", s.name);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stats_shift_assignment_toward_the_strategy_that_verified() {
    let r = run("mock-strat-c", &[("root-cause", 10, 10), ("minimal-fix", 10, 0), ("test-first", 10, 0), ("read-callers", 10, 0)]).await;
    let n = r.firsts.iter().filter(|q| strategy_of(q) == "root-cause").count();
    assert!(n >= 3, "root-cause got {n} of {AGENTS}");
    assert_eq!(r.results.iter().filter(|(_, s)| s.as_deref() == Some("root-cause")).count(), n);
}

#[test]
fn assign_is_round_robin_without_stats_and_weighted_with() {
    let none = |_: &str| (0, 0);
    let a = assign(0, 8, &none);
    assert_eq!(a.iter().map(|s| s.name).collect::<Vec<_>>(), (0..8).map(|i| STRATEGIES[i % 4].name).collect::<Vec<_>>());
    let fav = |n: &str| if n == "test-first" { (20, 18) } else { (20, 1) };
    let b = assign(0, 4, &fav);
    assert!(b.iter().filter(|s| s.name == "test-first").count() >= 3);
}
