//! End to end: a scripted provider drives a session (lead loop, tools,
//! swarm, compaction, budget, persistence, permissions) against the real
//! verification engine on a tiny project whose check is a shell command.

use serde_json::json;
use std::path::Path;
use std::sync::Arc;
use throng_engine::{Engine, EngineConfig};
use throng_harness::llm::sched::LlmScheduler;
use throng_harness::session::config::Config;
use throng_harness::session::mock::{call, calls, reply, Scripted};
use throng_harness::session::{Mode, Session, SessionEvent, SessionOptions};

const LEAD: &str = "You are throng";

fn write(root: &Path, rel: &str, s: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, s).unwrap();
}

/// A project whose check passes once value.txt says "fixed".
fn project(root: &Path) {
    write(root, "value.txt", "broken\n");
    write(root, "notes.md", "# notes\nsome notes about the value\n");
    let check = if cfg!(windows) { "findstr /C:fixed value.txt" } else { "grep -q fixed value.txt" };
    write(root, "throng.toml", &format!("[check.test]\nrun = \"{check}\"\ninputs = [\"value.txt\"]\n"));
}

struct Env {
    repo: tempfile::TempDir,
    data: tempfile::TempDir,
    engine: Engine,
    sched: Arc<LlmScheduler>,
}

fn env() -> Env {
    let repo = tempfile::tempdir().unwrap();
    project(repo.path());
    let data = tempfile::tempdir().unwrap();
    let mut cfg = EngineConfig::default_in(data.path().to_path_buf());
    cfg.slots_per_project = 2;
    let engine = Engine::new(cfg);
    Env { repo, data, engine, sched: Arc::new(LlmScheduler::new()) }
}

fn opts(e: &Env, kind: &str, mode: Mode, extra: &str) -> SessionOptions {
    let config = Config::parse(&format!("[models]\nlead = \"{kind}/lead-model\"\nworker = \"{kind}/worker-model\"\n{extra}")).unwrap();
    SessionOptions {
        repo: e.repo.path().to_path_buf(),
        data_dir: e.data.path().to_path_buf(),
        config,
        mode: Some(mode),
        model: None,
        resume: None,
        interactive: false,
        auto_approve: false,
        budget_usd: None,
    }
}

fn collect(s: &Session) -> Arc<parking_lot::Mutex<Vec<SessionEvent>>> {
    let out = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let mut rx = s.subscribe();
    let o = out.clone();
    tokio::spawn(async move {
        while let Ok(e) = rx.recv().await {
            o.lock().push(e);
        }
    });
    out
}

fn disk(e: &Env, rel: &str) -> String {
    std::fs::read_to_string(e.repo.path().join(rel)).unwrap().replace("\r\n", "\n")
}

fn ws_text(s: &Session, rel: &str) -> String {
    String::from_utf8(s.workspace().read(rel).unwrap()).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn solo_edit_is_verified_and_applied() {
    let e = env();
    let m = Scripted::register("mock-solo");
    m.script(
        LEAD,
        vec![
            call("read_file", json!({"path": "value.txt"})),
            call("edit_file", json!({"path": "value.txt", "old": "broken", "new": "fixed"})),
            call("check", json!({})),
            reply("Fixed `value.txt`. check: pass"),
        ],
    );
    let s = Session::open(opts(&e, "mock-solo", Mode::Verified, ""), e.engine.clone(), e.sched.clone()).await.unwrap();
    let ev = collect(&s);
    let out = s.send("make the check pass").await.unwrap();
    assert_eq!(out.verified, Some(true), "{out:?}");
    assert_eq!(out.applied, vec!["value.txt".to_string()]);
    assert!(out.pending.is_empty());
    assert_eq!(disk(&e, "value.txt"), "fixed\n");
    assert!(out.text.contains("Fixed"));
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    let ev = ev.lock();
    assert!(ev.iter().any(|x| matches!(x, SessionEvent::Diff { path, added: 1, removed: 1, .. } if path == "value.txt")));
    assert!(ev.iter().any(|x| matches!(x, SessionEvent::Check { check, source } if check.ok && source == "lead")));
    assert!(ev.iter().any(|x| matches!(x, SessionEvent::Applied { files } if files.len() == 1)));
    assert!(ev.iter().any(|x| matches!(x, SessionEvent::Message { phase, .. } if phase == "delta")));
    // Undo puts the file back.
    let undone = s.undo().await.unwrap();
    assert_eq!(undone, vec!["value.txt".to_string()]);
    assert_eq!(disk(&e, "value.txt"), "broken\n");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn failed_final_check_feeds_back_and_is_not_verified() {
    let e = env();
    let m = Scripted::register("mock-fail");
    m.script(
        LEAD,
        vec![
            call("edit_file", json!({"path": "value.txt", "old": "broken", "new": "still wrong"})),
            reply("Done."),
            // after the engine's feedback
            reply("I could not make it pass."),
            reply("Still failing."),
        ],
    );
    let s = Session::open(opts(&e, "mock-fail", Mode::Verified, "[session]\nfix_rounds = 1\n"), e.engine.clone(), e.sched.clone()).await.unwrap();
    let out = s.send("fix it").await.unwrap();
    assert_eq!(out.verified, Some(false));
    assert!(out.applied.is_empty(), "unverified work is never applied");
    assert_eq!(disk(&e, "value.txt"), "broken\n");
    assert_eq!(out.pending, vec!["value.txt".to_string()]);
    let reqs = m.requests.lock();
    assert!(reqs.iter().any(|r| r.messages.iter().any(|m| m.content.contains("verification engine ran") && m.content.contains("FAILED"))));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn swarm_tool_merges_verified_diff_into_session_workspace() {
    let e = env();
    let m = Scripted::register("mock-swarm");
    m.script(LEAD, vec![call("swarm", json!({"goal": "change broken to fixed in value.txt", "pattern": "fanout", "agents": 1})), reply("The swarm fixed it.")]);
    m.script("agent w-0", vec![call("edit_file", json!({"path": "value.txt", "old": "broken", "new": "fixed"})), call("finish", json!({"summary": "fixed value.txt"}))]);
    let s = Session::open(opts(&e, "mock-swarm", Mode::Ask, ""), e.engine.clone(), e.sched.clone()).await.unwrap();
    let ev = collect(&s);
    let out = s.send("use a swarm").await.unwrap();
    assert_eq!(ws_text(&s, "value.txt"), "fixed\n", "{out:?}");
    assert_eq!(disk(&e, "value.txt"), "broken\n", "ask mode does not touch the repo");
    assert_eq!(out.pending, vec!["value.txt".to_string()]);
    // Ask mode applies nothing, so its passing change is pending, not a verified change.
    assert_eq!(out.verified, Some(false));
    assert_eq!(out.verdict.as_ref().and_then(|v| v.note.as_deref()), Some(throng_harness::session::verdict::NOTE_ASK_PENDING), "{out:?}");
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    let ev = ev.lock();
    assert!(ev.iter().any(|x| matches!(x, SessionEvent::Swarm { event: throng_harness::events::SwarmEvent::SwarmDone { status, .. }, .. } if status == "verified")));
    assert!(ev.iter().any(|x| matches!(x, SessionEvent::Diff { source, .. } if source.starts_with("swarm"))));
    // The lead saw the swarm's report.
    let reqs = m.requests.lock();
    let last_lead = reqs.iter().filter(|r| r.messages[0].content.contains(LEAD)).last().unwrap();
    assert!(last_lead.messages.iter().any(|m| m.content.contains("merged into your workspace")));
    drop(reqs);
    // And applying writes it.
    let files = s.apply().await.unwrap();
    assert_eq!(files, vec!["value.txt".to_string()]);
    assert_eq!(disk(&e, "value.txt"), "fixed\n");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn compaction_keeps_todos_and_files() {
    let e = env();
    let m = Scripted::register("mock-compact");
    m.prompt_tokens.store(3500, std::sync::atomic::Ordering::Relaxed);
    m.script(
        LEAD,
        vec![
            call("todo", json!({"items": [{"text": "Fix value.txt", "status": "in_progress"}, {"text": "Update notes.md", "status": "pending"}]})),
            call("read_file", json!({"path": "value.txt"})),
            call("edit_file", json!({"path": "value.txt", "old": "broken", "new": "fixed"})),
            call("read_file", json!({"path": "notes.md"})),
            call("read_file", json!({"path": "throng.toml"})),
            reply("Done for now."),
        ],
    );
    m.script("compress a coding session", vec![reply("## Goal\nMake the check pass.\n## Files\n- `value.txt`: edited broken -> fixed")]);
    let s = Session::open(opts(&e, "mock-compact", Mode::Ask, "[providers.mock-compact]\nnum_ctx = 4000\n"), e.engine.clone(), e.sched.clone()).await.unwrap();
    let out = s.send("fix value.txt and keep notes").await.unwrap();
    let msgs = s.messages();
    assert!(msgs[0].content.contains("[throng: summary"), "{:?}", msgs[0].content);
    assert!(msgs[0].content.contains("Fix value.txt") && msgs[0].content.contains("Update notes.md"), "todos survive: {}", msgs[0].content);
    assert!(msgs[0].content.contains("value.txt"), "files survive");
    assert!(msgs.len() <= 10, "older turns were replaced: {}", msgs.len());
    assert_eq!(out.pending, vec!["value.txt".to_string()]);
    // No orphan tool results: every call keeps its result.
    assert!(throng_harness::compact::tool_pairs_intact(&msgs));
    // The compacted session resumes to the same conversation.
    let id = s.id().to_string();
    drop(s);
    let mut o = opts(&e, "mock-compact", Mode::Ask, "[providers.mock-compact]\nnum_ctx = 4000\n");
    o.resume = Some(id);
    let r = Session::open(o, e.engine.clone(), e.sched.clone()).await.unwrap();
    assert_eq!(r.messages().len(), msgs.len());
    assert_eq!(r.messages()[0].content, msgs[0].content);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn budget_stops_the_turn() {
    let e = env();
    let m = Scripted::register("mock-budget");
    m.prompt_tokens.store(1000, std::sync::atomic::Ordering::Relaxed);
    m.script(LEAD, (0..10).map(|_| call("read_file", json!({"path": "notes.md"}))).collect());
    let mut o = opts(&e, "mock-budget", Mode::Ask, "[providers.mock-budget]\nprice_in = 1000.0\nprice_out = 1000.0\n");
    o.budget_usd = Some(2.0);
    let s = Session::open(o, e.engine.clone(), e.sched.clone()).await.unwrap();
    let out = s.send("read forever").await.unwrap();
    assert_eq!(out.stopped.as_deref(), Some("budget"));
    // $1.05 per call: two calls reach $2.
    assert_eq!(out.steps, 2, "{out:?}");
    assert!(s.ledger().usd() >= 2.0);
    assert_eq!(m.remaining(LEAD), 8);
    assert!(s.cost_report().contains("budget"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn session_resumes_from_disk() {
    let e = env();
    let m = Scripted::register("mock-resume");
    m.script(
        LEAD,
        vec![
            calls("Planning.", vec![("todo", json!({"items": [{"text": "Fix value", "status": "done"}]})), ("edit_file", json!({"path": "value.txt", "old": "broken", "new": "fixed"}))]),
            reply("Edited."),
        ],
    );
    let s = Session::open(opts(&e, "mock-resume", Mode::Ask, ""), e.engine.clone(), e.sched.clone()).await.unwrap();
    s.set_budget(Some(5.0));
    s.send("fix value.txt").await.unwrap();
    let (id, n, cost) = (s.id().to_string(), s.messages().len(), s.ledger());
    drop(s);
    let list = Session::list(e.data.path(), Some(e.repo.path()));
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].title, "fix value.txt");
    let mut o = opts(&e, "mock-resume", Mode::Ask, "");
    o.resume = Some(String::new()); // latest on this repo
    let r = Session::open(o, e.engine.clone(), e.sched.clone()).await.unwrap();
    assert_eq!(r.id(), id);
    assert_eq!(r.messages().len(), n);
    assert_eq!(r.todos()[0].text, "Fix value");
    assert_eq!(r.pending(), vec!["value.txt".to_string()]);
    assert_eq!(ws_text(&r, "value.txt"), "fixed\n");
    assert_eq!(r.ledger().total.calls, cost.total.calls);
    assert_eq!(r.budget(), Some(5.0));
    // Rewind to the first turn drops the conversation.
    let turns = r.turns();
    assert_eq!(turns.len(), 1);
    r.rewind(turns[0].0).unwrap();
    assert!(r.messages().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ask_mode_permission_denial_blocks_the_command() {
    let e = env();
    let m = Scripted::register("mock-perm");
    m.script(LEAD, vec![call("run", json!({"command": "python cleanup.py --all"})), call("run", json!({"command": "git status"})), reply("ok")]);
    let mut o = opts(&e, "mock-perm", Mode::Ask, "");
    o.interactive = true;
    let s = Session::open(o, e.engine.clone(), e.sched.clone()).await.unwrap();
    let mut rx = s.subscribe();
    let s2 = s.clone();
    let asked = Arc::new(parking_lot::Mutex::new(Vec::<String>::new()));
    let a2 = asked.clone();
    tokio::spawn(async move {
        while let Ok(ev) = rx.recv().await {
            if let SessionEvent::Permission { id, detail, .. } = ev {
                a2.lock().push(detail);
                s2.answer(&id, "n");
            }
        }
    });
    let ev = collect(&s);
    s.send("clean up").await.unwrap();
    assert_eq!(*asked.lock(), vec!["python cleanup.py --all".to_string()], "only the unsafe command asks");
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    let ev = ev.lock();
    let denied = ev.iter().find_map(|x| match x {
        SessionEvent::Tool { phase, name, ok, output, .. } if phase == "end" && name == "run" => Some((*ok, output.clone())),
        _ => None,
    });
    let (ok, output) = denied.unwrap();
    assert_eq!(ok, Some(false));
    assert!(output.contains("declined"), "{output}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn plan_mode_is_read_only_and_text_protocol_works() {
    let e = env();
    let m = Scripted::register("mock-plan");
    m.script(
        LEAD,
        vec![
            reply("Let me look.\n<tool name=\"read_file\">{\"path\": \"value.txt\"}</tool>"),
            reply("<tool name=\"edit_file\">{\"path\": \"value.txt\", \"old\": \"broken\", \"new\": \"fixed\"}</tool>"),
            reply("Plan:\n1. Change `broken` to `fixed` in value.txt.\n2. Run check."),
        ],
    );
    let s = Session::open(opts(&e, "mock-plan", Mode::Plan, "[providers.mock-plan]\nnative_tools = false\n"), e.engine.clone(), e.sched.clone()).await.unwrap();
    let out = s.send("how would you fix it?").await.unwrap();
    assert!(s.pending().is_empty(), "plan mode made no edit");
    assert!(out.text.starts_with("Plan:"));
    let reqs = m.requests.lock();
    assert!(!reqs[0].native_tools && reqs[0].messages[0].content.contains("<tool name="), "text protocol in the system prompt");
    assert!(!reqs[0].messages[0].content.contains("- edit_file("), "plan mode hides write tools");
    assert!(reqs[2].messages.iter().any(|m| m.content.contains("Plan mode is read-only")));
    // The visible reply never shows tool blocks.
    let msgs = s.messages();
    assert!(msgs.iter().any(|m| m.content.contains("<tool name=\"read_file\">")), "raw kept for the model");
    assert!(!out.text.contains("<tool"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn crlf_files_keep_their_line_endings() {
    let e = env();
    write(e.repo.path(), "value.txt", "first\r\nbroken\r\nlast\r\n");
    let m = Scripted::register("mock-crlf");
    m.script(LEAD, vec![call("edit_file", json!({"path": "value.txt", "old": "broken\nlast", "new": "fixed\nlast"})), reply("done")]);
    let s = Session::open(opts(&e, "mock-crlf", Mode::Verified, ""), e.engine.clone(), e.sched.clone()).await.unwrap();
    let ev = collect(&s);
    let out = s.send("fix").await.unwrap();
    assert_eq!(out.verified, Some(true), "{out:?}");
    assert_eq!(std::fs::read_to_string(e.repo.path().join("value.txt")).unwrap(), "first\r\nfixed\r\nlast\r\n");
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert!(ev.lock().iter().any(|x| matches!(x, SessionEvent::Diff { added: 1, removed: 1, .. })), "only the edited line changes");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn interrupt_stops_the_turn_and_keeps_pairs() {
    let e = env();
    let m = Scripted::register("mock-esc");
    m.delay_ms.store(300, std::sync::atomic::Ordering::Relaxed);
    m.script(LEAD, (0..20).map(|_| call("read_file", json!({"path": "notes.md"}))).collect());
    let s = Session::open(opts(&e, "mock-esc", Mode::Ask, ""), e.engine.clone(), e.sched.clone()).await.unwrap();
    let s2 = s.clone();
    let h = tokio::spawn(async move { s2.send("read forever").await });
    tokio::time::sleep(std::time::Duration::from_millis(800)).await;
    assert!(s.is_running());
    s.interrupt();
    let out = tokio::time::timeout(std::time::Duration::from_secs(5), h).await.expect("stops promptly").unwrap().unwrap();
    assert_eq!(out.stopped.as_deref(), Some("interrupted"));
    assert!(out.steps < 5, "{out:?}");
    assert!(!s.is_running());
    // The next turn starts cleanly and every tool result still has its call.
    m.delay_ms.store(0, std::sync::atomic::Ordering::Relaxed);
    assert!(throng_harness::compact::tool_pairs_intact(&s.messages()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ask_user_waits_for_the_answer() {
    let e = env();
    let m = Scripted::register("mock-ask");
    m.script(LEAD, vec![call("ask_user", json!({"question": "Which value?", "options": ["fixed", "broken"]})), reply("Going with your answer.")]);
    let mut o = opts(&e, "mock-ask", Mode::Ask, "");
    o.interactive = true;
    let s = Session::open(o, e.engine.clone(), e.sched.clone()).await.unwrap();
    let mut rx = s.subscribe();
    let s2 = s.clone();
    tokio::spawn(async move {
        while let Ok(ev) = rx.recv().await {
            if let SessionEvent::Question { id, options, .. } = ev {
                s2.answer(&id, &options[0]);
            }
        }
    });
    s.send("pick one").await.unwrap();
    let reqs = m.requests.lock();
    assert!(reqs[1].messages.iter().any(|x| x.content.contains("The user answered: fixed")));
}

/// A repository with no check profile: the lead is told that its own passing
/// test runs are what verifies the change (they are replayed at hand-back).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_lead_learns_its_test_runs_verify_a_repo_without_a_check() {
    let e = env();
    std::fs::remove_file(e.repo.path().join("throng.toml")).unwrap();
    let m = Scripted::register("mock-noprofile");
    m.script(LEAD, vec![reply("Nothing to do.")]);
    let s = Session::open(opts(&e, "mock-noprofile", Mode::Ask, ""), e.engine.clone(), e.sched.clone()).await.unwrap();
    s.send("what does value.txt hold?").await.unwrap();
    let system = m.requests.lock()[0].messages[0].content.clone();
    assert!(system.contains(&format!("Check profiles: {}", throng_harness::session::context::NO_CHECK_PROFILES)), "{system}");

    let e = env();
    let m = Scripted::register("mock-withprofile");
    m.script(LEAD, vec![reply("Nothing to do.")]);
    let s = Session::open(opts(&e, "mock-withprofile", Mode::Ask, ""), e.engine.clone(), e.sched.clone()).await.unwrap();
    s.send("what does value.txt hold?").await.unwrap();
    let system = m.requests.lock()[0].messages[0].content.clone();
    assert!(system.contains("Check profiles: test (default test)"), "{system}");
}

/// A Django-style repository whose suite is too large to be the routine check
/// (v1 dev task django-12209): the lead's prompt names the runner, says every
/// tool block runs for real and that it can run commands. A change that ends
/// a turn with no test run gets one round that names the runner as a `run`
/// call it can write, and that round does not use up a fix round: the
/// failing test the lead then runs still gets the replayed failure back. The
/// change is not verified, it breaks the agent's own test run (which passes
/// on the untouched code), so apply policy `best` does not write it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_large_suite_names_its_runner_and_the_no_test_round_keeps_the_fix_rounds() {
    let have_python = std::process::Command::new("python").arg("--version").output().map(|o| o.status.success()).unwrap_or(false);
    if !have_python {
        assert!(std::env::var_os("CI").is_none(), "CI must have python");
        return;
    }
    let e = env();
    let r = e.repo.path();
    std::fs::remove_file(r.join("throng.toml")).unwrap();
    write(r, "setup.py", "from setuptools import setup\n");
    write(r, "tests/test_sqlite.py", "DATABASES = {}\n");
    // A runner that runs one test: value.txt must not say "broken twice".
    write(
        r,
        "tests/runtests.py",
        "import sys\nok = 'broken twice' not in open('value.txt').read()\nprint('.' if ok else 'F')\nprint('-' * 70)\nprint('Ran 1 test in 0.001s')\nprint()\nprint('OK' if ok else 'FAILED (failures=1)')\nsys.exit(0 if ok else 1)\n",
    );
    for i in 0..55 {
        write(r, &format!("tests/app{i}/test_models.py"), "import unittest\n");
    }
    let m = Scripted::register("mock-large-suite");
    m.text_tools.store(true, std::sync::atomic::Ordering::Relaxed);
    let edit = |new: &str| calls("", vec![("edit_file", json!({"path": "value.txt", "old": "broken", "new": new}))]);
    m.script(
        LEAD,
        vec![
            edit("broken twice"),
            reply("Done, I changed value.txt.\n\nDONE"),
            call("run", json!({"command": "python tests/runtests.py app0"})),
            reply("The test fails.\n\nNOT DONE"),
            reply("Still failing.\n\nNOT DONE"),
        ],
    );
    let s = Session::open(opts(&e, "mock-large-suite", Mode::Verified, "[proof]\nenabled = false\n[session]\nfix_rounds = 1\n"), e.engine.clone(), e.sched.clone()).await.unwrap();
    let out = s.send("make value.txt right").await.unwrap();
    let reqs = m.requests.lock().clone();
    let system = reqs[0].messages[0].content.clone();
    assert!(system.contains("the test suite is too large to run whole") && system.contains("tests/runtests.py --settings=test_sqlite --parallel 1"), "{system}");
    assert!(system.contains("Every block runs for real") && system.contains("You can run commands"), "{system}");
    let users: Vec<String> = reqs.last().unwrap().messages.iter().filter(|x| x.content.starts_with("[throng]")).map(|x| x.content.clone()).collect();
    let round = users.iter().find(|x| x.starts_with(throng_harness::session::NO_CHECK_ROUND)).unwrap_or_else(|| panic!("no no-test round: {users:?}"));
    assert!(round.contains("You can run commands") && round.contains("<tool name=\"run\">") && round.contains("tests/runtests.py --settings=test_sqlite --parallel 1 <the test files"), "{round}");
    assert!(users.iter().any(|x| x.contains("replayed your own test command") && x.contains("FAILED")), "the fix round still came: {users:?}");
    assert_eq!(reqs.len(), 5, "edit, done, run, not done after the replay, not done after the fix round");
    let v = out.verdict.unwrap();
    assert_eq!((v.outcome, v.exit_code, v.applied), (throng_harness::session::verdict::Outcome::NotVerified, 3, false), "{v:?}");
    assert_eq!(disk(&e, "value.txt"), "broken\n", "a change that breaks a test passing on the untouched code is never written");
}
