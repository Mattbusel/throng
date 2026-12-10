//! Adaptive escalation for fan-out: one worker on the cheapest model first,
//! more only when verification fails. Scripted mock providers priced
//! differently stand in for a cheap and a strong model; nothing touches the network.

use serde_json::json;
use std::path::Path;
use std::sync::Arc;
use throng_engine::{Engine, EngineConfig};
use throng_harness::llm::sched::LlmScheduler;
use throng_harness::llm::{ChatRequest, ProviderConfig};
use throng_harness::session::mock::{call, reply, Scripted};
use throng_harness::swarm::{Escalation, Pattern, Swarm, SwarmResult, SwarmSpec};

fn write(root: &Path, rel: &str, s: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, s).unwrap();
}

fn pc(kind: &str, model: &str, price_in: f64) -> ProviderConfig {
    ProviderConfig { kind: kind.into(), base_url: None, api_key: None, model: model.into(), concurrency: None, rpm: None, price_in: Some(price_in), price_out: Some(price_in * 4.0) }
}

fn repo() -> tempfile::TempDir {
    let repo = tempfile::tempdir().unwrap();
    write(repo.path(), "Cargo.toml", "[package]\nname = \"tiny\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\n");
    write(repo.path(), "src/lib.rs", "pub fn value() -> i32 {\n    1\n}\n");
    write(repo.path(), "tests/small.rs", "use tiny::*;\n#[test]\nfn value_stays_small() {\n    assert!(value() < 3);\n}\n");
    repo
}

fn good() -> Vec<throng_harness::llm::ChatResponse> {
    vec![call("edit_file", json!({"path": "src/lib.rs", "old": "    1\n", "new": "    2\n"})), call("finish", json!({"summary": "set value to 2"}))]
}

fn bad() -> Vec<throng_harness::llm::ChatResponse> {
    vec![call("edit_file", json!({"path": "src/lib.rs", "old": "    1\n", "new": "    3\n"})), call("finish", json!({"summary": "set value to 3"}))]
}

fn workers(m: &Scripted) -> Vec<(String, ChatRequest)> {
    m.requests
        .lock()
        .iter()
        .filter_map(|r| {
            let own = &r.messages.get(2)?.content;
            let rest = own.strip_prefix("You are agent ")?;
            Some((rest.chars().take_while(|c| c.is_alphanumeric() || *c == '-').collect::<String>(), r.clone()))
        })
        .collect()
}

fn ids(m: &Scripted) -> Vec<String> {
    let mut v: Vec<String> = workers(m).into_iter().map(|w| w.0).collect();
    v.sort();
    v.dedup();
    v
}

struct Run {
    r: SwarmResult,
    cheap: Arc<Scripted>,
    strong: Arc<Scripted>,
}

async fn run(tag: &str, esc: Escalation, agents: usize, cheap_script: Vec<throng_harness::llm::ChatResponse>, strong_script: impl Fn(usize) -> Vec<throng_harness::llm::ChatResponse>) -> Run {
    let (ck, sk) = (format!("mock-esc-{tag}-cheap"), format!("mock-esc-{tag}-strong"));
    let cheap = Scripted::register(&ck);
    let strong = Scripted::register(&sk);
    cheap.script("agent w-0", cheap_script);
    for i in 0..agents {
        // The cheap model also serves workers started on it by all-at-once.
        if i > 0 {
            cheap.script(&format!("agent w-{i}"), good());
        }
        strong.script(&format!("agent w-{i}"), strong_script(i));
    }
    cheap.script("", vec![reply("done")]);
    strong.script("", vec![reply("done")]);
    let repo = repo();
    let data = tempfile::tempdir().unwrap();
    let engine = Engine::new(EngineConfig::default_in(data.path().to_path_buf()));
    let (c, s) = (pc(&ck, "small", 0.5), pc(&sk, "big", 5.0));
    let mut spec = SwarmSpec::new(repo.path().to_path_buf(), "make value 2", Pattern::FanOut, agents, s.clone());
    spec.stream_tokens = false;
    spec.learn = false;
    spec.max_steps = 6;
    spec.escalation = esc;
    // Listed strongest first on purpose: the ladder sorts by price.
    spec.ladder = vec![s, c];
    let sw = Swarm::prepare(spec, engine, Arc::new(LlmScheduler::new())).await.unwrap();
    let r = sw.run().await.unwrap();
    drop((repo, data));
    Run { r, cheap, strong }
}

fn mentions_failure(m: &Scripted) -> bool {
    m.requests.lock().iter().any(|r| r.messages.iter().any(|x| x.content.contains("do not repeat it")))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn first_worker_success_means_only_one_worker_runs() {
    let x = run("one", Escalation::Adaptive, 4, good(), |_| good()).await;
    assert_eq!(x.r.status, "verified", "{}", x.r.summary);
    assert_eq!(ids(&x.cheap), vec!["w-0"]);
    assert!(ids(&x.strong).is_empty(), "{:?}", ids(&x.strong));
    assert_eq!(x.r.waves.len(), 1);
    assert_eq!(x.r.waves[0].workers, 1);
    assert!(x.r.waves[0].verified);
    assert_eq!(x.r.agents, 1);
    assert_eq!(x.r.winner.as_deref(), Some("w-0"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn failed_first_worker_starts_wave_two_with_the_failure_on_a_stronger_model() {
    let x = run("two", Escalation::Adaptive, 4, bad(), |_| good()).await;
    assert_eq!(x.r.status, "verified", "{}", x.r.summary);
    assert_eq!(ids(&x.cheap), vec!["w-0"], "only the first worker used the cheap model");
    assert_eq!(ids(&x.strong), vec!["w-1", "w-2"], "wave 2 is two workers on the stronger model");
    assert!(!mentions_failure(&x.cheap), "the first worker gets the plain task");
    assert!(mentions_failure(&x.strong), "wave 2 is told how the first attempt failed");
    let task_has = |needle: &str| x.strong.requests.lock().iter().any(|r| r.messages.iter().any(|m| m.content.contains(needle)));
    assert!(task_has("value_stays_small"), "the failing test is named in the task");
    assert!(task_has("src/lib.rs"), "the first attempt's diff summary is in the task");
    assert_eq!(x.r.waves.iter().map(|w| w.workers).collect::<Vec<_>>(), vec![1, 2]);
    assert_eq!(x.r.waves[0].models, vec!["mock-esc-two-cheap/small"]);
    assert_eq!(x.r.waves[1].models, vec!["mock-esc-two-strong/big"]);
    assert!(!x.r.waves[0].verified && x.r.waves[1].verified);
    assert!(x.r.waves.iter().all(|w| w.tokens > 0), "{:?}", x.r.waves);
    assert_eq!(x.r.waves.iter().map(|w| w.tokens).sum::<u64>(), x.r.tokens, "per-wave totals add up to the run total");
    let cost: f64 = x.r.waves.iter().map(|w| w.cost_usd).sum();
    assert!((cost - x.r.cost_usd).abs() < 1e-9, "{cost} vs {}", x.r.cost_usd);
    assert!(x.r.summary.contains("2 wave(s), 3 worker(s) started"), "{}", x.r.summary);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wave_three_runs_the_rest_on_the_strongest_model() {
    let x = run("three", Escalation::Adaptive, 4, bad(), |_| bad()).await;
    assert_ne!(x.r.status, "verified");
    assert_eq!(x.r.waves.iter().map(|w| w.workers).collect::<Vec<_>>(), vec![1, 2, 1]);
    assert_eq!(x.r.waves[2].models, vec!["mock-esc-three-strong/big"]);
    assert_eq!(ids(&x.strong), vec!["w-1", "w-2", "w-3"]);
    assert!(x.r.waves.iter().all(|w| !w.verified));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn all_at_once_keeps_the_old_behaviour() {
    let x = run("all", Escalation::AllAtOnce, 4, good(), |_| good()).await;
    assert_eq!(x.r.status, "verified", "{}", x.r.summary);
    assert_eq!(x.r.waves.len(), 1);
    assert_eq!(x.r.waves[0].workers, 4);
    assert_eq!(x.r.agents, 4);
    assert!(ids(&x.strong).is_empty());
}

#[test]
fn escalation_parses() {
    assert_eq!("adaptive".parse::<Escalation>().unwrap(), Escalation::Adaptive);
    assert_eq!("all-at-once".parse::<Escalation>().unwrap(), Escalation::AllAtOnce);
    assert!("x".parse::<Escalation>().is_err());
    assert_eq!(Escalation::default(), Escalation::Adaptive);
    assert_eq!(throng_harness::swarm::wave_sizes(8, Escalation::Adaptive), vec![1, 2, 5]);
    assert_eq!(throng_harness::swarm::wave_sizes(2, Escalation::Adaptive), vec![1, 1]);
    assert_eq!(throng_harness::swarm::wave_sizes(1, Escalation::Adaptive), vec![1]);
    assert_eq!(throng_harness::swarm::wave_sizes(8, Escalation::AllAtOnce), vec![8]);
}
