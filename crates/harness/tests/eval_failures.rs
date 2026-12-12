//! Terminal failures are outcomes with a row; transient ones are retried.
//! Fake providers; no network.

use std::path::PathBuf;
use std::sync::Arc;
use throng_harness::decide::{self, evidence, Candidate, Metric, MetricKind, Origin, Params, Spec};
use throng_harness::eval::runner::read_rows;
use throng_harness::eval::{self, ModelRef, RunConfig};
use throng_harness::llm::sched::LlmScheduler;
use throng_harness::llm::{ChatRequest, ChatResponse, Delta, Provider, ProviderError, Usage};

/// By model name: `ok` answers 42, `refuse` is blocked by safeguards,
/// `flaky` fails with HTTP 429 until `heal` is set.
struct Fake {
    healed: std::sync::atomic::AtomicBool,
}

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
    async fn chat(&self, req: &ChatRequest, _on_delta: Delta<'_>) -> Result<ChatResponse, ProviderError> {
        let err = |status, m: &str| ProviderError { status, retryable: false, retry_after_ms: None, auth: false, message: m.into() };
        match req.model.as_str() {
            "refuse" => Err(err(None, "API Error: Sonnet 5.5's safeguards flagged this session. Details: `[cyber]`")),
            "flaky" if !self.healed.load(std::sync::atomic::Ordering::SeqCst) => Err(err(Some(429), "too many requests")),
            _ => Ok(ChatResponse { text: "ANSWER: 42 \\boxed{42}".into(), usage: Usage { input_tokens: 100, output_tokens: 10, ..Default::default() }, ..Default::default() }),
        }
    }
}

struct Rig {
    dir: tempfile::TempDir,
    sched: Arc<LlmScheduler>,
    fake: Arc<Fake>,
}

impl Rig {
    fn new() -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let suite = dir.path().join("suite");
        std::fs::create_dir_all(&suite).unwrap();
        std::fs::write(suite.join("suite.toml"), "name = \"mini\"\nversion = \"1\"\nchecker = \"exact-str\"\n").unwrap();
        std::fs::write(suite.join("tasks.jsonl"), "{\"id\": \"t1\", \"prompt\": \"What is it?\", \"answer\": \"42\"}\n").unwrap();
        let sched = Arc::new(LlmScheduler::new());
        let fake = Arc::new(Fake { healed: Default::default() });
        sched.add_lane("fake", fake.clone(), 4, None);
        Rig { dir, sched, fake }
    }

    fn out(&self) -> PathBuf {
        self.dir.path().join("out")
    }

    async fn run(&self, models: &[&str], arms: &[&str]) -> eval::RunReport {
        let mut cfg = RunConfig::new(self.dir.path().join("suite"), self.out(), arms);
        cfg.resume = true;
        let models = models.iter().map(|m| ModelRef { label: format!("fake/{m}"), lane: "fake".into(), model: m.to_string(), num_ctx: None }).collect();
        eval::run(cfg, self.sched.clone(), models).await.unwrap()
    }
}

#[tokio::test]
async fn a_refusal_is_a_row_with_pass_0_and_resume_does_not_rerun_it() {
    let rig = Rig::new();
    let r = rig.run(&["refuse"], &["single"]).await;
    assert!(r.errors.is_empty(), "{:?}", r.errors);
    let rows = read_rows(&rig.out()).unwrap();
    assert_eq!(rows.len(), 1);
    let m = &rows[0].metrics;
    assert_eq!((m.pass, m.score, m.refused), (0, 0.0, 1));
    assert_eq!(m.calls, 1);
    let f = rows[0].failure.as_ref().unwrap();
    assert!(f.message.contains("safeguards flagged") && f.message.chars().count() <= 500);
    assert_eq!(serde_json::to_value(f).unwrap()["kind"], "refusal");
    let out = std::fs::read_to_string(&rows[0].output_file).unwrap();
    assert!(out.contains("safeguards flagged") && out.contains("\"transcript\""));
    // The failure row rescores to pass 0 without the checker.
    let v = eval::rescore(&rig.dir.path().join("suite"), "t1", std::path::Path::new(&rows[0].output_file)).await.unwrap();
    assert!(!v.pass && v.score == 0.0);
    let again = rig.run(&["refuse"], &["single"]).await;
    assert_eq!((again.written, again.skipped), (0, 1));
    assert!(std::fs::read_to_string(rig.out().join("summary.md")).unwrap().contains("refusals"));
}

#[tokio::test]
async fn a_transient_429_has_no_row_and_resume_reruns_it() {
    let rig = Rig::new();
    let r = rig.run(&["flaky"], &["single"]).await;
    assert_eq!(r.errors.len(), 1);
    assert!(read_rows(&rig.out()).unwrap().is_empty());
    rig.fake.healed.store(true, std::sync::atomic::Ordering::SeqCst);
    let again = rig.run(&["flaky"], &["single"]).await;
    assert_eq!((again.written, again.skipped), (1, 0));
    let rows = read_rows(&rig.out()).unwrap();
    assert_eq!((rows[0].metrics.pass, rows[0].metrics.refused), (1, 0));
    assert!(rows[0].failure.is_none());
}

#[tokio::test]
async fn a_refused_session_does_not_fail_sc_agent() {
    let rig = Rig::new();
    let r = rig.run(&["ok", "refuse", "ok2"], &["sc-agent:3"]).await;
    assert!(r.errors.is_empty(), "{:?}", r.errors);
    let rows = read_rows(&rig.out()).unwrap();
    let m = &rows[0].metrics;
    assert_eq!((m.pass, m.refused, m.refused_sessions), (1, 0, 1));
    assert!(rows[0].failure.is_none());
}

#[tokio::test]
async fn decide_import_accepts_failure_rows() {
    let rig = Rig::new();
    rig.run(&["refuse"], &["single"]).await;
    let t = tempfile::tempdir().unwrap();
    let spec = Spec {
        objective: "o".into(),
        utility: "pass".into(),
        incumbent: "single".into(),
        metrics: vec![Metric { name: "pass".into(), kind: MetricKind::Bernoulli }],
        constraints: vec![],
        params: Params { mc_samples: 100, ..Params::default() },
    };
    decide::init(t.path(), "t", &spec).unwrap();
    let c = Candidate { arm: "single".into(), description: "d".into(), origin: Origin::Llm, tags: vec![], added_at: 1 };
    decide::add_arm(t.path(), "t", &c).unwrap();
    assert_eq!(evidence::import(t.path(), "t", &rig.out().join("results.jsonl")).unwrap(), 1);
}
