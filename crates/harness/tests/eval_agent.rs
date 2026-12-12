//! `throng eval`'s agentic arms: the python agent loop, answer clustering,
//! `sc-agent`, the dollar budget and the Claude Code command line. Fake
//! providers; no network and no real claude.

use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use throng_harness::eval::agent::{claude_command, parse_session, PARAGRAPH};
use throng_harness::eval::cluster::{cluster, says_equivalent, EQUIVALENCE_PROMPT};
use throng_harness::eval::runner::read_rows;
use throng_harness::eval::{self, ArmCtx, Limits, ModelRef, RunConfig, Suite, Task};
use throng_harness::llm::sched::LlmScheduler;
use throng_harness::llm::{ChatRequest, ChatResponse, Delta, Provider, ProviderError, Role, ToolCall, Usage};

/// Judges `1/2` and `0.5` equivalent. As a solver it answers by model name:
/// `py` uses the python tool first, `two` says 2, anything else says 3.
#[derive(Default)]
struct Fake {
    sessions: AtomicUsize,
    judged: AtomicUsize,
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
        let last = req.messages.last().unwrap();
        let mut r = ChatResponse { usage: Usage { input_tokens: 100, output_tokens: 10, ..Default::default() }, ..Default::default() };
        if last.content.starts_with(EQUIVALENCE_PROMPT) {
            self.judged.fetch_add(1, Ordering::SeqCst);
            let pair = last.content.split("Answer 1:").nth(1).unwrap();
            r.text = if pair.contains("1/2") && pair.contains("0.5") { "EQUIVALENT" } else { "DIFFERENT" }.into();
            return Ok(r);
        }
        assert!(req.messages.iter().any(|m| m.content.contains(PARAGRAPH)));
        assert_eq!(req.tools.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["python"]);
        if last.role != Role::Tool {
            self.sessions.fetch_add(1, Ordering::SeqCst);
        }
        r.text = match (req.model.as_str(), last.role == Role::Tool) {
            ("py", false) => {
                r.tool_calls = vec![ToolCall { id: "c1".into(), name: "python".into(), args: json!({"code": "import sys\nprint(6 * 7)\nprint('warn', file=sys.stderr)"}) }];
                String::new()
            }
            ("py", true) => {
                assert!(last.content.contains("42") && last.content.contains("warn"), "{}", last.content);
                "It is \\boxed{42}".into()
            }
            ("two", _) => "I get \\boxed{2}".into(),
            _ => "I get \\boxed{3}".into(),
        };
        Ok(r)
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
        let fake = Arc::new(Fake::default());
        sched.add_lane("fake", fake.clone(), 4, None);
        Rig { dir, sched, fake }
    }

    fn suite(&self) -> PathBuf {
        self.dir.path().join("suite")
    }

    fn out(&self) -> PathBuf {
        self.dir.path().join("out")
    }

    async fn run(&self, models: &[&str], arms: &[&str], budget_usd: Option<f64>) -> eval::RunReport {
        let mut cfg = RunConfig::new(self.suite(), self.out(), arms);
        cfg.budget_usd = budget_usd;
        eval::run(cfg, self.sched.clone(), models.iter().map(|m| model(m)).collect()).await.unwrap()
    }
}

fn model(name: &str) -> ModelRef {
    ModelRef { label: format!("fake/{name}"), lane: "fake".into(), model: name.into(), num_ctx: None }
}

fn output(file: &str) -> Value {
    serde_json::from_str(&std::fs::read_to_string(Path::new(file)).unwrap()).unwrap()
}

#[tokio::test]
async fn the_agent_loop_runs_python_and_returns_the_final_answer() {
    if eval::python::find().is_none() {
        eprintln!("skipping: python was not found");
        return;
    }
    let rig = Rig::new();
    let r = rig.run(&["py"], &["agent"], None).await;
    assert!(r.errors.is_empty(), "{:?}", r.errors);
    let rows = read_rows(&rig.out()).unwrap();
    let m = &rows[0].metrics;
    assert_eq!((rows[0].arm.as_str(), m.pass, m.calls, m.tokens_in, m.tokens_out), ("agent", 1, 2, 200, 20));
    assert!((m.cost_usd - 0.00024).abs() < 1e-12, "{}", m.cost_usd);
    let v = output(&rows[0].output_file);
    assert_eq!(v["answer_text"], "It is \\boxed{42}");
    let calls = v["transcript"].as_array().unwrap();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0]["tool_calls"][0]["name"], "python");
    assert!(calls[1]["tool_runs"][0]["result"].as_str().unwrap().contains("42"));
}

#[tokio::test]
async fn clustering_merges_equivalent_answers() {
    let rig = Rig::new();
    let suite = Arc::new(Suite::load(&rig.suite()).unwrap());
    let ctx = ArmCtx::new(suite, rig.sched.clone(), vec![model("m")], Limits::default(), 0);
    let task = Task { id: "t1".into(), prompt: "What is it?".into(), ..Default::default() };
    let answers: Vec<String> = ["\\boxed{2}", "so \\boxed{1/2}", "\\boxed{0.5}", "\\boxed{ 1/2 }"].iter().map(|s| s.to_string()).collect();
    let c = cluster(&task, &answers, &ctx).await;
    assert_eq!(c.iter().map(|c| c.members.clone()).collect::<Vec<_>>(), [vec![1, 2, 3], vec![0]]);
    assert_eq!(c[0].representative, 1);
    // One call per pair of distinct strings at most; equal strings need none.
    let judged = rig.fake.judged.load(Ordering::SeqCst);
    assert!((2..=3).contains(&judged), "{judged}");
    assert_eq!(ctx.spent().calls, judged as u64);
    assert!(ctx.spent().transcript.iter().any(|(_, r)| r["output"] == "EQUIVALENT"));

    assert!(says_equivalent("These are EQUIVALENT."));
    assert!(!says_equivalent("DIFFERENT"));
    assert!(!says_equivalent("They are not equivalent."));
}

#[tokio::test]
async fn sc_agent_picks_the_largest_cluster() {
    let rig = Rig::new();
    let r = rig.run(&["two", "b", "c"], &["sc-agent:3"], None).await;
    assert!(r.errors.is_empty(), "{:?}", r.errors);
    let rows = read_rows(&rig.out()).unwrap();
    // Three sessions; unequal integers need no comparison.
    assert_eq!((rows[0].arm.as_str(), rows[0].metrics.calls), ("sc-agent:3", 3));
    assert_eq!(output(&rows[0].output_file)["answer_text"], "I get \\boxed{3}");
}

#[tokio::test]
async fn the_dollar_budget_stops_new_sessions() {
    let rig = Rig::new();
    // One call costs $0.00012, so the first session uses the budget up.
    let r = rig.run(&["b"], &["sc-agent:3"], Some(0.0001)).await;
    assert!(r.errors.is_empty(), "{:?}", r.errors);
    assert_eq!(rig.fake.sessions.load(Ordering::SeqCst), 1);
    let rows = read_rows(&rig.out()).unwrap();
    assert_eq!(rows[0].metrics.calls, 1);
    assert!((rows[0].metrics.cost_usd - 0.00012).abs() < 1e-12);
    let v = output(&rows[0].output_file);
    assert!(v["transcript"].as_array().unwrap().iter().any(|r| r["not_started"].as_str().is_some_and(|s| s.contains("budget"))));
}

#[tokio::test]
async fn the_summary_flags_unmatched_spend() {
    let rig = Rig::new();
    let r = rig.run(&["b"], &["agent", "sc-agent:3"], None).await;
    assert!(r.errors.is_empty(), "{:?}", r.errors);
    let summary = std::fs::read_to_string(rig.out().join("summary.md")).unwrap();
    assert!(summary.contains("## Matched comparisons"), "{summary}");
    assert!(summary.contains("UNMATCHED: sc-agent:3 spent more than 1.1x agent"), "{summary}");
}

#[test]
fn the_claude_command_allows_only_the_listed_tools() {
    let cmd = claude_command(Path::new("claude"), Path::new("."), "haiku", 60, &json!({"disableAllHooks": true}), &[]);
    let args: Vec<String> = cmd.as_std().get_args().map(|a| a.to_string_lossy().into_owned()).collect();
    let after = |flag: &str| {
        let at = args.iter().position(|a| a == flag).unwrap_or_else(|| panic!("{flag} in {args:?}"));
        args[at + 1..].iter().take_while(|a| !a.starts_with("--")).cloned().collect::<Vec<_>>()
    };
    assert_eq!(after("--allowedTools"), ["Read", "Write", "Edit", "Glob", "Grep", "Bash(python:*)", "Bash(python3:*)"]);
    assert_eq!(after("--max-turns"), ["60"]);
    assert_eq!(after("--model"), ["haiku"]);
    assert_eq!(after("--output-format"), ["json"]);
    for flag in ["--strict-mcp-config", "--disable-slash-commands"] {
        assert!(args.iter().any(|a| a == flag), "{flag}");
    }
    let envs: Vec<(String, Option<String>)> = cmd.as_std().get_envs().map(|(k, v)| (k.to_string_lossy().into_owned(), v.map(|v| v.to_string_lossy().into_owned()))).collect();
    for k in ["CLAUDE_CODE_DISABLE_BACKGROUND_TASKS", "CLAUDE_CODE_DISABLE_CLAUDE_MDS", "CLAUDE_CODE_DISABLE_AUTO_MEMORY"] {
        assert!(envs.contains(&(k.to_string(), Some("1".to_string()))), "{k} in {envs:?}");
    }
}

#[test]
fn claude_results_are_read_from_an_object_or_a_session_array() {
    let result = json!({"type": "result", "subtype": "success", "result": "\\boxed{1}", "total_cost_usd": 0.25, "num_turns": 3, "usage": {"input_tokens": 5, "output_tokens": 7}});
    for out in [result.to_string(), json!([{"type": "system"}, result]).to_string()] {
        let s = parse_session(&out).unwrap();
        assert_eq!((s.text.as_str(), s.cost_usd, s.turns, s.usage.output_tokens, s.is_error), ("\\boxed{1}", Some(0.25), 3, 7, false));
    }
    let s = parse_session(&json!({"type": "result", "subtype": "error_max_turns", "is_error": true, "total_cost_usd": 1.0}).to_string()).unwrap();
    assert!(s.is_error && s.subtype == "error_max_turns");
    assert!(parse_session("not json").is_none());
}
