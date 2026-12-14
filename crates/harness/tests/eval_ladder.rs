//! `throng eval`'s `ladder` arm: cheapest rung first, throng runs every answer
//! on the public tests, escalates on a failure with the failed program in the
//! prompt, and hands back nothing when no rung passes. Also the `answered` /
//! false-"done" metric. Fake providers; no network and no real claude.

use parking_lot::Mutex;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use throng_harness::eval::ladder::{retry_prompt, STRESS_PROMPT};
use throng_harness::eval::runner::read_rows;
use throng_harness::eval::{self, ModelRef, RunConfig};
use throng_harness::llm::sched::LlmScheduler;
use throng_harness::llm::{ChatRequest, ChatResponse, Delta, Provider, ProviderError, Usage};

const RIGHT: &str = "```python\na, b = map(int, input().split())\nprint(a + b)\n```";
const WRONG: &str = "```python\na, b = map(int, input().split())\nprint(a - b)\n```";
/// Passes the public test (2 3 -> 5) and fails the hidden one (10 20 -> 30).
const OVERFIT: &str = "```python\nprint(5)\n```";
/// Right for a < 5 only: passes the public test, fails the hidden one.
const EDGE: &str = "```python\na, b = map(int, input().split())\nprint(a + b if a < 5 else a * b)\n```";
/// A stress kit with a correct brute force.
const KIT: &str = "```python\ndef gen(rng):\n    return f\"{rng.randint(0, 9)} {rng.randint(0, 9)}\"\n\ndef brute(inp):\n    a, b = map(int, inp.split())\n    return str(a + b)\n```";
/// A kit whose brute force is wrong: it fails the public test, so it is not trusted.
const BAD_KIT: &str = "```python\ndef gen(rng):\n    return f\"{rng.randint(0, 9)} {rng.randint(0, 9)}\"\n\ndef brute(inp):\n    a, b = map(int, inp.split())\n    return str(a - b)\n```";

/// Answers by model name: `right`, `wrong`, `overfit`, `quit` (no program).
/// Prices: `cheap*` 1/2 per million tokens, the rest 10/20.
#[derive(Default)]
struct Fake {
    prompts: Mutex<Vec<(String, String)>>,
    bad_kit: std::sync::atomic::AtomicBool,
}

#[async_trait::async_trait]
impl Provider for Fake {
    fn id(&self) -> &str {
        "fake"
    }
    fn kind(&self) -> &str {
        "fake"
    }
    fn price(&self, model: &str) -> Option<(f64, f64)> {
        Some(if model.starts_with("cheap") { (1.0, 2.0) } else { (10.0, 20.0) })
    }
    async fn chat(&self, req: &ChatRequest, _on_delta: Delta<'_>) -> Result<ChatResponse, ProviderError> {
        let user = req.messages.iter().find(|m| m.role == throng_harness::llm::Role::User).unwrap().content.clone();
        let kit = user.starts_with(STRESS_PROMPT);
        self.prompts.lock().push((req.model.clone(), user));
        if kit {
            let text = if self.bad_kit.load(std::sync::atomic::Ordering::SeqCst) { BAD_KIT } else { KIT };
            return Ok(ChatResponse { text: text.into(), usage: Usage { input_tokens: 1000, output_tokens: 100, ..Default::default() }, ..Default::default() });
        }
        let text = match req.model.trim_start_matches("cheap-") {
            "edge" => EDGE,
            "right" => RIGHT,
            "wrong" => WRONG,
            "overfit" => OVERFIT,
            _ => "NOT DONE",
        };
        Ok(ChatResponse { text: text.into(), usage: Usage { input_tokens: 1000, output_tokens: 100, ..Default::default() }, ..Default::default() })
    }
}

struct Rig {
    dir: tempfile::TempDir,
    sched: Arc<LlmScheduler>,
    fake: Arc<Fake>,
}

impl Rig {
    fn new(public: bool) -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let suite = dir.path().join("suite");
        std::fs::create_dir_all(&suite).unwrap();
        std::fs::write(suite.join("suite.toml"), "name = \"add\"\nversion = \"1\"\nchecker = \"python-io\"\ntimeout_s = 20\n").unwrap();
        let public = if public { r#", "public_tests": [{"stdin": "2 3", "stdout": "5"}]"# } else { "" };
        let line = format!(r#"{{"id": "t1", "prompt": "Print a+b.", "tests": [{{"stdin": "2 3", "stdout": "5"}}, {{"stdin": "10 20", "stdout": "30"}}]{public}}}"#);
        std::fs::write(suite.join("tasks.jsonl"), format!("{line}\n")).unwrap();
        let sched = Arc::new(LlmScheduler::new());
        let fake = Arc::new(Fake::default());
        sched.add_lane("fake", fake.clone(), 4, None);
        Rig { dir, sched, fake }
    }

    fn out(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    async fn run(&self, out: &str, models: &[&str], arm: &str, budget_usd: Option<f64>) -> Vec<eval::runner::Row> {
        let mut cfg = RunConfig::new(self.dir.path().join("suite"), self.out(out), &[arm]);
        cfg.budget_usd = budget_usd;
        let r = eval::run(cfg, self.sched.clone(), models.iter().map(|m| model(m)).collect()).await.unwrap();
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        read_rows(&self.out(out)).unwrap()
    }
}

fn model(name: &str) -> ModelRef {
    ModelRef { label: format!("fake/{name}"), lane: "fake".into(), model: name.into(), num_ctx: None }
}

fn output(file: &str) -> Value {
    serde_json::from_str(&std::fs::read_to_string(Path::new(file)).unwrap()).unwrap()
}

fn notes(v: &Value) -> Vec<Value> {
    v["transcript"].as_array().unwrap().iter().filter(|t| t.get("rung").is_some() || t.get("verified").is_some()).cloned().collect()
}

fn have_python() -> bool {
    let ok = eval::python::find().is_some();
    if !ok {
        eprintln!("skipping: python was not found");
    }
    ok
}

#[tokio::test]
async fn a_verified_cheap_answer_stops_the_ladder() {
    if !have_python() {
        return;
    }
    let rig = Rig::new(true);
    let rows = rig.run("o", &["cheap-right", "right"], "ladder", None).await;
    let m = &rows[0].metrics;
    assert_eq!((m.pass, m.answered, m.calls), (1, 1, 1));
    // Only the cheap rung ran: 1000 in at $1/M + 100 out at $2/M.
    assert!((m.cost_usd - 0.0012).abs() < 1e-12, "{}", m.cost_usd);
    let prompts = rig.fake.prompts.lock();
    assert_eq!(prompts.iter().map(|p| p.0.as_str()).collect::<Vec<_>>(), ["cheap-right"]);
}

#[tokio::test]
async fn a_failed_check_escalates_with_the_failed_program_and_the_failing_test() {
    if !have_python() {
        return;
    }
    let rig = Rig::new(true);
    let rows = rig.run("o", &["cheap-wrong", "right"], "ladder", None).await;
    let m = &rows[0].metrics;
    assert_eq!((m.pass, m.answered, m.calls), (1, 1, 2));
    let prompts = rig.fake.prompts.lock();
    assert_eq!(prompts.iter().map(|p| p.0.as_str()).collect::<Vec<_>>(), ["cheap-wrong", "right"]);
    let second = &prompts[1].1;
    assert!(second.contains("print(a - b)") && second.contains("expected: \"5\"") && second.contains("got: \"-1\""), "{second}");
    let n = notes(&output(&rows[0].output_file));
    assert_eq!(n[0]["verified"], false);
    assert_eq!(n[1]["verified"], true);
    assert_eq!(n[1]["model"], "fake/right");
}

#[tokio::test]
async fn no_verified_rung_means_no_answer_and_no_false_done() {
    if !have_python() {
        return;
    }
    let rig = Rig::new(true);
    let rows = rig.run("ladder", &["cheap-wrong", "wrong"], "ladder", None).await;
    let m = &rows[0].metrics;
    assert_eq!((m.pass, m.answered, m.calls), (0, 0, 2));
    let v = output(&rows[0].output_file);
    assert_eq!(v["answer_text"], "");
    assert!(notes(&v).iter().any(|n| n["why"].as_str().is_some_and(|w| w.contains("no answer is handed back"))));

    // The plain agent hands the same failing program back: a false "done".
    let rows = rig.run("agent", &["wrong"], "agent", None).await;
    assert_eq!((rows[0].metrics.pass, rows[0].metrics.answered), (0, 1));
    let summary = eval::report::write(&rig.out("agent")).unwrap();
    assert!(summary.contains("| answered | false done |") && summary.contains("| 1 | 1/1 (100.0%) |"), "{summary}");
}

#[tokio::test]
async fn a_rung_that_gives_up_escalates_without_a_program() {
    if !have_python() {
        return;
    }
    let rig = Rig::new(true);
    let rows = rig.run("o", &["cheap-quit", "right"], "ladder", None).await;
    assert_eq!(rows[0].metrics.pass, 1);
    let prompts = rig.fake.prompts.lock();
    assert!(prompts[1].1.contains("An earlier attempt gave no program"), "{}", prompts[1].1);
}

#[tokio::test]
async fn passing_the_public_tests_is_not_proof_the_hidden_tests_pass() {
    if !have_python() {
        return;
    }
    // Verification is only as strong as the public tests: an overfit program
    // passes them, is handed back, and the hidden tests catch it.
    let rig = Rig::new(true);
    let rows = rig.run("o", &["cheap-overfit", "right"], "ladder", None).await;
    assert_eq!((rows[0].metrics.pass, rows[0].metrics.answered, rows[0].metrics.calls), (0, 1, 1));
}

#[tokio::test]
async fn without_public_tests_the_first_rung_answers_unverified() {
    if !have_python() {
        return;
    }
    let rig = Rig::new(false);
    let rows = rig.run("o", &["cheap-wrong", "right"], "ladder", None).await;
    assert_eq!((rows[0].metrics.pass, rows[0].metrics.answered, rows[0].metrics.calls), (0, 1, 1));
    let n = notes(&output(&rows[0].output_file));
    assert!(n[0]["verified"].is_null() && n[0]["why"].as_str().unwrap().contains("cannot be verified"));
}

#[tokio::test]
async fn the_dollar_budget_stops_the_ladder_before_the_next_rung() {
    if !have_python() {
        return;
    }
    let rig = Rig::new(true);
    // The cheap rung costs $0.0012; a $0.001 budget allows it and no more.
    let rows = rig.run("o", &["cheap-wrong", "right"], "ladder", Some(0.001)).await;
    assert_eq!((rows[0].metrics.pass, rows[0].metrics.calls), (0, 1));
    assert_eq!(rig.fake.prompts.lock().len(), 1);
}

#[test]
fn ladder_specs_parse() {
    assert_eq!(eval::arm("ladder").unwrap().name(), "ladder");
    assert_eq!(eval::arm("ladder:30").unwrap().name(), "ladder:30");
    assert!(eval::arm("ladder:0").is_err() && eval::arm("ladder:x").is_err());
    let p = retry_prompt("Do it.", Some("print(1)\n"), "test 0 failed");
    assert!(p.starts_with("Do it.") && p.contains("print(1)") && p.contains("test 0 failed"));
}

#[tokio::test]
async fn the_checker_imports_what_the_session_python_can() {
    // Sessions are told numpy is available and their Python sees user site
    // packages; the checker must see the same, or a correct numpy answer fails.
    let Some(py) = eval::python::find() else { return };
    let has_numpy = std::process::Command::new(&py).args(["-E", "-c", "import numpy"]).status().map(|s| s.success()).unwrap_or(false);
    if !has_numpy {
        eprintln!("skipping: numpy is not importable");
        return;
    }
    let r = eval::python::run("import numpy as np\nprint(int(np.int64(2) + 3))\n", "", None, std::time::Duration::from_secs(60)).await.unwrap();
    assert_eq!((r.exit_code, r.stdout.trim()), (0, "5"));
}

#[tokio::test]
async fn the_stress_check_catches_what_the_samples_miss_and_escalates() {
    if !have_python() {
        return;
    }
    let rig = Rig::new(true);
    // Plain ladder: the edge-case bug passes the sample and is handed back.
    let rows = rig.run("plain", &["cheap-edge", "right"], "ladder", None).await;
    assert_eq!((rows[0].metrics.pass, rows[0].metrics.answered, rows[0].metrics.calls), (0, 1, 1));
    // With the stress check the brute force finds a counterexample (a >= 5),
    // the next rung gets it and answers right.
    rig.fake.prompts.lock().clear();
    let rows = rig.run("stress", &["cheap-edge", "right"], "ladder-stress", None).await;
    assert_eq!((rows[0].arm.as_str(), rows[0].metrics.pass, rows[0].metrics.answered, rows[0].metrics.calls), ("ladder-stress", 1, 1, 3));
    let prompts = rig.fake.prompts.lock();
    // Session, kit (cheapest model), session; the kit is built once.
    assert_eq!(prompts.iter().map(|p| p.0.as_str()).collect::<Vec<_>>(), ["cheap-edge", "cheap-edge", "right"]);
    assert!(prompts[1].1.starts_with(STRESS_PROMPT));
    assert!(prompts[2].1.contains("disagrees with a brute force") && prompts[2].1.contains("a * b"), "{}", prompts[2].1);
    let v = output(&rows[0].output_file);
    let t = v["transcript"].as_array().unwrap();
    assert!(t.iter().any(|n| n["stress_kit"] == "trusted" && n["cases"] == 30));
    assert!(t.iter().any(|n| n["check"] == "stress" && n["verified"] == false));
}

#[tokio::test]
async fn a_brute_force_that_fails_the_samples_is_not_trusted() {
    if !have_python() {
        return;
    }
    let rig = Rig::new(true);
    rig.fake.bad_kit.store(true, std::sync::atomic::Ordering::SeqCst);
    let rows = rig.run("o", &["cheap-right", "right"], "ladder-stress", None).await;
    // The kit is skipped, so the right cheap answer stands on the public tests.
    assert_eq!((rows[0].metrics.pass, rows[0].metrics.calls), (1, 2));
    let v = output(&rows[0].output_file);
    let skipped = v["transcript"].as_array().unwrap().iter().find(|n| n["stress_kit"] == "skipped").cloned().unwrap();
    assert!(skipped["why"].as_str().unwrap().contains("does not reproduce a public test"), "{skipped}");
}

#[tokio::test]
async fn a_right_answer_passes_the_stress_check() {
    if !have_python() {
        return;
    }
    let rig = Rig::new(true);
    let rows = rig.run("o", &["cheap-right", "right"], "ladder-stress", None).await;
    assert_eq!((rows[0].metrics.pass, rows[0].metrics.answered, rows[0].metrics.calls), (1, 1, 2));
    assert_eq!(eval::arm("ladder-stress:30").unwrap().name(), "ladder-stress:30");
}

#[tokio::test]
async fn a_slow_brute_force_keeps_the_cases_it_finished() {
    if !have_python() {
        return;
    }
    let kit = "import time\ndef gen(rng):\n    return f\"{rng.randint(0, 9)} {rng.randint(0, 9)}\"\n\ndef brute(inp):\n    time.sleep(0.2)\n    a, b = map(int, inp.split())\n    return str(a + b)\n";
    let public = serde_json::json!([{"stdin": "2 3", "stdout": "5"}]);
    let code = throng_harness::eval::ladder::stress_harness_with(kit, &public, 30, 1, 5);
    let r = eval::python::run(&code, "", None, std::time::Duration::from_secs(60)).await.unwrap();
    let line = r.stdout.lines().find_map(|l| l.strip_prefix("@@STRESS@@ ")).unwrap_or_else(|| panic!("{}", r.stdout));
    let v: Value = serde_json::from_str(line).unwrap();
    let n = v["cases"].as_array().unwrap().len();
    assert!(v["valid"] == true && (5..30).contains(&n), "{v}");
}

#[test]
fn done_claims_count_workers_that_handed_in_a_checked_change() {
    use throng_harness::events::AgentState;
    use throng_harness::swarm::{done_counts, AgentRow};
    let row = |role: &str, files: usize, check_ok: Option<bool>| AgentRow {
        id: String::new(),
        idx: 0,
        role: role.into(),
        state: AgentState::Done,
        task: String::new(),
        steps: 0,
        tokens: 0,
        last_tool: String::new(),
        detail: String::new(),
        summary: String::new(),
        files,
        added: 0,
        removed: 0,
        checks: 0,
        check_ok,
        blocked: 0,
    };
    let rows = vec![row("worker", 2, Some(true)), row("worker", 1, Some(false)), row("worker", 0, Some(false)), row("worker", 3, None), row("planner", 1, Some(false))];
    assert_eq!(done_counts(&rows), (2, 1));
}
