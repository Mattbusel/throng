//! Reasoning effort as a recorded setting: `model@level` specs, the claude
//! command line, THRONG_CLAUDE_EFFORT and the labels results rows carry.

use serde_json::json;
use std::path::Path;
use std::sync::{Arc, Mutex};
use throng_harness::claude_code::{parse_effort, resolve_effort, split_effort, with_effective_effort};
use throng_harness::eval::agent::claude_command;
use throng_harness::eval::runner::read_rows;
use throng_harness::eval::{self, ModelRef, RunConfig};
use throng_harness::llm::sched::LlmScheduler;
use throng_harness::llm::{ChatRequest, ChatResponse, Delta, Provider, ProviderError, Usage};

/// THRONG_CLAUDE_EFFORT is process-wide; tests that touch it take this lock.
static ENV: Mutex<()> = Mutex::new(());

fn args(model: &str) -> Vec<String> {
    let cmd = claude_command(Path::new("claude"), Path::new("."), model, 5, &json!({}), &[]);
    cmd.as_std().get_args().map(|a| a.to_string_lossy().into_owned()).collect()
}

fn after(a: &[String], flag: &str) -> Option<String> {
    a.iter().position(|x| x == flag).and_then(|i| a.get(i + 1)).cloned()
}

#[test]
fn the_command_passes_effort_from_the_suffix_and_omits_it_when_unset() {
    let _g = ENV.lock().unwrap_or_else(|e| e.into_inner());
    std::env::remove_var("THRONG_CLAUDE_EFFORT");
    let a = args("sonnet@max");
    assert_eq!(after(&a, "--effort").as_deref(), Some("max"));
    assert_eq!(after(&a, "--model").as_deref(), Some("sonnet"));
    let a = args("sonnet");
    assert!(!a.contains(&"--effort".to_string()));
}

#[test]
fn the_environment_default_applies_without_a_suffix_and_the_suffix_wins() {
    let _g = ENV.lock().unwrap_or_else(|e| e.into_inner());
    std::env::set_var("THRONG_CLAUDE_EFFORT", "medium");
    assert_eq!(after(&args("opus"), "--effort").as_deref(), Some("medium"));
    assert_eq!(after(&args("opus@xhigh"), "--effort").as_deref(), Some("xhigh"));
    assert_eq!(with_effective_effort("opus").unwrap(), "opus@medium");
    std::env::remove_var("THRONG_CLAUDE_EFFORT");
}

#[test]
fn an_invalid_level_is_refused() {
    let _g = ENV.lock().unwrap_or_else(|e| e.into_inner());
    std::env::remove_var("THRONG_CLAUDE_EFFORT");
    assert!(parse_effort("turbo").is_err());
    assert!(split_effort("opus@turbo").is_err());
    assert!(resolve_effort("opus@").is_err());
    std::env::set_var("THRONG_CLAUDE_EFFORT", "turbo");
    assert!(resolve_effort("opus").unwrap_err().contains("THRONG_CLAUDE_EFFORT"));
    std::env::remove_var("THRONG_CLAUDE_EFFORT");
    assert_eq!(split_effort("opus@High").unwrap(), ("opus".to_string(), Some("high".to_string())));
}

struct Fake;

#[async_trait::async_trait]
impl Provider for Fake {
    fn id(&self) -> &str {
        "fake"
    }
    fn kind(&self) -> &str {
        "fake"
    }
    fn price(&self, _model: &str) -> Option<(f64, f64)> {
        Some((1.0, 2.0))
    }
    async fn chat(&self, _req: &ChatRequest, _on_delta: Delta<'_>) -> Result<ChatResponse, ProviderError> {
        Ok(ChatResponse { text: "ANSWER: 2".into(), usage: Usage { input_tokens: 10, output_tokens: 7, ..Default::default() }, ..Default::default() })
    }
}

#[tokio::test]
async fn results_rows_and_run_json_carry_the_suffixed_model_names() {
    let dir = tempfile::tempdir().unwrap();
    let suite = dir.path().join("suite");
    std::fs::create_dir_all(&suite).unwrap();
    std::fs::write(suite.join("suite.toml"), "name = \"mini\"\nversion = \"1\"\nchecker = \"exact-str\"\n").unwrap();
    std::fs::write(suite.join("tasks.jsonl"), "{\"id\": \"t1\", \"prompt\": \"What is it?\", \"answer\": \"2\"}\n").unwrap();
    let sched = Arc::new(LlmScheduler::new());
    sched.add_lane("fake", Arc::new(Fake), 2, None);
    let out = dir.path().join("out");
    let m = ModelRef { label: "fake/m@high".into(), lane: "fake".into(), model: "m@high".into(), num_ctx: None };
    let r = eval::run(RunConfig::new(suite, out.clone(), &["single"]), sched, vec![m]).await.unwrap();
    assert!(r.errors.is_empty(), "{:?}", r.errors);
    assert_eq!(read_rows(&out).unwrap()[0].models, vec!["fake/m@high".to_string()]);
    let info: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(out.join("run.json")).unwrap()).unwrap();
    assert_eq!(info["models"][0], "fake/m@high");
    let summary = std::fs::read_to_string(out.join("summary.md")).unwrap();
    assert!(summary.contains("output tokens/task"), "{summary}");
}
