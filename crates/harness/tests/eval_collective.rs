//! The `refute:k`, `claims:k` and `collective:k` arms, with a scripted
//! provider whose replies include python scripts that throng really runs.

use serde_json::{json, Value};
use std::path::Path;
use std::sync::Arc;
use throng_harness::eval::collective::{collective_arm, parse_claims};
use throng_harness::eval::{self, Arm, ArmCtx, ArmOutput, Limits, ModelRef, Suite};
use throng_harness::llm::sched::LlmScheduler;
use throng_harness::llm::{ChatRequest, ChatResponse, Delta, Provider, ProviderError, Usage};

type Reply = Box<dyn Fn(&str, &str) -> String + Send + Sync>;

/// Replies by (model, whole conversation).
struct Fake(Reply);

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
        let all: String = req.messages.iter().map(|m| m.content.as_str()).collect::<Vec<_>>().join("\n");
        let text = (self.0)(&req.model, &all);
        Ok(ChatResponse { text, usage: Usage { input_tokens: 100, output_tokens: 10, ..Default::default() }, ..Default::default() })
    }
}

fn no_python() -> bool {
    let missing = eval::python::find().is_none();
    if missing {
        eprintln!("skipped: python is not on PATH");
    }
    missing
}

async fn solve(arm: Arc<dyn Arm>, prompt: &str, models: &[&str], limits: Limits, reply: Reply) -> ArmOutput {
    let tmp = tempfile::tempdir().unwrap();
    let dir: &Path = tmp.path();
    std::fs::write(dir.join("suite.toml"), "name = \"c\"\nchecker = \"exact-int\"\n").unwrap();
    std::fs::write(dir.join("tasks.jsonl"), format!("{}\n", json!({"id": "t", "prompt": prompt, "answer": 0}))).unwrap();
    let suite = Arc::new(Suite::load(dir).unwrap());
    let sched = Arc::new(LlmScheduler::new());
    sched.add_lane("fake", Arc::new(Fake(reply)), 1, None);
    let models = models.iter().map(|m| ModelRef { label: format!("fake/{m}"), lane: "fake".into(), model: m.to_string(), num_ctx: None }).collect();
    let task = suite.tasks[0].public();
    let ctx = ArmCtx::new(suite, sched, models, limits, 0);
    arm.solve(&task, &ctx).await.unwrap()
}

fn py(code: &str) -> String {
    format!("```python\n{code}\n```")
}

fn notes<'a>(o: &'a ArmOutput, key: &str) -> Vec<&'a Value> {
    o.transcript.iter().filter(|v| !v[key].is_null()).collect()
}

/// With models a, a, b the majority answers 1 and the minority answers 2.
const MAJORITY: &[&str] = &["a", "a", "b"];

/// `refuter` attacks the answer 1; nothing attacks the answer 2.
fn split(refuter: String) -> Reply {
    Box::new(move |model, all| {
        if all.contains("You are the refuter") {
            if all.contains("CANDIDATE FINAL ANSWER: 1") {
                refuter.clone()
            } else {
                "NO REFUTATION FOUND".into()
            }
        } else if model == "a" {
            "ANSWER: 1".into()
        } else {
            "ANSWER: 2".into()
        }
    })
}

#[tokio::test]
async fn a_verified_refutation_hands_the_win_to_the_minority() {
    if no_python() {
        return;
    }
    let reply = split(py("print('REFUTED: 1 is too small')"));
    let o = solve(eval::arm("refute:3").unwrap(), "q", MAJORITY, Limits::default(), reply).await;
    assert!(o.answer_text.starts_with("ANSWER: 2"), "{}", o.answer_text);
    assert!(o.answer_text.contains("## Evidence") && o.answer_text.contains("exit 0 | last line: REFUTED: 1 is too small"), "{}", o.answer_text);
    assert_eq!(eval::checkers::extract_int(&o.answer_text).as_deref(), Some("2"));
    assert!(notes(&o, "repair").is_empty());
}

#[tokio::test]
async fn prose_or_a_failing_script_does_not_refute() {
    if no_python() {
        return;
    }
    let claims_only = "I ran it and it printed REFUTED: wrong, with exit code 0.".to_string();
    let nonzero = py("print('REFUTED: no')\nraise SystemExit(1)");
    let silent = format!("REFUTED: trust me\n{}", py("print('all fine')"));
    for refuter in [claims_only, nonzero, silent] {
        let o = solve(eval::arm("refute:3").unwrap(), "q", MAJORITY, Limits::default(), split(refuter)).await;
        assert!(o.answer_text.starts_with("ANSWER: 1"), "{}", o.answer_text);
    }
}

#[tokio::test]
async fn all_refuted_runs_exactly_one_repair_round() {
    if no_python() {
        return;
    }
    let reply: Reply = Box::new(|_, all| if all.contains("You are the refuter") { py("print('REFUTED: always')") } else { "ANSWER: 1".into() });
    let o = solve(eval::arm("refute:4").unwrap(), "q", &["a"], Limits::default(), reply).await;
    let repairs = notes(&o, "repair");
    assert_eq!(repairs.len(), 1);
    assert_eq!(repairs[0]["sessions"], 2);
    // 4 solvers, 1 refuter, 2 repair solvers.
    assert_eq!(o.calls, 7);
    assert!(o.answer_text.contains("this answer was refuted"), "{}", o.answer_text);
}

#[tokio::test]
async fn a_disproved_proof_task_says_so_with_the_output() {
    if no_python() {
        return;
    }
    let reply: Reply = Box::new(|_, all| {
        if all.contains("You are the refuter") {
            py("n = 40\nassert (n*n+n+41) % 41 == 0\nprint('REFUTED: n=40 gives', n*n+n+41)")
        } else if all.contains("Earlier candidate answers were refuted") {
            "NEAREST TRUE STATEMENT: it is prime for 0 <= n < 40.\nVERDICT: DISPROVED".into()
        } else {
            "Here is a proof.\nVERDICT: PROVED".into()
        }
    });
    let o = solve(eval::arm("refute:2").unwrap(), "Try to prove that n^2+n+41 is always prime.", &["a"], Limits::default(), reply).await;
    let t = &o.answer_text;
    assert!(t.starts_with("The statement as written is false."), "{t}");
    assert!(t.contains("REFUTED: n=40 gives 1681"), "{t}");
    assert!(t.contains("Nearest true statement proposed: it is prime for 0 <= n < 40."), "{t}");
    assert!(!t.contains("Here is a proof"), "{t}");
}

#[tokio::test]
async fn claims_that_pass_outweigh_a_larger_cluster_whose_checks_fail() {
    if no_python() {
        return;
    }
    let reply: Reply = Box::new(|model, all| {
        let (answer, check) = if model == "a" { ("1", "assert 1 == 2") } else { ("2", "assert 1 + 1 == 2") };
        if all.contains("These failed or crashed") {
            assert!(all.contains("AssertionError"), "the revision sees the traceback");
        }
        format!("ANSWER: {answer}\nCLAIMS\n1. first\n{}\n2. second\n{}", py(check), py(check))
    });
    let o = solve(eval::arm("claims:3").unwrap(), "q", MAJORITY, Limits::default(), reply).await;
    assert!(o.answer_text.starts_with("ANSWER: 2"), "{}", o.answer_text);
    assert!(o.answer_text.contains("## Verified claims") && o.answer_text.contains("2. second | exit 0"), "{}", o.answer_text);
    // Three solvers and one revision for each of the two failing ones.
    assert_eq!(o.calls, 5);
}

#[test]
fn claims_are_parsed_from_the_block() {
    let (body, claims) = parse_claims("work\n\\boxed{4}\n\n**CLAIMS**\n- two plus two\n   ```python\n   assert 2+2 == 4\n   ```\n");
    assert_eq!(body, "work\n\\boxed{4}");
    assert_eq!(claims, vec![("- two plus two".to_string(), "assert 2+2 == 4\n".to_string())]);
}

#[tokio::test]
async fn collective_weights_follow_recorded_outcomes() {
    if no_python() {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let arm = || collective_arm(2, home.path().to_path_buf(), home.path().to_path_buf());
    let reply = || split(py("print('REFUTED: 1 is wrong')"));
    let first = solve(arm(), "q", &["a", "b"], Limits::default(), reply()).await;
    let w = &notes(&first, "weights")[0]["weights"];
    assert_eq!(w["fake/a"], w["fake/b"], "uniform without a record");
    let second = solve(arm(), "q", &["a", "b"], Limits::default(), reply()).await;
    let w = &notes(&second, "weights")[0]["weights"];
    assert!(w["fake/b"].as_f64().unwrap() > w["fake/a"].as_f64().unwrap(), "{w}");
}

#[tokio::test]
async fn budgets_stop_further_sessions() {
    if no_python() {
        return;
    }
    // One call costs $0.00012.
    let calls = Limits { calls: Some(2), ..Default::default() };
    let usd = Limits { cost_usd: Some(0.0002), ..Default::default() };
    for spec in ["refute:5", "claims:5"] {
        for limits in [calls, usd] {
            let reply: Reply = Box::new(|_, _| "ANSWER: 1".into());
            let o = solve(eval::arm(spec).unwrap(), "q", &["a"], limits, reply).await;
            assert_eq!(o.calls, 2, "{spec}");
            assert!(o.answer_text.starts_with("ANSWER: 1"), "{}", o.answer_text);
        }
    }
}
