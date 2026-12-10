//! Cost ladder routing, the cost curve and batch request shapes. Two scripted
//! mock providers priced differently stand in for a cheap and a strong model;
//! nothing touches the network.

use serde_json::json;
use std::path::Path;
use std::sync::Arc;
use throng_engine::{Engine, EngineConfig};
use throng_harness::knowledge::{self, summarize_curve, CostPoint, Knowledge};
use throng_harness::llm::batch;
use throng_harness::llm::sched::LlmScheduler;
use throng_harness::llm::{ChatRequest, Message, ProviderConfig, Role, ToolSpec};
use throng_harness::session::mock::{call, reply, Scripted};
use throng_harness::session::routing::{label_pc, ladder_pc, pick_pc};
use throng_harness::swarm::{Pattern, Swarm, SwarmSpec};

fn write(root: &Path, rel: &str, s: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, s).unwrap();
}

fn pc(kind: &str, model: &str, price_in: f64) -> ProviderConfig {
    ProviderConfig { kind: kind.into(), base_url: None, api_key: None, model: model.into(), concurrency: None, rpm: None, price_in: Some(price_in), price_out: Some(price_in * 4.0) }
}

const GOAL: &str = "make value 2";

fn mock_repo() -> tempfile::TempDir {
    let repo = tempfile::tempdir().unwrap();
    write(repo.path(), "Cargo.toml", "[package]\nname = \"tiny\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\n");
    write(repo.path(), "src/lib.rs", "pub fn value() -> i32 {\n    1\n}\n");
    repo
}

fn script(m: &Scripted, edit_to: &str) {
    m.script("planner-0", vec![call("finish", json!({"summary": "[\"change value() to 2 in src/lib.rs\"]"}))]);
    m.script(
        "agent w-",
        vec![call("edit_file", json!({"path": "src/lib.rs", "old": "    1\n", "new": format!("    {edit_to}\n")})), call("check", json!({})), call("finish", json!({"summary": "done"}))],
    );
    m.script("agent r-", vec![call("check", json!({})), call("finish", json!({"summary": "ok"}))]);
    m.script("", vec![reply("done")]);
}

fn worker_models(m: &Scripted) -> Vec<String> {
    m.requests.lock().iter().filter(|r| r.messages.first().map(|x| x.content.contains("agent w-")).unwrap_or(false)).map(|r| r.model.clone()).collect()
}

async fn run_swarm(repo: &Path, data: &Path, cheap: &ProviderConfig, strong: &ProviderConfig) -> Arc<Swarm> {
    let engine = Engine::new(EngineConfig::default_in(data.to_path_buf()));
    let mut spec = SwarmSpec::new(repo.to_path_buf(), GOAL, Pattern::Pipeline, 1, strong.clone());
    spec.stream_tokens = false;
    spec.max_steps = 6;
    // Listed strongest first on purpose: the ladder sorts by price.
    spec.ladder = vec![strong.clone(), cheap.clone()];
    let sw = Swarm::prepare(spec, engine, Arc::new(LlmScheduler::new())).await.unwrap();
    sw.run().await.unwrap();
    sw
}

#[test]
fn task_kinds_from_goal_text() {
    assert_eq!(knowledge::task_kind("fix the failing test in parser"), "test-fix");
    assert_eq!(knowledge::task_kind("fix clippy warnings"), "lint");
    assert_eq!(knowledge::task_kind("fix crash when input is empty"), "bug");
    assert_eq!(knowledge::task_kind("add a --json flag"), "feature");
    assert_eq!(knowledge::task_kind("refactor the scheduler"), "refactor");
    assert_eq!(knowledge::task_kind("update the README docs"), "docs");
}

#[test]
fn ladder_starts_cheap_escalates_and_remembers_success() {
    let cheap = pc("mock-lad-cheap", "small", 0.5);
    let strong = pc("mock-lad-strong", "big", 5.0);
    let local = ProviderConfig { kind: "ollama".into(), price_in: None, price_out: None, ..pc("ollama", "qwen3.5:9b", 0.0) };
    let ladder = ladder_pc(&[strong.clone(), cheap.clone(), local.clone()]);
    assert_eq!(ladder.iter().map(label_pc).collect::<Vec<_>>(), ["ollama/qwen3.5:9b", "mock-lad-cheap/small", "mock-lad-strong/big"], "local is $0 and sits at the bottom");

    let data = tempfile::tempdir().unwrap();
    let repo = mock_repo();
    let k = Knowledge::open(data.path(), repo.path());
    let two = [cheap.clone(), strong.clone()];
    let two = ladder_pc(&two);
    // No history: cheapest model.
    assert_eq!(pick_pc(&two, "bug", &k, 0).unwrap().model, "small");
    // A failed verification escalates one rung, capped at the top.
    assert_eq!(pick_pc(&two, "bug", &k, 1).unwrap().model, "big");
    assert_eq!(pick_pc(&two, "bug", &k, 5).unwrap().model, "big");
    // Only the strong model has succeeded: start there.
    k.note_model("bug", &label_pc(&strong), true, 1000, 0.01);
    assert_eq!(pick_pc(&two, "bug", &k, 0).unwrap().model, "big");
    // ...for other task kinds nothing is known.
    assert_eq!(pick_pc(&two, "docs", &k, 0).unwrap().model, "small");
    // After a verified success on the cheap model the next run starts there.
    k.note_model("bug", &label_pc(&cheap), false, 400, 0.001);
    assert_eq!(pick_pc(&two, "bug", &k, 0).unwrap().model, "big", "a failure is not a success");
    k.note_model("bug", &label_pc(&cheap), true, 600, 0.002);
    assert_eq!(pick_pc(&two, "bug", &k, 0).unwrap().model, "small");

    let s = k.model_stats("bug", &label_pc(&cheap));
    assert_eq!((s.attempts, s.verified, s.tokens), (2, 1, 1000));
    assert!((s.cost_usd - 0.003).abs() < 1e-9);
    // Counters persist.
    let again = Knowledge::open(data.path(), repo.path());
    assert_eq!(again.model_stats("bug", &label_pc(&cheap)).attempts, 2);
}

#[test]
fn cost_curve_appends_and_computes_ratio() {
    let data = tempfile::tempdir().unwrap();
    let repo = mock_repo();
    let k = Knowledge::open(data.path(), repo.path());
    for i in 0..25 {
        // Cost halves after the first ten verified changes.
        let cost = if i < 10 {
            0.10
        } else if i < 15 {
            0.06
        } else {
            0.05
        };
        k.note_model("bug", "m/x", true, 1000, cost);
        k.note_model("bug", "m/x", false, 500, 0.5); // failures are not on the curve
    }
    let text = std::fs::read_to_string(k.dir.join("cost_curve.jsonl")).unwrap();
    assert_eq!(text.lines().count(), 25);
    let p: CostPoint = serde_json::from_str(text.lines().next().unwrap()).unwrap();
    assert_eq!((p.model.as_str(), p.kind.as_str(), p.tokens), ("m/x", "bug", 1000));
    assert!(p.ts_ms > 0);
    let c = k.cost_curve();
    assert_eq!(c.verified, 25);
    assert!((c.first_median_usd - 0.10).abs() < 1e-9);
    assert!((c.last_median_usd - 0.05).abs() < 1e-9);
    assert!((c.ratio.unwrap() - 0.5).abs() < 1e-9);
    let v = k.cost_curve_view();
    assert_eq!(v["curve"]["verified"], 25);
    assert_eq!(summarize_curve(&[]).ratio, None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn swarm_runs_start_on_the_cheapest_model_and_remember_success() {
    let cheap = pc("mock-lad-a", "small-model", 0.5);
    let strong = pc("mock-lad-b", "big-model", 5.0);
    let (mc, ms) = (Scripted::register("mock-lad-a"), Scripted::register("mock-lad-b"));
    script(&mc, "2");
    script(&ms, "2");
    let repo = mock_repo();
    let data = tempfile::tempdir().unwrap();

    let sw = run_swarm(repo.path(), data.path(), &cheap, &strong).await;
    assert_eq!(worker_models(&mc).first().map(String::as_str), Some("small-model"));
    assert!(worker_models(&ms).is_empty(), "the strong model is not used while the cheap one works");
    let kind = knowledge::task_kind(GOAL);
    let s = sw.knowledge.model_stats(kind, &label_pc(&cheap));
    assert_eq!((s.attempts, s.verified), (1, 1));
    assert!(s.tokens > 0);
    assert!(s.cost_usd > 0.0, "priced by the configured price");
    assert_eq!(sw.knowledge.cost_points().len(), 1);

    // Same repo, same task kind: starts on the cheap model again, curve grows.
    let (mc2, ms2) = (Scripted::register("mock-lad-a"), Scripted::register("mock-lad-b"));
    script(&mc2, "2");
    script(&ms2, "2");
    let repo2_state = std::fs::read_to_string(repo.path().join("src/lib.rs")).unwrap();
    assert!(repo2_state.contains("1"), "the swarm works on a private copy");
    let sw2 = run_swarm(repo.path(), data.path(), &cheap, &strong).await;
    assert_eq!(worker_models(&mc2).first().map(String::as_str), Some("small-model"));
    assert_eq!(sw2.knowledge.model_stats(kind, &label_pc(&cheap)).verified, 2);
    assert_eq!(sw2.knowledge.cost_points().len(), 2);
    assert!(sw2.knowledge.cost_curve().ratio.is_some());
}

fn sample_request() -> ChatRequest {
    ChatRequest {
        model: "claude-sonnet-4-6".into(),
        messages: vec![Message::system("be brief"), Message::user("say hi")],
        tools: vec![ToolSpec { name: "check".into(), description: "run checks".into(), parameters: json!({"type": "object", "properties": {}}) }],
        native_tools: true,
        temperature: Some(0.2),
        seed: Some(3),
        max_tokens: 2048,
        num_ctx: None,
    }
}

#[test]
fn anthropic_batch_shape() {
    let body = batch::anthropic_batch_body(&[("req-0".into(), sample_request()), ("req-1".into(), sample_request())]);
    let reqs = body["requests"].as_array().unwrap();
    assert_eq!(reqs.len(), 2);
    assert_eq!(reqs[1]["custom_id"], "req-1");
    let p = &reqs[0]["params"];
    assert_eq!(p["model"], "claude-sonnet-4-6");
    assert!(p.get("stream").is_none(), "batch entries are not streamed");
    assert_eq!(p["max_tokens"], 2048);
    assert_eq!(p["messages"][0]["role"], "user");
    assert_eq!(p["tools"][0]["name"], "check");
    assert!(p["system"].is_array());
    let line = r#"{"custom_id":"req-0","result":{"type":"succeeded","message":{"content":[{"type":"text","text":"hi"},{"type":"tool_use","id":"t1","name":"check","input":{}}],"stop_reason":"tool_use","usage":{"input_tokens":10,"output_tokens":5,"cache_read_input_tokens":2}}}}"#;
    let (id, r) = batch::parse_anthropic_result(line).unwrap();
    let r = r.unwrap();
    assert_eq!((id.as_str(), r.text.as_str(), r.tool_calls.len(), r.usage.output_tokens, r.usage.cache_read_tokens), ("req-0", "hi", 1, 5, 2));
    let (_, e) = batch::parse_anthropic_result(r#"{"custom_id":"x","result":{"type":"errored","error":{"error":{"message":"boom"}}}}"#).unwrap();
    assert!(e.unwrap_err().message.contains("boom"));
}

#[test]
fn openai_batch_shape() {
    let mut req = sample_request();
    req.model = "gpt-4o".into();
    let line = batch::openai_line("req-7", &req);
    assert_eq!(line["custom_id"], "req-7");
    assert_eq!(line["method"], "POST");
    assert_eq!(line["url"], "/v1/chat/completions");
    assert_eq!(line["body"]["model"], "gpt-4o");
    assert_eq!(line["body"]["messages"][0]["role"], "system");
    assert_eq!(line["body"]["tools"][0]["function"]["name"], "check");
    assert!(line["body"].get("stream").is_none());
    let file = batch::openai_jsonl(&[("a".into(), req.clone()), ("b".into(), req)]);
    assert_eq!(file.lines().count(), 2);
    for l in file.lines() {
        serde_json::from_str::<serde_json::Value>(l).unwrap();
    }
    let c = batch::openai_create_body("file-123");
    assert_eq!((c["input_file_id"].as_str(), c["endpoint"].as_str(), c["completion_window"].as_str()), (Some("file-123"), Some("/v1/chat/completions"), Some("24h")));
    let out = r#"{"custom_id":"a","response":{"status_code":200,"body":{"choices":[{"message":{"content":"yo","tool_calls":[{"id":"c1","function":{"name":"check","arguments":"{}"}}]},"finish_reason":"stop"}],"usage":{"prompt_tokens":12,"completion_tokens":3,"prompt_tokens_details":{"cached_tokens":4}}}}}"#;
    let (id, r) = batch::parse_openai_result(out).unwrap();
    let r = r.unwrap();
    assert_eq!((id.as_str(), r.text.as_str(), r.usage.input_tokens, r.usage.cache_read_tokens, r.tool_calls[0].name.as_str()), ("a", "yo", 8, 4, "check"));
}

#[test]
fn batch_prices_are_half_and_backoff_grows() {
    use throng_harness::llm::pricing::{batch_price_for, price_for};
    let full = price_for("anthropic", "claude-sonnet-4-6").unwrap();
    let b = batch_price_for("anthropic", "claude-sonnet-4-6").unwrap();
    assert!((b.input - full.input / 2.0).abs() < 1e-9 && (b.output - full.output / 2.0).abs() < 1e-9);
    assert!(batch::supports_batch("openai") && batch::supports_batch("anthropic") && !batch::supports_batch("ollama"));
    let mut bo = batch::Backoff::new(std::time::Duration::from_secs(1), std::time::Duration::from_secs(5));
    let d: Vec<u64> = (0..5).map(|_| bo.next_delay().as_secs()).collect();
    assert_eq!(d, [1, 2, 4, 5, 5]);
    let _ = Role::User;
}
