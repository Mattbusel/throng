//! The held-out lock and the scaling sweep of `throng eval`. A scripted
//! provider stands in for the model; no network.

use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use throng_harness::decide::{self, evidence, Candidate, Metric, MetricKind, Origin, Params, Spec};
use throng_harness::eval::{self, ModelRef, RunConfig, SweepConfig};
use throng_harness::llm::sched::LlmScheduler;
use throng_harness::llm::{ChatRequest, ChatResponse, Delta, Provider, ProviderError, Usage};

const SLUG: &str = "arch";

/// Always answers 7.
struct Seven(AtomicUsize);

#[async_trait::async_trait]
impl Provider for Seven {
    fn id(&self) -> &str {
        "seven"
    }
    fn kind(&self) -> &str {
        "script"
    }
    fn price(&self, _model: &str) -> Option<(f64, f64)> {
        Some((1.0, 2.0))
    }
    async fn chat(&self, _req: &ChatRequest, _on_delta: Delta<'_>) -> Result<ChatResponse, ProviderError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(ChatResponse { text: "ANSWER: 7".into(), usage: Usage { input_tokens: 100, output_tokens: 10, ..Default::default() }, ..Default::default() })
    }
}

struct Rig {
    sched: Arc<LlmScheduler>,
    model: Arc<Seven>,
    tmp: tempfile::TempDir,
}

impl Rig {
    fn new() -> Rig {
        let model = Arc::new(Seven(AtomicUsize::new(0)));
        let sched = Arc::new(LlmScheduler::new());
        sched.add_lane("seven", model.clone(), 1, None);
        Rig { sched, model, tmp: tempfile::tempdir().unwrap() }
    }
    fn models(&self) -> Vec<ModelRef> {
        vec![ModelRef { label: "seven/m".into(), lane: "seven".into(), model: "m".into(), num_ctx: None }]
    }
    fn calls(&self) -> usize {
        self.model.0.load(Ordering::SeqCst)
    }
    fn suite(&self, split: &str) -> PathBuf {
        let suite = self.tmp.path().join(format!("suite-{split}"));
        std::fs::create_dir_all(&suite).unwrap();
        std::fs::write(suite.join("suite.toml"), format!("name = \"held\"\nversion = \"1\"\nchecker = \"exact-int\"\nsplit = \"{split}\"\n")).unwrap();
        let lines: String = ["t1", "t2"].iter().map(|id| format!("{}\n", json!({"id": id, "prompt": id, "answer": 7}))).collect();
        std::fs::write(suite.join("tasks.jsonl"), lines).unwrap();
        suite
    }
    fn config(&self, out: &str, arms: &[&str]) -> RunConfig {
        let mut c = RunConfig::new(self.suite("test"), self.tmp.path().join(out), arms);
        c.root = self.tmp.path().to_path_buf();
        c
    }
    async fn run(&self, c: &RunConfig) -> anyhow::Result<eval::RunReport> {
        eval::run(c.clone(), self.sched.clone(), self.models()).await
    }
    async fn refused(&self, c: &RunConfig) -> String {
        let before = self.calls();
        let e = format!("{:#}", self.run(c).await.expect_err("must be refused"));
        assert_eq!(self.calls(), before, "nothing may be spent");
        e
    }

    /// A decision that adopts `sc:2` over `single` on fake results, with `tags`.
    fn decide(&self, tags: &[&str]) -> String {
        let root = self.tmp.path();
        let spec = Spec {
            objective: "pass more".into(),
            utility: "pass".into(),
            incumbent: "single".into(),
            metrics: vec![Metric { name: "pass".into(), kind: MetricKind::Bernoulli }],
            constraints: vec![],
            params: Params { mc_samples: 2000, ..Params::default() },
        };
        decide::init(root, SLUG, &spec).unwrap();
        for (arm, tags) in [("single", &[][..]), ("sc:2", tags)] {
            let c = Candidate { arm: arm.into(), description: arm.into(), origin: Origin::Human, tags: tags.iter().map(|t| t.to_string()).collect(), added_at: 1 };
            decide::add_arm(root, SLUG, &c).unwrap();
        }
        std::fs::write(root.join("val-results.jsonl"), "fake\n").unwrap();
        for (arm, passed) in [("single", 5), ("sc:2", 38)] {
            let rows = (0..40)
                .map(|i| evidence::NewRow {
                    arm: arm.into(),
                    task: format!("val-{i}"),
                    kind: evidence::Kind::Measurement,
                    metrics: [("pass".to_string(), (i < passed) as u8 as f64)].into(),
                    producer: "test".into(),
                    file: "val-results.jsonl".into(),
                    command: "test".into(),
                    commit: "abc".into(),
                    rescore_command: None,
                    ts: Some(1000),
                })
                .collect();
            evidence::append_all(root, SLUG, rows).unwrap();
        }
        let r = decide::run(root, SLUG).unwrap();
        assert_eq!(r.result.action, "adopt");
        r.id
    }
}

fn unlock(c: &mut RunConfig, id: &str) {
    c.decision = Some(id.into());
    c.decide_slug = Some(SLUG.into());
}

fn json_file(p: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap()
}

#[tokio::test]
async fn a_test_suite_refuses_without_a_decision() {
    let rig = Rig::new();
    let c = rig.config("out", &["single"]);
    let e = rig.refused(&c).await;
    assert!(e.contains("held out") && e.contains("[decision]"), "{e}");
    assert!(!c.out.exists(), "nothing is written");
}

#[tokio::test]
async fn a_decision_without_the_tag_is_refused_for_every_arm() {
    let rig = Rig::new();
    let id = rig.decide(&["heldout:held:sc:2", "heldout:other:single"]);
    // One authorized arm does not carry the other.
    let mut c = rig.config("out", &["sc:2", "single"]);
    unlock(&mut c, &id);
    let e = rig.refused(&c).await;
    assert!(e.contains("[tag]") && e.contains("heldout:held:single"), "{e}");
    unlock(&mut c, "d-0000000000000000");
    let e = rig.refused(&c).await;
    assert!(e.contains("[record]"), "{e}");
}

#[tokio::test]
async fn an_authorized_run_records_the_decision_and_stays_whole() {
    let rig = Rig::new();
    let id = rig.decide(&["heldout:held:sc:2"]);
    let mut c = rig.config("out", &["sc:2"]);
    unlock(&mut c, &id);

    let mut some = c.clone();
    some.limit = Some(1);
    assert!(rig.refused(&some).await.contains("whole suite"));
    some.resume = true;
    assert!(rig.refused(&some).await.contains("whole suite"), "nothing to resume yet");
    some.limit = None;
    some.resume = false;
    some.tasks = vec!["t1".into()];
    assert!(rig.refused(&some).await.contains("whole suite"));

    assert_eq!(rig.run(&c).await.unwrap().written, 2);
    let info = json_file(&c.out.join("run.json"));
    assert_eq!((info["decision"].as_str(), info["decide_slug"].as_str()), (Some(id.as_str()), Some(SLUG)));

    some.resume = true;
    assert_eq!(rig.run(&some).await.unwrap().skipped, 1);
    // Rescoring and reporting are not locked.
    let row = &eval::runner::read_rows(&c.out).unwrap()[0];
    assert!(eval::rescore(&c.suite, &row.task, Path::new(&row.output_file)).await.unwrap().pass);
    eval::report::write(&c.out).unwrap();
}

#[tokio::test]
async fn a_sweep_runs_each_k_with_its_budget_and_lists_published_points() {
    let rig = Rig::new();
    let mut base = rig.config("sweep", &[]);
    base.suite = rig.suite("dev");
    std::fs::write(base.suite.join("baselines.json"), json!({"models": {"Big": {"score": 0.5, "runs": 40.0, "cost_usd": 10.0}}}).to_string()).unwrap();
    let cfg = SweepConfig { base, arm_template: "sc:{k}".into(), ks: vec![1, 2, 4], budget_usd_per_session: Some(0.5) };
    let r = eval::sweep(cfg.clone(), rig.sched.clone(), rig.models()).await.unwrap();
    assert!(r.errors.is_empty(), "{:?}", r.errors);
    assert_eq!(rig.calls(), 2 * (1 + 2 + 4));

    let out = &cfg.base.out;
    let s = json_file(&out.join("sweep.json"));
    let points = s["points"].as_array().unwrap();
    assert_eq!(points.iter().map(|p| p["k"].as_u64().unwrap()).collect::<Vec<_>>(), [1, 2, 4]);
    for (p, (k, budget)) in points.iter().zip([(1u64, 0.5), (2, 1.0), (4, 2.0)]) {
        assert_eq!(p["budget_usd"].as_f64(), Some(budget));
        assert_eq!(json_file(&out.join(format!("k{k}")).join("run.json"))["budget_usd"].as_f64(), Some(budget));
        assert_eq!((p["n"].as_u64(), p["missing"].as_u64(), p["pass_rate"].as_f64()), (Some(2), Some(0), Some(1.0)));
        assert_eq!(p["tokens_per_task"].as_f64(), Some(110.0 * k as f64), "{p}");
    }
    assert_eq!(s["published"][0]["cost_usd_per_run"].as_f64(), Some(0.25));
    let md = std::fs::read_to_string(out.join("sweep.md")).unwrap();
    assert!(md.contains("| sc:4 | 4 |") && md.contains("| Big (published) |"), "{md}");
}

#[tokio::test]
async fn a_sweep_of_a_test_suite_needs_every_k_authorized() {
    let rig = Rig::new();
    let id = rig.decide(&["heldout:held:sc:2"]);
    let mut base = rig.config("sweep", &[]);
    unlock(&mut base, &id);
    let cfg = SweepConfig { base, arm_template: "sc:{k}".into(), ks: vec![2, 4], budget_usd_per_session: None };
    let e = format!("{:#}", eval::sweep(cfg, rig.sched.clone(), rig.models()).await.expect_err("k = 4 is not authorized"));
    assert!(e.contains("heldout:held:sc:4"), "{e}");
    assert_eq!(rig.calls(), 0, "no size runs unless all may");
}
