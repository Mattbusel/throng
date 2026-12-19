//! `throng acp` end to end, driven through the client side of the
//! agent-client-protocol crate: initialize, session/new, session/prompt on a
//! fixture repository with a failing test, with a scripted model
//! (THRONG_TEST_SCRIPT), so no model is called. Also cancel, ask mode
//! (session/request_permission) and the no-model sign-in path.

use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v1::schema::{
    CancelNotification, ContentBlock, InitializeRequest, NewSessionRequest, PermissionOptionKind, PromptRequest, RequestPermissionOutcome, RequestPermissionRequest, RequestPermissionResponse,
    SelectedPermissionOutcome, SessionNotification, SessionUpdate, SetSessionModeRequest, StopReason, TextContent, ToolCallContent,
};
use agent_client_protocol::v1::ConnectionTo;
use agent_client_protocol::{AcpAgent, AcpAgentConfig, Agent, Client};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(240);

fn python() -> &'static str {
    for p in ["python", "python3"] {
        if Command::new(p).arg("--version").output().map(|o| o.status.success()).unwrap_or(false) {
            return p;
        }
    }
    panic!("these tests need python on PATH (the fixture's tests are Python unittest)");
}

/// A repository whose one test fails: add() subtracts.
fn fixture(root: &Path) {
    std::fs::write(root.join("calc.py"), "def add(a, b):\n    return a - b\n").unwrap();
    std::fs::write(root.join("test_calc.py"), "import unittest\n\nfrom calc import add\n\n\nclass AddTest(unittest.TestCase):\n    def test_add(self):\n        self.assertEqual(add(2, 3), 5)\n\n\nif __name__ == \"__main__\":\n    unittest.main()\n").unwrap();
    let check = format!("{} -m unittest -q test_calc", python());
    std::fs::write(root.join("throng.toml"), format!("[check.test]\nrun = \"{check}\"\ninputs = [\"calc.py\", \"test_calc.py\"]\n")).unwrap();
    let _ = Command::new("git").args(["init", "-q"]).current_dir(root).status();
}

/// The fixture's own tests, run directly: true when they pass. `-B`: no
/// `__pycache__` in the repository. Bytecode compiled from the original
/// calc.py would be snapshotted into throng's build slots, and when the fix
/// lands within the same second at the same size Python trusts that stale
/// bytecode and the check grades the old code (a flaky test).
fn tests_pass(root: &Path) -> bool {
    Command::new(python()).args(["-B", "-m", "unittest", "-q", "test_calc"]).current_dir(root).output().map(|o| o.status.success()).unwrap()
}

struct Env {
    _tmp: tempfile::TempDir,
    repo: PathBuf,
    home: PathBuf,
}

fn env() -> Env {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join("config.toml"), "").unwrap();
    fixture(&repo);
    Env { _tmp: tmp, repo, home }
}

/// `throng acp` with a scripted model and an isolated home.
fn agent(e: &Env, script: serde_json::Value, extra: &[&str]) -> AcpAgent {
    let path = e.home.join("script.json");
    std::fs::write(&path, script.to_string()).unwrap();
    let mut args: Vec<String> = vec!["--data-dir".into(), e.home.join("data").display().to_string(), "acp".into()];
    args.extend(extra.iter().map(|s| s.to_string()));
    let mut cfg = AcpAgentConfig::new(env!("CARGO_BIN_EXE_throng"))
        .args(args)
        .env("THRONG_HOME", e.home.display().to_string())
        .env("THRONG_CONFIG", e.home.join("config.toml").display().to_string())
        .env("THRONG_TEST_SCRIPT", path.display().to_string())
        .env("RUST_LOG", "warn");
    // No real model may be found or called: hide keys and Claude Code from the agent.
    for k in ["ANTHROPIC_API_KEY", "OPENAI_API_KEY", "GEMINI_API_KEY", "GOOGLE_API_KEY", "OPENROUTER_API_KEY", "DEEPSEEK_API_KEY", "CLAUDE_CODE_OAUTH_TOKEN"] {
        cfg = cfg.env(k, "");
    }
    cfg = cfg.env("THRONG_CLAUDE", e.home.join("no-claude").display().to_string()).env("THRONG_CODEX", e.home.join("no-codex").display().to_string()).env("OLLAMA_HOST", "127.0.0.1:9");
    AcpAgent::new(cfg)
}

fn fix_script(kind: &str) -> serde_json::Value {
    json!({"kind": kind, "scripts": [{"match": "You are throng", "replies": [
        {"text": "Reading the code first.", "calls": [{"name": "read_file", "args": {"path": "calc.py"}}]},
        {"text": "", "calls": [{"name": "edit_file", "args": {"path": "calc.py", "old": "return a - b", "new": "return a + b"}}]},
        {"text": "", "calls": [{"name": "check", "args": {}}]},
        {"text": "Fixed add() in calc.py: it subtracted. check: pass"}
    ]}]})
}

fn text_of(updates: &[SessionUpdate]) -> String {
    updates
        .iter()
        .filter_map(|u| match u {
            SessionUpdate::AgentMessageChunk(c) => match &c.content {
                ContentBlock::Text(t) => Some(t.text.clone()),
                _ => None,
            },
            _ => None,
        })
        .collect()
}

type Updates = Arc<Mutex<Vec<SessionUpdate>>>;
type Asks = Arc<Mutex<Vec<RequestPermissionRequest>>>;

/// A client that records updates and permission requests; `answer` picks the option id.
async fn run_client<F, Fut>(agent: AcpAgent, answer: fn(&RequestPermissionRequest) -> Option<String>, body: F) -> (Updates, Asks)
where
    F: FnOnce(ConnectionTo<Agent>, Updates) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = Result<(), agent_client_protocol::Error>> + Send,
{
    let updates: Updates = Default::default();
    let asks: Asks = Default::default();
    let (u1, u2, a1) = (updates.clone(), updates.clone(), asks.clone());
    let client = Client
        .v1()
        .on_receive_notification(
            async move |n: SessionNotification, _cx| {
                u1.lock().unwrap().push(n.update);
                Ok(())
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .on_receive_request(
            async move |req: RequestPermissionRequest, responder, _cx| {
                let choice = answer(&req);
                a1.lock().unwrap().push(req);
                let outcome = match choice {
                    Some(id) => RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(id)),
                    None => RequestPermissionOutcome::Cancelled,
                };
                responder.respond(RequestPermissionResponse::new(outcome))
            },
            agent_client_protocol::on_receive_request!(),
        )
        .connect_with(agent, async move |cx: ConnectionTo<Agent>| body(cx, u2).await);
    tokio::time::timeout(TIMEOUT, client).await.expect("the ACP exchange timed out").expect("the ACP connection failed");
    (updates, asks)
}

fn prompt(sid: &agent_client_protocol::v1::schema::SessionId, text: &str) -> PromptRequest {
    PromptRequest::new(sid.clone(), vec![ContentBlock::Text(TextContent::new(text))])
}

/// ACP: a toolCallId is unique within the session, and every update names an announced call.
fn ids_are_unique(updates: &[SessionUpdate]) -> usize {
    let mut announced: Vec<String> = Vec::new();
    for u in updates {
        match u {
            SessionUpdate::ToolCall(t) => {
                let id = t.tool_call_id.0.to_string();
                assert!(!announced.contains(&id), "tool call id {id} announced twice: {updates:?}");
                announced.push(id);
            }
            SessionUpdate::ToolCallUpdate(t) => assert!(announced.contains(&t.tool_call_id.0.to_string()), "update for an unannounced call {:?}", t.tool_call_id),
            _ => {}
        }
    }
    announced.len()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tool_call_ids_stay_unique_across_turns() {
    // A model that writes its calls as text gets session ids t10, t11, ... in
    // every turn (the Ollama lane numbers each reply's calls from 1): two turns
    // in one editor thread must still announce distinct tool calls.
    let e = env();
    let script = json!({"kind": "mock-acp-turns", "scripts": [{"match": "You are throng", "replies": [
        {"text": "Reading.\n<tool name=\"read_file\">{\"path\": \"calc.py\"}</tool>"},
        {"text": "calc.py subtracts."},
        {"text": "Reading the test.\n<tool name=\"read_file\">{\"path\": \"test_calc.py\"}</tool>"},
        {"text": "The test expects 5."}
    ]}]});
    let repo = e.repo.clone();
    let stops: Arc<Mutex<Vec<StopReason>>> = Default::default();
    let s2 = stops.clone();
    let (updates, _asks) = run_client(
        agent(&e, script, &["--model", "mock-acp-turns/test"]),
        |_| None,
        async move |cx, _u| {
            cx.send_request(InitializeRequest::new(ProtocolVersion::V1)).block_task().await?;
            let new = cx.send_request(NewSessionRequest::new(repo)).block_task().await?;
            for goal in ["what does calc.py do?", "and the test?"] {
                let r = cx.send_request(prompt(&new.session_id, goal)).block_task().await?;
                s2.lock().unwrap().push(r.stop_reason);
            }
            Ok(())
        },
    )
    .await;
    assert_eq!(*stops.lock().unwrap(), vec![StopReason::EndTurn, StopReason::EndTurn]);
    let updates = updates.lock().unwrap().clone();
    assert_eq!(ids_are_unique(&updates), 2, "one read_file call per turn: {updates:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn prompt_fixes_a_failing_test_and_streams_tool_calls() {
    let e = env();
    assert!(!tests_pass(&e.repo), "the fixture must start with a failing test");
    let repo = e.repo.clone();
    let result: Arc<Mutex<Option<serde_json::Value>>> = Default::default();
    let r2 = result.clone();
    let (updates, asks) = run_client(
        agent(&e, fix_script("mock-acp-fix"), &["--model", "mock-acp-fix/test"]),
        |_| Some("y".into()),
        async move |cx, _u| {
            let init = cx.send_request(InitializeRequest::new(ProtocolVersion::V1)).block_task().await?;
            let init = serde_json::to_value(&init).unwrap();
            let new = cx.send_request(NewSessionRequest::new(repo.clone())).block_task().await?;
            let new_v = serde_json::to_value(&new).unwrap();
            let resp = cx.send_request(prompt(&new.session_id, "make the failing test pass")).block_task().await?;
            *r2.lock().unwrap() = Some(json!({"init": init, "new": new_v, "resp": serde_json::to_value(&resp).unwrap()}));
            Ok(())
        },
    )
    .await;
    let r = result.lock().unwrap().clone().expect("the exchange finished");
    // initialize: identity, and a terminal sign-in method (the ACP registry requires agent or terminal).
    assert_eq!(r["init"]["agentInfo"]["name"], "throng");
    let auth = r["init"]["authMethods"].as_array().unwrap();
    assert!(auth.iter().any(|m| m["type"] == "terminal" && m["id"] == "throng-setup"), "{auth:?}");
    // session/new: verified mode by default.
    assert_eq!(r["new"]["modes"]["currentModeId"], "verified", "{}", r["new"]);
    // session/prompt: stop reason and a plain outcome.
    assert_eq!(r["resp"]["stopReason"], "end_turn", "{}", r["resp"]);
    assert_eq!(r["resp"]["_meta"]["throng"]["outcome"], "verified", "{}", r["resp"]);
    assert_eq!(r["resp"]["_meta"]["throng"]["applied"], json!(["calc.py"]));
    let updates = updates.lock().unwrap().clone();
    let calls = updates.iter().filter(|u| matches!(u, SessionUpdate::ToolCall(_))).count();
    assert!(calls >= 3, "expected tool_call updates for read, edit and check: {updates:?}");
    ids_are_unique(&updates);
    let diff = updates.iter().find_map(|u| match u {
        SessionUpdate::ToolCallUpdate(t) => t.fields.content.as_ref().and_then(|c| {
            c.iter().find_map(|x| match x {
                ToolCallContent::Diff(d) => Some(d.clone()),
                _ => None,
            })
        }),
        _ => None,
    });
    let diff = diff.expect("the edit's tool_call_update carries a diff");
    assert!(diff.path.ends_with("calc.py") && diff.path.is_absolute(), "{:?}", diff.path);
    assert!(diff.old_text.as_deref().unwrap_or("").contains("return a - b"), "{diff:?}");
    assert!(diff.new_text.contains("return a + b"), "{diff:?}");
    let text = text_of(&updates);
    assert!(text.contains("Reading the code first."), "{text}");
    assert!(text.contains("throng: verified. Applied calc.py."), "{text}");
    assert!(asks.lock().unwrap().is_empty(), "verified mode asks nothing here");
    // The fix is on disk and the fixture's tests pass.
    assert!(tests_pass(&e.repo), "the fixture's tests must pass after the turn");
}

/// Prompt, then cancel after `after`; returns the stop reason and how long the turn took.
async fn prompt_then_cancel(e: &Env, after: Duration) -> (Option<StopReason>, Duration) {
    // The model takes a minute to answer: only a cancel ends the turn quickly.
    let script = json!({"kind": "mock-acp-slow", "delay_ms": 60000, "scripts": [{"match": "", "replies": [{"text": "too late"}]}]});
    let repo = e.repo.clone();
    let stop: Arc<Mutex<Option<StopReason>>> = Default::default();
    let s2 = stop.clone();
    let started = std::time::Instant::now();
    run_client(
        agent(e, script, &["--model", "mock-acp-slow/test"]),
        |_| None,
        async move |cx, _u| {
            cx.send_request(InitializeRequest::new(ProtocolVersion::V1)).block_task().await?;
            let new = cx.send_request(NewSessionRequest::new(repo)).block_task().await?;
            let sid = new.session_id.clone();
            let turn = cx.send_request(prompt(&sid, "make the failing test pass")).block_task();
            let cancel = async {
                tokio::time::sleep(after).await;
                cx.send_notification(CancelNotification::new(sid.clone()))
            };
            let (resp, sent) = tokio::join!(turn, cancel);
            sent?;
            *s2.lock().unwrap() = Some(resp?.stop_reason);
            Ok(())
        },
    )
    .await;
    let s = *stop.lock().unwrap();
    (s, started.elapsed())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancel_right_after_the_prompt_still_stops_it() {
    // The cancel reaches throng before the turn has started its model call.
    let e = env();
    let (stop, took) = prompt_then_cancel(&e, Duration::ZERO).await;
    assert_eq!(stop, Some(StopReason::Cancelled));
    assert!(took < Duration::from_secs(50), "the cancel was lost: {took:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancel_stops_the_turn() {
    let e = env();
    let (stop, took) = prompt_then_cancel(&e, Duration::from_millis(1500)).await;
    assert_eq!(stop, Some(StopReason::Cancelled));
    assert!(took < Duration::from_secs(50), "cancel must not wait for the model: {took:?}");
    assert!(!tests_pass(&e.repo), "a cancelled turn changes nothing");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ask_mode_requests_permission() {
    let e = env();
    let script = json!({"kind": "mock-acp-ask", "scripts": [{"match": "You are throng", "replies": [
        {"text": "", "calls": [{"name": "run", "args": {"command": "echo hi > out.txt"}}]},
        {"text": "", "calls": [{"name": "edit_file", "args": {"path": "calc.py", "old": "return a - b", "new": "return a + b"}}]},
        {"text": "Fixed add()."}
    ]}]});
    let repo = e.repo.clone();
    let meta: Arc<Mutex<Option<serde_json::Value>>> = Default::default();
    let m2 = meta.clone();
    // Deny the shell command, approve applying the verified edit.
    let answer = |r: &RequestPermissionRequest| -> Option<String> {
        let title = r.tool_call.fields.title.clone().unwrap_or_default();
        Some(if title.starts_with("run:") { "n".into() } else { "apply".into() })
    };
    let (_updates, asks) = run_client(agent(&e, script, &["--model", "mock-acp-ask/test"]), answer, async move |cx, _u| {
        cx.send_request(InitializeRequest::new(ProtocolVersion::V1)).block_task().await?;
        let new = cx.send_request(NewSessionRequest::new(repo)).block_task().await?;
        cx.send_request(SetSessionModeRequest::new(new.session_id.clone(), "ask")).block_task().await?;
        let resp = cx.send_request(prompt(&new.session_id, "make the failing test pass")).block_task().await?;
        *m2.lock().unwrap() = Some(serde_json::to_value(&resp).unwrap());
        Ok(())
    })
    .await;
    let asks = asks.lock().unwrap().clone();
    assert_eq!(asks.len(), 2, "one prompt for the command, one to apply: {asks:?}");
    let run = &asks[0];
    assert!(run.tool_call.fields.title.as_deref().unwrap_or("").starts_with("run: echo hi > out.txt"), "{run:?}");
    assert!(run.options.iter().any(|o| o.kind == PermissionOptionKind::AllowOnce) && run.options.iter().any(|o| o.kind == PermissionOptionKind::RejectOnce));
    // Ask mode applies nothing itself: the passing change waits for the user's choice.
    assert!(asks[1].tool_call.fields.title.as_deref().unwrap_or("").contains("(checks pass): calc.py"), "{:?}", asks[1]);
    let resp = meta.lock().unwrap().clone().unwrap();
    // Applied by the user's choice, with its checks passing: verified.
    assert_eq!(resp["_meta"]["throng"]["outcome"], "verified", "{resp}");
    assert_eq!(resp["_meta"]["throng"]["verdict"]["outcome"], "verified_change", "{resp}");
    assert_eq!(resp["_meta"]["throng"]["applied"], json!(["calc.py"]), "{resp}");
    assert!(!e.repo.join("out.txt").exists(), "the denied command did not run");
    assert!(tests_pass(&e.repo));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_model_points_at_doctor() {
    let e = env();
    // No --model, no keys, no Claude Code, no Ollama: initialize still offers the
    // terminal sign-in, and session/new asks for it.
    let repo = e.repo.clone();
    let out: Arc<Mutex<Option<(serde_json::Value, String)>>> = Default::default();
    let o2 = out.clone();
    run_client(
        agent(&e, json!({"kind": "mock-acp-none", "scripts": []}), &[]),
        |_| None,
        async move |cx, _u| {
            let init = cx.send_request(InitializeRequest::new(ProtocolVersion::V1)).block_task().await?;
            let err = match cx.send_request(NewSessionRequest::new(repo)).block_task().await {
                Ok(_) => "session/new succeeded".to_string(),
                Err(e) => format!("{} {:?}", i32::from(e.code), e.data),
            };
            *o2.lock().unwrap() = Some((serde_json::to_value(&init).unwrap(), err));
            Ok(())
        },
    )
    .await;
    let (init, err) = out.lock().unwrap().clone().unwrap();
    let m = &init["authMethods"][0];
    assert_eq!(m["type"], "terminal");
    assert!(m["description"].as_str().unwrap().contains("throng doctor"), "{m}");
    assert_eq!(init["_meta"]["throng"]["model_ready"], false);
    assert!(err.starts_with("-32000"), "auth_required expected: {err}");
    assert!(err.contains("throng doctor"), "{err}");
}
