//! Context compaction (`throng_harness::compact`): oversized tool output is
//! clipped with a marker and kept whole in the notes, compaction past the
//! threshold keeps the system prompt, the task and the last 6 messages,
//! tool calls stay paired with their results, a failed digest falls back to
//! dropping the oldest tool results first, and the Compacted event fires.
//! A mock provider stands in for the model; no network.

use parking_lot::Mutex;
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use throng_harness::compact::*;
use throng_harness::events::SwarmEvent;
use throng_harness::llm::sched::{Budget, BudgetState, LlmScheduler};
use throng_harness::llm::{ChatRequest, ChatResponse, Delta, Message, Provider, ProviderError, Role, ToolCall};
use throng_harness::tools::Emit;

const DIGEST: &str = "## Goal\nFix the parser so nested blocks parse.\n## Decisions made\n- keep the recursive descent parser\n## Files read\n- src/parser.rs - the block parser\n## Files changed\n- src/parser.rs - handle nested braces\n## Check results so far\n- 3 failing tests in tests/parse.rs\n## Open todo items\n- run check\n## Known dead ends\n- none";
const TASK: &str = "Goal of the swarm: g\n\nYour task: fix the parser";

/// A model that writes `DIGEST`, or fails every call.
struct MockModel {
    fail: bool,
    calls: AtomicUsize,
    seen: Mutex<Vec<ChatRequest>>,
}

#[async_trait::async_trait]
impl Provider for MockModel {
    fn id(&self) -> &str {
        "mock"
    }
    fn kind(&self) -> &str {
        "mock"
    }
    fn price(&self, _model: &str) -> Option<(f64, f64)> {
        None
    }
    async fn chat(&self, req: &ChatRequest, _on_delta: Delta<'_>) -> Result<ChatResponse, ProviderError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.seen.lock().push(req.clone());
        if self.fail {
            Err(ProviderError::fatal("mock model is down"))
        } else {
            Ok(ChatResponse { text: DIGEST.into(), ..Default::default() })
        }
    }
}

struct Rig {
    sched: LlmScheduler,
    budget: BudgetState,
    model: Arc<MockModel>,
}

impl Rig {
    fn new(fail: bool) -> Rig {
        let model = Arc::new(MockModel { fail, calls: AtomicUsize::new(0), seen: Mutex::new(Vec::new()) });
        let sched = LlmScheduler::new();
        sched.add_lane("mock", model.clone(), 2, None);
        Rig { sched, budget: BudgetState::new(Budget::default()), model }
    }
    fn llm(&self) -> SummaryLlm<'_> {
        SummaryLlm { sched: &self.sched, lane: "mock", model: "mock-1", agent: "w0", budget: &self.budget, max_tokens: 1024, num_ctx: None, temperature: None }
    }
    fn calls(&self) -> usize {
        self.model.calls.load(Ordering::SeqCst)
    }
}

fn call(id: &str, name: &str) -> ToolCall {
    ToolCall { id: id.into(), name: name.into(), args: json!({ "path": format!("src/{id}.rs") }) }
}

/// System prompt, task, then `steps` rounds of an assistant message with two
/// tool calls and their two results (`result_chars` each), and a user hint
/// after every third round.
fn transcript(steps: usize, result_chars: usize) -> Vec<Message> {
    let mut m = vec![Message::system("You are a worker agent."), Message::user(TASK)];
    for s in 0..steps {
        push_step(&mut m, s, result_chars);
    }
    m
}

fn push_step(m: &mut Vec<Message>, s: usize, result_chars: usize) {
    let (a, b) = (format!("s{s}a"), format!("s{s}b"));
    m.push(Message::assistant(format!("step {s}: reading"), vec![call(&a, "read_file"), call(&b, "search")], None));
    m.push(Message::tool(a, format!("result {s}a {}", "x".repeat(result_chars))));
    m.push(Message::tool(b, format!("result {s}b {}", "y".repeat(result_chars))));
    if s % 3 == 2 {
        m.push(Message::user(format!("hint after step {s}")));
    }
}

fn same(a: &Message, b: &Message) -> bool {
    a.role == b.role && a.content == b.content && a.tool_call_id == b.tool_call_id && a.tool_calls == b.tool_calls
}

fn summaries(msgs: &[Message]) -> usize {
    msgs.iter().filter(|m| is_summary(m)).count()
}

#[test]
fn oversize_tool_output_is_clipped_with_marker_and_kept_whole_in_notes() {
    let content: String = (0..2000).map(|i| format!("line {i:04} {}", "z".repeat(40))).collect::<Vec<_>>().join("\n");
    let mut notes = vec!["an earlier note".to_string()];
    let out = shrink_tool_output("[full output of check, call c1]", &content, 12_000, &mut notes);

    assert!(out.chars().count() < 12_000, "clipped output is {} chars", out.chars().count());
    assert!(out.starts_with("line 0000 "), "head kept: {}", &out[..60]);
    assert!(out.ends_with(&format!("line 1999 {}", "z".repeat(40))), "tail kept");
    assert!(!out.contains("line 1000 "), "the middle is cut");
    let kept = out.lines().filter(|l| l.starts_with("line ")).count();
    let cut = 2000 - kept;
    assert!(cut > 1000, "most lines cut, kept {kept}");
    assert!(out.contains(&format!("[... {cut} lines cut")), "marker names the {cut} cut lines: {}", out.lines().find(|l| l.starts_with("[...")).unwrap_or("no marker"));
    assert!(out.contains("note 2"), "marker points at the note");
    // The whole output is in the notes.
    assert_eq!(notes.len(), 2);
    assert!(notes[1].starts_with("[full output of check, call c1]\n"));
    assert!(notes[1].ends_with(&content));

    // Output within the limit is left alone and not noted.
    let small = "exit 0\nall good";
    assert_eq!(shrink_tool_output("x", small, 12_000, &mut notes), small);
    assert_eq!(notes.len(), 2);

    // One enormous line (minified output) is still clipped, with the marker.
    let line = "q".repeat(50_000);
    let out = clip_output(&line, 2_000, None).expect("clipped");
    assert!(out.chars().count() < 2_400, "{}", out.chars().count());
    assert!(out.contains("1 lines cut"), "{}", &out[..out.len().min(900)]);
    assert!(clip_output("short", 2_000, None).is_none());

    // The limit follows the context budget.
    assert_eq!(tool_output_limit(400_000), TOOL_OUTPUT_LIMIT);
    assert_eq!(tool_output_limit(8_000), 2_000);
}

#[tokio::test]
async fn compaction_triggers_past_threshold_and_keeps_system_task_and_last_six() {
    let rig = Rig::new(false);
    // Under the threshold nothing happens and the model is not called.
    let mut small = transcript(3, 200);
    let before = small.clone();
    assert!(!needs_compaction(&small, 1_000_000));
    assert!(compact(&mut small, 1_000_000, &rig.llm()).await.is_none());
    assert_eq!(rig.calls(), 0);
    assert!(small.iter().zip(&before).all(|(a, b)| same(a, b)) && small.len() == before.len());

    let mut msgs = transcript(20, 1_000);
    let total = approx_chars(&msgs);
    let budget = total * 100 / 85; // the transcript is at 85% of the budget
    assert!(needs_compaction(&msgs, budget));
    assert!(!needs_compaction(&msgs, total * 100 / 75), "75% is under the threshold");
    let last6: Vec<Message> = msgs[msgs.len() - 6..].to_vec();
    assert_eq!(last6[0].role, Role::Assistant, "the test's last 6 start on a whole unit");

    let c = compact(&mut msgs, budget, &rig.llm()).await.expect("compacted");
    assert!(c.summarized, "{c:?}");
    assert_eq!(c.dropped, 0);
    assert_eq!(c.before_chars, total);
    assert!(c.after_chars < c.before_chars / 2, "{c:?}");
    assert_eq!(c.after_chars, approx_chars(&msgs));
    assert_eq!(rig.calls(), 1);

    // system, task, digest, then the last 6 messages untouched.
    assert_eq!(msgs.len(), 3 + 6);
    assert_eq!(msgs[0].role, Role::System);
    assert_eq!(msgs[0].content, "You are a worker agent.");
    assert_eq!((msgs[1].role.clone(), msgs[1].content.as_str()), (Role::User, TASK));
    for (k, m) in last6.iter().enumerate() {
        assert!(same(&msgs[3 + k], m), "recent message {k} kept as it was");
    }
    assert!(tool_pairs_intact(&msgs));

    // The request the model saw: the digest format, the task and the old turns as text.
    let seen = rig.model.seen.lock();
    let req = &seen[0];
    assert!(req.tools.is_empty() && !req.native_tools);
    assert_eq!(req.model, "mock-1");
    assert_eq!(req.messages[0].role, Role::System);
    for h in ["## Goal", "## Decisions made", "## Files read", "## Files changed", "## Check results so far", "## Open todo items", "## Known dead ends"] {
        assert!(req.messages[0].content.contains(h), "digest prompt asks for {h}");
    }
    let body = &req.messages[1].content;
    assert!(body.contains("fix the parser"), "task included");
    assert!(body.contains("result 0a") && body.contains("called read_file"), "old turns included");
    assert!(!body.contains("result 19a"), "recent turns are not summarized");
}

#[tokio::test]
async fn digest_message_is_present_after_compaction_and_folds_into_the_next() {
    let rig = Rig::new(false);
    let mut msgs = transcript(20, 1_000);
    let budget = approx_chars(&msgs) * 100 / 85;
    compact(&mut msgs, budget, &rig.llm()).await.expect("compacted");

    assert_eq!(summaries(&msgs), 1);
    let d = &msgs[2];
    assert_eq!(d.role, Role::User);
    assert!(d.content.starts_with(SUMMARY_TAG), "{}", d.content);
    assert!(d.content.contains(DIGEST), "the model's digest is in the message");
    for h in ["## Goal", "## Decisions made", "## Files changed", "## Check results so far", "## Open todo items", "## Known dead ends"] {
        assert!(d.content.contains(h));
    }

    // The run goes on; the next compaction folds the earlier digest in.
    let mut s = 20;
    while !needs_compaction(&msgs, budget) {
        push_step(&mut msgs, s, 1_000);
        s += 1;
    }
    let c = compact(&mut msgs, budget, &rig.llm()).await.expect("compacted again");
    assert!(c.summarized);
    assert_eq!(summaries(&msgs), 1, "one digest, not a stack of them");
    assert_eq!(msgs[1].content, TASK);
    let seen = rig.model.seen.lock();
    assert!(seen[1].messages[1].content.contains("EARLIER DIGEST") && seen[1].messages[1].content.contains("nested braces"));
}

#[tokio::test]
async fn compaction_emits_compacted_event() {
    let rig = Rig::new(false);
    let events: Arc<Mutex<Vec<SwarmEvent>>> = Arc::default();
    let sink = events.clone();
    let emit: Emit = Arc::new(move |e| sink.lock().push(e));
    let mut msgs = transcript(20, 1_000);
    let budget = approx_chars(&msgs) * 100 / 85;

    let c = compact_and_report(&mut msgs, budget, &rig.llm(), &emit).await.expect("compacted");
    let ev = events.lock();
    let got: Vec<(String, usize, usize)> = ev
        .iter()
        .filter_map(|e| match e {
            SwarmEvent::Compacted { agent, before_chars, after_chars } => Some((agent.clone(), *before_chars, *after_chars)),
            _ => None,
        })
        .collect();
    assert_eq!(got, vec![("w0".to_string(), c.before_chars, c.after_chars)]);
    assert!(got[0].2 < got[0].1);
    let v = serde_json::to_value(ev.iter().find(|e| matches!(e, SwarmEvent::Compacted { .. })).unwrap()).unwrap();
    assert_eq!(v["type"], "compacted");
    assert_eq!(v["agent"], "w0");

    // No compaction, no event.
    drop(ev);
    let mut small = transcript(2, 100);
    assert!(compact_and_report(&mut small, 1_000_000, &rig.llm(), &emit).await.is_none());
    assert_eq!(events.lock().iter().filter(|e| matches!(e, SwarmEvent::Compacted { .. })).count(), 1);
}

#[tokio::test]
async fn tool_calls_and_results_stay_paired() {
    // The last 6 messages begin with a tool result: the tail has to reach
    // back to the assistant message that made that call.
    let mut base = transcript(20, 1_000);
    base.push(Message::assistant("four at once", vec![call("w1", "read_file"), call("w2", "read_file"), call("w3", "read_file"), call("w4", "read_file")], None));
    for id in ["w1", "w2", "w3", "w4"] {
        base.push(Message::tool(id, format!("contents of {id}")));
    }
    assert!(tool_pairs_intact(&base));
    let n = base.len();
    assert_eq!(base[n - 6].role, Role::Tool, "a naive cut at 6 would orphan this result");
    let budget = approx_chars(&base) * 100 / 85;

    // With a digest.
    let rig = Rig::new(false);
    let mut msgs = base.clone();
    compact(&mut msgs, budget, &rig.llm()).await.expect("compacted");
    assert!(tool_pairs_intact(&msgs), "{:#?}", msgs.iter().map(|m| (&m.role, m.content.chars().take(30).collect::<String>())).collect::<Vec<_>>());
    assert!(is_summary(&msgs[2]));
    assert_eq!(msgs[3].role, Role::Assistant);
    assert_eq!(msgs[3].content, "step 19: reading", "the whole unit of the first kept result is kept");
    assert_eq!(msgs.len(), 3 + 8);
    for k in 1..=6 {
        assert!(same(&msgs[msgs.len() - k], &base[n - k]));
    }

    // Without one (the fallback), at budgets from generous to impossible.
    let total = approx_chars(&base);
    for budget in [total * 100 / 85, total * 100 / 95, total / 2, total / 5, 1_000] {
        let rig = Rig::new(true);
        let mut msgs = base.clone();
        compact(&mut msgs, budget, &rig.llm()).await.expect("trimmed");
        assert!(tool_pairs_intact(&msgs), "budget {budget}");
        // Every remaining tool result still answers a call of its assistant message.
        for (i, m) in msgs.iter().enumerate().filter(|(_, m)| m.role == Role::Tool) {
            let owner = msgs[..i].iter().rev().find(|x| x.role != Role::Tool).unwrap();
            assert!(owner.tool_calls.iter().any(|c| Some(&c.id) == m.tool_call_id.as_ref()), "orphan result {:?}", m.tool_call_id);
        }
    }

    // An orphan is detected.
    let mut broken = base.clone();
    broken.remove(2); // step 0's assistant message
    assert!(!tool_pairs_intact(&broken));
}

#[tokio::test]
async fn failed_summary_falls_back_to_dropping_oldest_tool_results_first() {
    let rig = Rig::new(true);
    let mut msgs = transcript(20, 1_000);
    let hints: Vec<String> = msgs.iter().filter(|m| m.role == Role::User && m.content.starts_with("hint")).map(|m| m.content.clone()).collect();
    assert_eq!(hints.len(), 6);
    let last6: Vec<Message> = msgs[msgs.len() - 6..].to_vec();
    let budget = approx_chars(&msgs) * 100 / 85;

    let c = compact(&mut msgs, budget, &rig.llm()).await.expect("trimmed");
    assert_eq!(rig.calls(), 1, "the model was asked first");
    assert!(!c.summarized);
    assert!(c.summary_error.as_deref().unwrap_or("").contains("mock model is down"), "{c:?}");
    assert!(c.dropped > 0 && c.after_chars < c.before_chars);
    assert!(c.after_chars <= budget * TRIM_TO_PERCENT / 100 + 400, "{c:?} budget {budget}");
    assert_eq!(summaries(&msgs), 0);

    // System and task stay, a note says what was dropped.
    assert_eq!(msgs[0].content, "You are a worker agent.");
    assert_eq!(msgs[1].content, TASK);
    assert!(msgs[2].content.starts_with(TRIMMED_TAG), "{}", msgs[2].content);
    // Only tool calls and their results went: every hint is still there.
    for h in &hints {
        assert!(msgs.iter().any(|m| &m.content == h), "{h} was dropped before tool results");
    }
    // The oldest went first: what is left of the steps is a suffix.
    let steps: Vec<usize> = msgs.iter().filter(|m| m.role == Role::Assistant).map(|m| m.content["step ".len()..].split(':').next().unwrap().parse().unwrap()).collect();
    assert!(!steps.is_empty() && steps[0] > 0, "{steps:?}");
    assert_eq!(steps, (steps[0]..20).collect::<Vec<_>>(), "oldest steps dropped first");
    assert!(!msgs.iter().any(|m| m.content.starts_with("result 0a")));
    for (k, m) in last6.iter().enumerate() {
        assert!(same(&msgs[msgs.len() - 6 + k], m));
    }
    assert!(tool_pairs_intact(&msgs));

    // Under heavy pressure everything old goes, the task never does.
    let rig = Rig::new(true);
    let mut msgs = transcript(20, 1_000);
    let c = compact(&mut msgs, 5_000, &rig.llm()).await.expect("trimmed");
    assert!(!c.summarized);
    assert_eq!(msgs[0].role, Role::System);
    assert_eq!(msgs[1].content, TASK);
    assert!(msgs[2].content.starts_with(TRIMMED_TAG));
    assert_eq!(msgs.len(), 3 + 6, "only system, task, the note and the last 6 are left");
    assert!(tool_pairs_intact(&msgs));

    // A digest-free drop of plain messages happens only after the tool units are gone.
    let mut only = transcript(20, 1_000);
    let before_hints = only.iter().filter(|m| m.content.starts_with("hint")).count();
    let dropped = drop_oldest(&mut only, approx_chars(&transcript(20, 1_000)) - 1);
    assert_eq!(dropped, 3, "one tool unit (assistant + 2 results) is enough");
    assert_eq!(only.iter().filter(|m| m.content.starts_with("hint")).count(), before_hints);
}
