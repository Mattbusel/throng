//! `throng eval` (`throng_harness::eval`): answer extraction, the built-in
//! arms, budgets, the python checkers, rescoring, resume, row provenance and
//! the summary statistics. A scripted provider stands in for the model; no network.

use parking_lot::Mutex;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use throng_harness::eval::checkers::{extract_int, run_tests};
use throng_harness::eval::report::{self, percentile, sign_test, wilson};
use throng_harness::eval::runner::{read_rows, Metrics, Row};
use throng_harness::eval::{self, Arm, ArmCtx, Checker, Limits, ModelRef, RunConfig, Suite, Task};
use throng_harness::llm::sched::LlmScheduler;
use throng_harness::llm::{ChatRequest, ChatResponse, Delta, Message, Provider, ProviderError, Usage};

/// Answers with the scripted texts in turn (the last one repeats).
struct Script {
    answers: Vec<String>,
    calls: AtomicUsize,
    seen: Mutex<Vec<String>>,
}

#[async_trait::async_trait]
impl Provider for Script {
    fn id(&self) -> &str {
        "script"
    }
    fn kind(&self) -> &str {
        "script"
    }
    fn price(&self, _model: &str) -> Option<(f64, f64)> {
        Some((1.0, 2.0))
    }
    async fn chat(&self, req: &ChatRequest, _on_delta: Delta<'_>) -> Result<ChatResponse, ProviderError> {
        let n = self.calls.fetch_add(1, Ordering::SeqCst);
        self.seen.lock().push(req.messages.iter().map(|m| m.content.as_str()).collect());
        let text = self.answers.get(n).or_else(|| self.answers.last()).cloned().ok_or_else(|| ProviderError::fatal("script is empty"))?;
        Ok(ChatResponse { text, usage: Usage { input_tokens: 100, output_tokens: 10, ..Default::default() }, ..Default::default() })
    }
}

struct Rig {
    sched: Arc<LlmScheduler>,
    model: Arc<Script>,
}

impl Rig {
    fn new(answers: &[&str]) -> Rig {
        let model = Arc::new(Script { answers: answers.iter().map(|s| s.to_string()).collect(), calls: AtomicUsize::new(0), seen: Mutex::new(vec![]) });
        let sched = Arc::new(LlmScheduler::new());
        sched.add_lane("script", model.clone(), 1, None);
        Rig { sched, model }
    }
    fn models(&self) -> Vec<ModelRef> {
        vec![ModelRef { label: "script/m".into(), lane: "script".into(), model: "m".into(), num_ctx: None }]
    }
    fn calls(&self) -> usize {
        self.model.calls.load(Ordering::SeqCst)
    }
    async fn run(&self, cfg: &RunConfig) -> eval::RunReport {
        eval::run(cfg.clone(), self.sched.clone(), self.models()).await.expect("eval run")
    }
}

fn int_suite(dir: &Path, tasks: &[(&str, i64)]) -> PathBuf {
    let suite = dir.join("suite");
    std::fs::create_dir_all(&suite).unwrap();
    std::fs::write(suite.join("suite.toml"), "name = \"ints\"\nversion = \"1\"\nchecker = \"exact-int\"\nprompt_template = \"Q: {prompt}\"\nanswer_format = \"End with ANSWER: <n>\"\ntimeout_s = 10\nlicense = \"MIT\"\nsource_url = \"\"\nsource_blake3 = \"\"\n").unwrap();
    let lines: String = tasks.iter().map(|(id, a)| format!("{}\n", json!({"id": id, "prompt": format!("question {id}"), "answer": a}))).collect();
    std::fs::write(suite.join("tasks.jsonl"), lines).unwrap();
    suite
}

#[test]
fn exact_int_comes_from_boxed_and_answer_lines() {
    let got = |s: &str| extract_int(s);
    assert_eq!(got("so it is \\boxed{42}.").as_deref(), Some("42"));
    assert_eq!(got("\\boxed{1} then \\boxed{1{,}234}").as_deref(), Some("1234"));
    assert_eq!(got("work...\nANSWER: -17\n").as_deref(), Some("-17"));
    assert_eq!(got("**Final Answer:** 007").as_deref(), Some("7"));
    assert_eq!(got("\\boxed{3}\nANSWER: 4").as_deref(), Some("4"), "the later one counts");
    assert_eq!(got("ANSWER: 4\nno, \\boxed{5}").as_deref(), Some("5"));
    assert_eq!(got("ANSWER: \\boxed{8}").as_deref(), Some("8"));
    assert_eq!(got("there are 12 apples"), None);
    assert_eq!(got("ANSWER: twelve"), None);
}

#[tokio::test]
async fn sc_majority_beats_a_wrong_first_sample() {
    let tmp = tempfile::tempdir().unwrap();
    let suite = int_suite(tmp.path(), &[("t1", 7)]);
    let rig = Rig::new(&["ANSWER: 3", "ANSWER: 7", "\\boxed{7}", "ANSWER: 9", "ANSWER: 7"]);
    let out = tmp.path().join("out");
    let r = rig.run(&RunConfig::new(&suite, &out, &["sc:5"])).await;
    assert_eq!((r.written, r.errors.len()), (1, 0), "{:?}", r.errors);
    assert_eq!(rig.calls(), 5);
    let rows = read_rows(&out).unwrap();
    assert_eq!(rows[0].metrics.pass, 1);
    assert_eq!(rows[0].metrics.calls, 5);

    // The single arm takes the wrong first answer.
    let rig = Rig::new(&["ANSWER: 3", "ANSWER: 7"]);
    let out = tmp.path().join("out1");
    rig.run(&RunConfig::new(&suite, &out, &["single"])).await;
    assert_eq!(read_rows(&out).unwrap()[0].metrics.pass, 0);
}

/// Asks for one more call than the budget allows.
struct Greedy(Arc<AtomicUsize>);

#[async_trait::async_trait]
impl Arm for Greedy {
    fn name(&self) -> String {
        "greedy".into()
    }
    async fn solve(&self, task: &Task, ctx: &ArmCtx) -> anyhow::Result<eval::ArmOutput> {
        assert!(task.answer.is_none() && task.tests.is_none(), "arms never see the answer or the hidden tests");
        let mut last = String::new();
        for i in 0..10 {
            match ctx.call(0, vec![Message::user(ctx.prompt(task))], i).await {
                Ok(t) => last = t,
                Err(_) => {
                    self.0.fetch_add(1, Ordering::SeqCst);
                }
            }
        }
        Ok(ctx.output(last))
    }
}

#[tokio::test]
async fn no_arm_gets_a_call_past_the_budget() {
    let tmp = tempfile::tempdir().unwrap();
    let suite = int_suite(tmp.path(), &[("t1", 1)]);
    let refused = Arc::new(AtomicUsize::new(0));
    let count = refused.clone();
    eval::register_arm("greedy", Arc::new(move |_: &str| Ok(Arc::new(Greedy(count.clone())) as Arc<dyn Arm>)));
    let rig = Rig::new(&["ANSWER: 1"]);
    let out = tmp.path().join("out");
    let mut cfg = RunConfig::new(&suite, &out, &["greedy", "sc:8"]);
    cfg.budget_calls = Some(3);
    rig.run(&cfg).await;
    assert_eq!(rig.calls(), 6, "three calls for each of the two arms");
    assert_eq!(refused.load(Ordering::SeqCst), 7);
    assert!(read_rows(&out).unwrap().iter().all(|r| r.metrics.calls == 3));

    // A token budget stops further calls once it is used up (110 tokens a call).
    let ctx = ArmCtx::new(Arc::new(Suite::load(&suite).unwrap()), rig.sched.clone(), rig.models(), Limits { tokens: Some(200), ..Default::default() }, 0);
    assert!(ctx.call(0, vec![Message::user("a")], 0).await.is_ok());
    assert!(ctx.call(0, vec![Message::user("b")], 1).await.is_ok());
    assert!(ctx.call(0, vec![Message::user("c")], 2).await.is_err());
    assert_eq!(ctx.spent().calls, 2);
}

fn code(body: &str) -> String {
    format!("Here:\n```python\n{body}\n```\n")
}

#[tokio::test]
async fn python_checkers_pass_right_code_and_fail_wrong_code_and_timeouts() {
    if eval::python::find().is_none() {
        eprintln!("skipped: python is not on PATH");
        return;
    }
    let long = Duration::from_secs(60);
    let io = json!([{"stdin": "2 3\n", "stdout": "5\n"}, {"stdin": "10 -4\n", "stdout": "6"}]);
    let task = Task { id: "add".into(), ..Default::default() };
    let v = |text: String, t: Duration| {
        let (task, io) = (task.clone(), io.clone());
        async move { run_tests(Checker::PythonIo, &task, &io, &text, t).await.unwrap() }
    };
    let right = v(code("a, b = map(int, input().split())\nprint(a + b)"), long).await;
    assert!(right.pass, "{}", right.detail);
    assert_eq!(right.score, 1.0);
    assert!(!v(code("a, b = map(int, input().split())\nprint(a * b)"), long).await.pass);
    let slow = v(code("while True:\n    pass"), Duration::from_secs(2)).await;
    assert!(!slow.pass && slow.detail.contains("timed out"), "{}", slow.detail);

    let tests = json!("def check(f):\n    assert f(2) == 4\n    assert f(-3) == 9\n");
    let task = Task { id: "sq".into(), entry_point: Some("sq".into()), ..Default::default() };
    let f = |text: String, t: Duration| {
        let (task, tests) = (task.clone(), tests.clone());
        async move { run_tests(Checker::PythonFunc, &task, &tests, &text, t).await.unwrap() }
    };
    let right = f(code("def sq(x):\n    return x * x"), long).await;
    assert!(right.pass, "{}", right.detail);
    assert!(!f(code("def sq(x):\n    return 2 * x"), long).await.pass);
    assert!(!f(code("import sys\ndef sq(x):\n    return 0\nsys.exit(0)"), long).await.pass, "leaving before the tests is not passing");
    let slow = f(code("def sq(x):\n    while True:\n        pass"), Duration::from_secs(2)).await;
    assert!(!slow.pass && slow.detail == "timed out", "{}", slow.detail);
}

#[tokio::test]
async fn bon_picks_the_sample_that_passes_the_public_tests() {
    if eval::python::find().is_none() {
        eprintln!("skipped: python is not on PATH");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let suite = tmp.path().join("suite");
    std::fs::create_dir_all(&suite).unwrap();
    std::fs::write(suite.join("suite.toml"), "name = \"f\"\nchecker = \"python-func\"\ntimeout_s = 60\n").unwrap();
    let task = json!({"id": "f/0", "prompt": "square", "public_tests": "assert sq(3) == 9", "tests": "assert sq(5) == 25 # HIDDEN"});
    std::fs::write(suite.join("tasks.jsonl"), format!("{task}\n")).unwrap();
    let wrong = code("def sq(x):\n    return x + x");
    let right = code("def sq(x):\n    return x * x");
    // Two wrong samples outvote one right one; bon still finds it.
    let rig = Rig::new(&[&wrong, &wrong, &right]);
    let out = tmp.path().join("out");
    rig.run(&RunConfig::new(&suite, &out, &["bon:3"])).await;
    assert_eq!(read_rows(&out).unwrap()[0].metrics.pass, 1);
    assert!(rig.model.seen.lock().iter().all(|p| !p.contains("HIDDEN")));
}

#[tokio::test]
async fn rows_carry_provenance_rescore_agrees_and_resume_skips_them() {
    let tmp = tempfile::tempdir().unwrap();
    let suite = int_suite(tmp.path(), &[("a/1", 5), ("b", 6)]);
    let rig = Rig::new(&["ANSWER: 5"]);
    let out = tmp.path().join("out");
    let mut cfg = RunConfig::new(&suite, &out, &["single"]);
    cfg.limit = Some(1);
    let r = rig.run(&cfg).await;
    assert_eq!((r.written, r.skipped, rig.calls()), (1, 0, 1), "{:?}", r.errors);

    // Resume: the finished row is not run again.
    cfg.limit = None;
    let r = rig.run(&cfg).await;
    assert_eq!((r.written, r.skipped, rig.calls()), (1, 1, 2), "{:?}", r.errors);
    let r = rig.run(&cfg).await;
    assert_eq!((r.written, r.skipped, rig.calls()), (0, 2, 2));
    // Other resources may not be mixed into the same results.
    cfg.budget_calls = Some(9);
    assert!(eval::run(cfg.clone(), rig.sched.clone(), rig.models()).await.is_err());

    let text = std::fs::read_to_string(out.join("results.jsonl")).unwrap();
    assert_eq!(text.lines().count(), 2);
    for line in text.lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        for key in ["run_id", "suite", "task", "arm", "trial", "models", "metrics", "output_file", "output_blake3", "rescore_command", "commit"] {
            assert!(!row[key].is_null(), "row lacks {key}: {line}");
        }
        for key in ["pass", "score", "calls", "tokens_in", "tokens_out", "cost_usd", "latency_s"] {
            assert!(row["metrics"][key].is_number(), "metrics lack {key}: {line}");
        }
        let file = PathBuf::from(row["output_file"].as_str().unwrap());
        let bytes = std::fs::read(&file).unwrap();
        assert_eq!(row["output_blake3"].as_str().unwrap(), blake3::hash(&bytes).to_hex().as_str());
        assert_eq!(row["metrics"]["tokens_in"], 100);
        assert_eq!(row["metrics"]["tokens_out"], 10);
        assert!((row["metrics"]["cost_usd"].as_f64().unwrap() - 0.00012).abs() < 1e-12);
        let task = row["task"].as_str().unwrap();
        assert!(row["rescore_command"].as_str().unwrap().starts_with("throng eval rescore --suite "));
        let v = eval::rescore(&suite, task, &file).await.unwrap();
        assert_eq!(v.pass as u64, row["metrics"]["pass"].as_u64().unwrap());
        assert_eq!(v.score, row["metrics"]["score"].as_f64().unwrap());
        assert_eq!(v.pass, task == "a/1");
    }
    let info: Value = serde_json::from_str(&std::fs::read_to_string(out.join("run.json")).unwrap()).unwrap();
    for key in ["suite_hash", "arms", "models", "seed", "throng_version", "commit", "start", "end"] {
        assert!(!info[key].is_null(), "run.json lacks {key}");
    }
    assert!(std::fs::read_to_string(out.join("summary.md")).unwrap().contains("| single | 2 | 50.0% |"));
}

#[tokio::test]
async fn a_failed_model_call_leaves_no_row_to_resume_over() {
    let tmp = tempfile::tempdir().unwrap();
    let suite = int_suite(tmp.path(), &[("t", 1)]);
    let rig = Rig::new(&[]);
    let out = tmp.path().join("out");
    let r = rig.run(&RunConfig::new(&suite, &out, &["single"])).await;
    assert_eq!((r.written, r.errors.len()), (0, 1));
    assert!(read_rows(&out).unwrap().is_empty());
}

fn row(arm: &str, task: usize, pass: u8, latency_s: f64) -> Row {
    Row {
        run_id: "r".into(),
        suite: "s".into(),
        task: format!("t{task}"),
        arm: arm.into(),
        trial: 0,
        models: vec!["script/m".into()],
        metrics: Metrics { pass, score: pass as f64, calls: 2, tokens_in: 90, tokens_out: 10, cost_usd: 0.5, latency_s, ..Default::default() },
        output_file: String::new(),
        output_blake3: String::new(),
        rescore_command: String::new(),
        commit: String::new(),
        failure: None,
    }
}

#[test]
fn summary_wilson_interval_and_sign_test_match_hand_values() {
    // 8 of 10, z = 1.959964: centre (0.8 + 0.192073) / 1.384146 = 0.716747,
    // half width 1.959964 * sqrt(0.016 + 0.009604) / 1.384146 = 0.226582.
    let (lo, hi) = wilson(8, 10);
    assert!((lo - 0.490162).abs() < 1e-4 && (hi - 0.943318).abs() < 1e-4, "{lo} {hi}");
    // 5 wins, 1 loss: 2 * (1 + 6) / 64.
    assert!((sign_test(5, 1) - 0.21875).abs() < 1e-12);
    assert!((sign_test(1, 5) - 0.21875).abs() < 1e-12);
    assert!((sign_test(8, 0) - 0.0078125).abs() < 1e-12);
    assert_eq!(sign_test(3, 3), 1.0);
    assert_eq!(sign_test(0, 0), 1.0);
    assert_eq!(percentile(&[4.0, 1.0, 3.0, 2.0], 50.0), 2.0);
    assert_eq!(percentile(&[4.0, 1.0, 3.0, 2.0], 90.0), 4.0);

    // Ten shared tasks: the second arm wins 5 and loses 1 against the first.
    let mut rows = Vec::new();
    for t in 0..10 {
        rows.push(row("single", t, u8::from(t < 4), t as f64 + 1.0));
        rows.push(row("sc:5", t, u8::from(t != 0 && t < 9), 1.0));
    }
    let md = report::render(&rows, None);
    assert!(md.contains("| single | 10 | 40.0% | 16.8-68.7% | - | - | 100 | 0.500000 | 1.250000 | 5.00 | 9.00 | 2.00 |"), "{md}");
    assert!(md.contains("| sc:5 | 10 | 80.0% | 49.0-94.3% | 5/1 | 0.2188 |"), "{md}");
}
