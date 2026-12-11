//! Prompt-prefix sharing: every agent of a swarm opens its conversation with
//! a byte-identical system prompt and goal message, so provider prompt caches
//! hit across agents. Per-agent text (id, task, withheld/shown lessons) comes
//! later.

use serde_json::json;
use std::path::Path;
use std::sync::Arc;
use throng_engine::{Engine, EngineConfig};
use throng_harness::events::SwarmEvent;
use throng_harness::llm::anthropic::{build_body, MAX_CACHE_BREAKPOINTS};
use throng_harness::llm::sched::LlmScheduler;
use throng_harness::llm::{prefix_cache_hit_ratio, ChatRequest, ProviderConfig, Role};
use throng_harness::session::mock::{call, Scripted};
use throng_harness::swarm::{Pattern, Swarm, SwarmResult, SwarmSpec};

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
    m: Arc<Scripted>,
    result: SwarmResult,
    events: Vec<SwarmEvent>,
    sw: Arc<Swarm>,
}

/// Run a fan-out swarm; `lessons` are seeded into the knowledge base first.
async fn run(kind: &str, lessons: &[String]) -> Run {
    let repo = tempfile::tempdir().unwrap();
    write(repo.path(), "Cargo.toml", "[package]\nname = \"tiny\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\n");
    write(repo.path(), "src/lib.rs", "pub fn value() -> i32 {\n    1\n}\n");
    let data = tempfile::tempdir().unwrap();
    let engine = Engine::new(EngineConfig::default_in(data.path().to_path_buf()));
    let m = Scripted::register(kind);
    m.simulate_cache.store(true, std::sync::atomic::Ordering::Relaxed);
    m.script("agent w-", (0..AGENTS).map(|_| call("finish", json!({"summary": "nothing to do"}))).collect());
    let mut spec = SwarmSpec::new(repo.path().to_path_buf(), "make value() return 2", Pattern::FanOut, AGENTS, pc(kind));
    spec.stream_tokens = false;
    spec.learn = true;
    spec.max_steps = 4;
    spec.stop_on_first = false;
    let sw = Swarm::prepare(spec, engine, Arc::new(LlmScheduler::new())).await.unwrap();
    if !lessons.is_empty() {
        sw.knowledge.add_lessons(lessons, &[], "test");
    }
    let mut rx = sw.subscribe();
    let result = sw.run().await.unwrap();
    let mut events = Vec::new();
    while let Ok(e) = rx.try_recv() {
        events.push(e);
    }
    drop((repo, data));
    Run { m, result, events, sw }
}

/// The requests of the swarm's workers, in arrival order.
fn worker_requests(m: &Scripted) -> Vec<ChatRequest> {
    m.requests.lock().iter().filter(|r| r.messages.iter().any(|x| x.role == Role::User && x.content.contains("You are agent w-"))).cloned().collect()
}

/// First request of each worker (the one that has only the opening messages).
fn first_requests(m: &Scripted) -> Vec<ChatRequest> {
    worker_requests(m).into_iter().filter(|r| r.messages.len() == 3).collect()
}

fn agent_id(r: &ChatRequest) -> String {
    let c = &r.messages[2].content;
    c.strip_prefix("You are agent ").unwrap().split('.').next().unwrap().to_string()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn all_agents_share_a_byte_identical_prefix() {
    let r = run("mock-prefix-a", &[]).await;
    let firsts = first_requests(&r.m);
    assert_eq!(firsts.len(), AGENTS, "one opening request per agent");
    let ids: std::collections::BTreeSet<String> = firsts.iter().map(agent_id).collect();
    assert_eq!(ids.len(), AGENTS, "distinct agents: {ids:?}");
    for q in &firsts {
        assert_eq!(q.messages[0].role, Role::System);
        assert_eq!(q.messages[1].role, Role::User);
        assert_eq!(q.messages[2].role, Role::User);
        assert_eq!(q.messages[0].content.as_bytes(), firsts[0].messages[0].content.as_bytes(), "system prompt differs between agents");
        assert_eq!(q.messages[1].content.as_bytes(), firsts[0].messages[1].content.as_bytes(), "goal message differs between agents");
        assert_eq!(q.tools.len(), firsts[0].tools.len());
    }
    // The shared part carries no per-agent field; the per-agent part comes after it.
    for q in &firsts {
        let id = agent_id(q);
        let (sys, goal, own) = (&q.messages[0].content, &q.messages[1].content, &q.messages[2].content);
        assert!(!sys.contains(&format!("agent {id}")) && !goal.contains(&format!("agent {id}")));
        assert!(sys.contains("Repository: ") && sys.contains("Rules:"));
        assert!(goal.contains("make value() return 2"));
        assert!(own.contains("Your task: make value() return 2"), "{own}");
        assert!(!sys.contains("Your task:") && !goal.contains("Your task:"));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn breakpoints_sit_at_the_prefix_ends_and_never_exceed_four() {
    let r = run("mock-prefix-b", &[]).await;
    let reqs = worker_requests(&r.m);
    assert!(!reqs.is_empty());
    for q in &reqs {
        // Message level: the goal message is the one marked shared.
        assert!(q.messages[1].cache, "goal message ends the shared prefix");
        assert!(!q.messages[2].cache && !q.messages[0].cache);
        assert_eq!(q.messages.iter().filter(|m| m.cache).count(), 1);
        // Wire level.
        let body = build_body(q);
        let n = count_cc(&body);
        assert!(n <= MAX_CACHE_BREAKPOINTS && n >= 3, "{n} breakpoints");
        assert_eq!(body["system"][0]["cache_control"], json!({"type": "ephemeral"}), "end of the system prompt");
        assert_eq!(body["messages"][0]["content"][0]["cache_control"], json!({"type": "ephemeral"}), "end of the goal message");
        assert_eq!(body["messages"][0]["content"][0]["text"], q.messages[1].content);
    }
}

fn count_cc(v: &serde_json::Value) -> usize {
    match v {
        serde_json::Value::Object(o) => o.iter().map(|(k, x)| usize::from(k == "cache_control") + count_cc(x)).sum(),
        serde_json::Value::Array(a) => a.iter().map(count_cc).sum(),
        _ => 0,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn withheld_lessons_stay_out_of_the_shared_prefix() {
    // Reproducible holdout (which lessons each agent is shown).
    std::env::set_var("THRONG_KNOWLEDGE_SEED", "7");
    let lessons: Vec<String> = (0..8).map(|i| format!("Lesson marker {i}: value() lives in `src/lib.rs` and is used by callers number {i}")).collect();
    let r = run("mock-prefix-c", &lessons).await;
    let firsts = first_requests(&r.m);
    assert_eq!(firsts.len(), AGENTS);
    let mut shown_somewhere = 0;
    let mut missing_somewhere = 0;
    for q in &firsts {
        assert_eq!(q.messages[0].content, firsts[0].messages[0].content);
        assert_eq!(q.messages[1].content, firsts[0].messages[1].content);
        for i in 0..8 {
            let marker = format!("Lesson marker {i}:");
            assert!(!q.messages[0].content.contains(&marker) && !q.messages[1].content.contains(&marker), "lesson {i} leaked into the shared prefix");
            if q.messages[2].content.contains(&marker) {
                shown_somewhere += 1;
            } else {
                missing_somewhere += 1;
            }
        }
    }
    assert!(shown_somewhere > 0, "shown lessons go with the agent's own task");
    // Withheld ones are simply absent from that agent's conversation (the
    // holdout is random, so only check the bookkeeping is consistent).
    assert_eq!(shown_somewhere + missing_somewhere, AGENTS * 8);
    drop(r.sw);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hit_ratio_is_computed_from_provider_usage() {
    let r = run("mock-prefix-d", &[]).await;
    let res = &r.result;
    assert!(res.input_tokens > 0 && res.cache_read_tokens > 0, "later agents read the shared prefix: {res:?}");
    let want = res.cache_read_tokens as f64 / (res.input_tokens + res.cache_read_tokens) as f64;
    assert!((res.prefix_cache_hit_ratio - want).abs() < 1e-12);
    assert!(res.prefix_cache_hit_ratio > 0.0 && res.prefix_cache_hit_ratio < 1.0);
    // One request wrote the prefix; the rest of the agents' opening requests read it.
    let opens = first_requests(&r.m).len() as u64;
    assert!(opens as usize == AGENTS);
    let m = r.events.iter().find_map(|e| match e {
        SwarmEvent::Metrics { input_tokens, cache_read_tokens, prefix_cache_hit_ratio, .. } => Some((*input_tokens, *cache_read_tokens, *prefix_cache_hit_ratio)),
        _ => None,
    });
    let (i, c, ratio) = m.expect("a metrics event is emitted");
    assert_eq!((i, c), (res.input_tokens, res.cache_read_tokens));
    assert!((ratio - res.prefix_cache_hit_ratio).abs() < 1e-12);
}

#[test]
fn ratio_formula() {
    assert_eq!(prefix_cache_hit_ratio(0, 0), 0.0);
    assert_eq!(prefix_cache_hit_ratio(100, 0), 0.0);
    assert_eq!(prefix_cache_hit_ratio(0, 50), 1.0);
    assert!((prefix_cache_hit_ratio(25, 75) - 0.75).abs() < 1e-12);
}
