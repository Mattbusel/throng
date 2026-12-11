//! The circle packing benchmark under bench/evolve: the evaluator's validity rule
//! and an end-to-end 10-sample evolve with a scripted provider that produces the
//! results JSON.

use parking_lot::Mutex;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use throng_engine::{Engine, EngineConfig};
use throng_harness::evolve::{self, ledger, EvolveConfig};
use throng_harness::llm::sched::LlmScheduler;
use throng_harness::llm::{register_provider, ChatRequest, ChatResponse, Delta, Provider, ProviderConfig, ProviderError, Usage};

fn bench_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../bench/evolve")
}

fn problem_dir() -> PathBuf {
    bench_dir().join("circle_packing")
}

/// Run the evaluator on a program file; returns the parsed last stdout line.
fn evaluate(program: &Path, n: usize) -> serde_json::Value {
    let out = Command::new("python").arg(problem_dir().join("evaluator.py")).arg("--n").arg(n.to_string()).arg("--program").arg(program).output().expect("python is needed");
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    serde_json::from_str(text.lines().last().unwrap_or("")).unwrap_or_else(|e| panic!("bad evaluator output {text:?}: {e}"))
}

fn literal_program(dir: &Path, name: &str, json: &str) -> PathBuf {
    let p = dir.join(name);
    std::fs::write(&p, format!("print('{json}')\n")).unwrap();
    p
}

#[test]
fn seed_is_valid_with_the_expected_score() {
    let seed = problem_dir().join("program.py");
    let a = evaluate(&seed, 26);
    assert_eq!(a["valid"], true, "{a}");
    assert!((a["score"].as_f64().unwrap() - 1.9913121591780927).abs() < 1e-6, "{a}");
    assert_eq!(a["metrics"]["n"], 26);
    assert!(a["metrics"]["min_gap"].as_f64().unwrap() > -1e-9);
    let b = evaluate(&seed, 32);
    assert_eq!(b["valid"], true, "{b}");
    assert!((b["score"].as_f64().unwrap() - 2.0257212769612774).abs() < 1e-6, "{b}");
}

#[test]
fn overlap_outside_and_wrong_count_are_invalid() {
    let d = tempfile::tempdir().unwrap();
    let overlap = literal_program(d.path(), "overlap.py", "[[0.3,0.3,0.2],[0.4,0.4,0.2],[0.8,0.8,0.1]]");
    let v = evaluate(&overlap, 3);
    assert_eq!(v["valid"], false);
    assert!(v["feedback"].as_str().unwrap().contains("overlap"), "{v}");
    assert!(v["metrics"]["min_gap"].as_f64().unwrap() < -1e-9);

    let outside = literal_program(d.path(), "outside.py", "[[0.05,0.5,0.2],[0.7,0.5,0.1]]");
    let v = evaluate(&outside, 2);
    assert_eq!(v["valid"], false);
    assert!(v["feedback"].as_str().unwrap().contains("out of the unit square"), "{v}");

    let few = literal_program(d.path(), "few.py", "[[0.5,0.5,0.1]]");
    let v = evaluate(&few, 2);
    assert_eq!(v["valid"], false);
    assert!(v["feedback"].as_str().unwrap().contains("expected 2 circles"), "{v}");

    // Touching circles (gap exactly 0) are valid.
    let touching = literal_program(d.path(), "touch.py", "[[0.25,0.5,0.25],[0.75,0.5,0.25]]");
    assert_eq!(evaluate(&touching, 2)["valid"], true);
}

/// Replies by raising INNER (the inner ring size) by one in the parent it sees.
struct Ring {
    n: AtomicU64,
    reqs: Mutex<u64>,
}

#[async_trait::async_trait]
impl Provider for Ring {
    fn id(&self) -> &str {
        "mock-bench-ring"
    }
    fn kind(&self) -> &str {
        "mock-bench-ring"
    }
    fn price(&self, _m: &str) -> Option<(f64, f64)> {
        None
    }
    async fn chat(&self, req: &ChatRequest, _d: Delta<'_>) -> Result<ChatResponse, ProviderError> {
        *self.reqs.lock() += 1;
        let c = self.n.fetch_add(1, Ordering::SeqCst);
        let user = &req.messages.last().unwrap().content;
        let rest = &user[user.find("# Parent:").unwrap_or(0)..];
        let at = rest.find("INNER = ").expect("parent shows INNER");
        let v: u64 = rest[at + 8..].chars().take_while(|c| c.is_ascii_digit()).collect::<String>().parse().unwrap();
        let to = 1 + (v + 1 + c) % 24;
        let text = format!("<<<<<<< SEARCH\nINNER = {v}\n=======\nINNER = {to}\n>>>>>>> REPLACE");
        Ok(ChatResponse { text, usage: Usage { input_tokens: 100, output_tokens: 50, ..Default::default() }, stop: "end_turn".into(), ..Default::default() })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ten_sample_evolve_produces_a_results_json() {
    register_provider("mock-bench-ring", Arc::new(Ring { n: AtomicU64::new(0), reqs: Mutex::new(0) }));
    let repo = tempfile::tempdir().unwrap();
    for f in ["program.py", "evaluator.py"] {
        std::fs::copy(problem_dir().join(f), repo.path().join(f)).unwrap();
    }
    let data = tempfile::tempdir().unwrap();
    let engine = Engine::new(EngineConfig::default_in(data.path().to_path_buf()));
    let pc = ProviderConfig { kind: "mock-bench-ring".into(), base_url: None, api_key: None, model: "ring".into(), concurrency: None, rpm: None, price_in: None, price_out: None };
    let mut cfg = EvolveConfig::new("python evaluator.py --n 26", vec!["program.py".into()], vec![pc]);
    cfg.problem = std::fs::read_to_string(problem_dir().join("problem.md")).unwrap();
    cfg.parallel = 1;
    cfg.max_samples = Some(10);
    cfg.rng_seed = Some(3);
    cfg.eval_timeout_secs = 60;
    let sum = evolve::run_new(repo.path(), cfg, Some("bench"), engine, Arc::new(LlmScheduler::new()), None).await.unwrap();
    assert_eq!(sum.samples, 10);
    assert!(sum.best_score.unwrap() >= 1.9913121, "best never below the seed");

    let out = tempfile::tempdir().unwrap();
    let summary = out.path().join("summary.json");
    std::fs::write(&summary, serde_json::to_string_pretty(&sum).unwrap()).unwrap();
    let results = out.path().join("results").join("circle_packing-26-test.json");
    let st = Command::new("python")
        .arg(bench_dir().join("collect.py"))
        .args(["--summary"])
        .arg(&summary)
        .args(["--run-dir"])
        .arg(ledger::run_dir(repo.path(), "bench"))
        .args([
            "--problem",
            "circle_packing-26",
            "--models",
            "mock-bench-ring/ring",
            "--max-samples",
            "10",
            "--seed",
            "3",
            "--wall-secs",
            "1.5",
            "--version",
            "0.0.0-test",
            "--git-sha",
            "abc1234",
            "--out",
        ])
        .arg(&results)
        .status()
        .expect("python is needed");
    assert!(st.success());
    let j: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&results).unwrap()).unwrap();
    for k in ["best_score", "valid", "samples_to_best", "total_samples", "cost_usd", "models", "wall_clock_secs", "throng_version", "git_sha", "best_program"] {
        assert!(!j[k].is_null(), "missing {k}: {j}");
    }
    assert_eq!(j["total_samples"], 10);
    assert_eq!(j["valid"], true);
    assert_eq!(j["git_sha"], "abc1234");
    assert_eq!(j["models"].as_array().unwrap().len(), 1);
    let best = std::fs::read_to_string(j["best_program"].as_str().unwrap()).unwrap();
    assert!(best.contains("INNER = "));
}
