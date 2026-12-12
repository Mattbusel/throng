//! `fsamp:k` and `fsamp-eg:k`: same calls, but only the e-graph arm rejects a
//! rewrite of a formula it has seen and tells the model so. Scripted provider; no network.

use parking_lot::Mutex;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use throng_harness::eval::runner::read_rows;
use throng_harness::eval::{self, RunConfig};
use throng_harness::llm::sched::LlmScheduler;
use throng_harness::llm::{ChatRequest, ChatResponse, Delta, Provider, ProviderError, Usage};

struct Script {
    answers: Vec<&'static str>,
    n: AtomicUsize,
    prompts: Mutex<Vec<String>>,
}

#[async_trait::async_trait]
impl Provider for Script {
    fn id(&self) -> &str {
        "script"
    }
    fn kind(&self) -> &str {
        "script"
    }
    fn price(&self, _m: &str) -> Option<(f64, f64)> {
        Some((1.0, 2.0))
    }
    async fn chat(&self, req: &ChatRequest, _d: Delta<'_>) -> Result<ChatResponse, ProviderError> {
        let i = self.n.fetch_add(1, Ordering::SeqCst);
        self.prompts.lock().push(req.messages.iter().map(|m| m.content.as_str()).collect());
        let text = format!("thinking\nANSWER: {}", self.answers[i.min(self.answers.len() - 1)]);
        Ok(ChatResponse { text, usage: Usage { input_tokens: 10, output_tokens: 5, ..Default::default() }, ..Default::default() })
    }
}

fn suite(dir: &std::path::Path) -> std::path::PathBuf {
    let s = dir.join("suite");
    std::fs::create_dir_all(&s).unwrap();
    std::fs::write(s.join("suite.toml"), "name = \"f\"\nversion = \"1\"\nchecker = \"exact-str\"\n").unwrap();
    let pts: Vec<Value> = (1..=10).map(|i| json!([i as f64, 3.0 * (i * i) as f64 + 2.0])).collect();
    let t = json!({"id": "q", "prompt": "fit it", "answer": "x", "public_tests": {"vars": ["x"], "points": pts}});
    std::fs::write(s.join("tasks.jsonl"), format!("{t}\n")).unwrap();
    s
}

async fn run(arm: &str, answers: Vec<&'static str>) -> (Arc<Script>, String, Vec<Value>) {
    let tmp = tempfile::tempdir().unwrap();
    let suite = suite(tmp.path());
    let model = Arc::new(Script { answers, n: AtomicUsize::new(0), prompts: Mutex::new(vec![]) });
    let sched = Arc::new(LlmScheduler::new());
    sched.add_lane("script", model.clone(), 1, None);
    let models = vec![eval::ModelRef { label: "script/m".into(), lane: "script".into(), model: "m".into(), num_ctx: None }];
    let out = tmp.path().join("out");
    let r = eval::run(RunConfig::new(&suite, &out, &[arm]), sched, models).await.expect("run");
    assert_eq!(r.errors.len(), 0, "{:?}", r.errors);
    let row = read_rows(&out).unwrap().remove(0);
    let file: Value = serde_json::from_str(&std::fs::read_to_string(&row.output_file).unwrap()).unwrap();
    let answer = file["answer_text"].as_str().unwrap().to_string();
    let notes = file["transcript"].as_array().cloned().unwrap_or_default();
    (model, answer, notes)
}

const CHILDREN: [&str; 4] = ["c0*x**2 + c1", "x*x*c0 + c1", "c1 + c0*(x*x)", "c0*x + c1"];

#[tokio::test]
async fn egraph_arm_rejects_rewrites_and_names_them_in_the_next_prompt() {
    let (m, answer, notes) = run("fsamp-eg:4", CHILDREN.to_vec()).await;
    assert_eq!(m.n.load(Ordering::SeqCst), 4, "same number of calls as the incumbent");
    let last = m.prompts.lock()[3].clone();
    assert!(last.contains("Already tried"), "{last}");
    assert!(answer.starts_with("ANSWER:") && answer.contains('3'), "{answer}");
    let stats = notes.iter().find_map(|n| n.get("stats")).expect("stats note");
    assert_eq!(stats["evaluated"], 2);
    assert_eq!(stats["rejected_duplicates"], 2);
    assert_eq!(stats["unique_semantics"], 2);
}

#[tokio::test]
async fn incumbent_arm_evaluates_every_rewrite_and_never_mentions_tried() {
    let (m, _answer, notes) = run("fsamp:4", CHILDREN.to_vec()).await;
    assert_eq!(m.n.load(Ordering::SeqCst), 4);
    assert!(m.prompts.lock().iter().all(|p| !p.contains("Already tried")));
    let stats = notes.iter().find_map(|n| n.get("stats")).expect("stats note");
    assert_eq!(stats["evaluated"], 4);
    assert_eq!(stats["rejected_duplicates"], 0);
    // The same two functions, as counted by the e-graph in both arms.
    assert_eq!(stats["unique_semantics"], 2);
}
