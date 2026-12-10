//! export-traces: a fake run folder and a fake session file become records.

use serde_json::{json, Value};
use std::path::Path;
use throng_harness::traces::{self, Format, Options};

const KEY: &str = "sk-ant-api03-PLANTEDSECRET1234567890";

fn w(p: &Path, s: &str) {
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, s).unwrap();
}

fn agent_file(dir: &Path, id: &str, state: &str, ok: bool, transcript: Value, summary: &str) {
    let v = json!({
        "id": id, "state": state, "summary": summary, "steps": 3, "tokens": 100, "error": null, "wall_ms": 5,
        "transcript": transcript,
        "check": {"profile": "default", "ok": ok, "outcome": "x", "summary": "s", "wait_ms": 0, "state_id": "a",
                  "units": [{"unit": "u", "ok": ok, "exit_code": 0, "passed": 7, "failed": if ok {0} else {2}, "cached": false, "ran_for": "", "ran_at_ms": 0, "failing": [], "flaky": [], "output_tail": ""}]},
    });
    w(&dir.join(format!("{id}.json")), &v.to_string());
}

fn transcript(final_text: &str, tool_out: &str) -> Value {
    json!([
        {"role": "system", "content": "you are an agent"},
        {"role": "user", "content": "fix the bug"},
        {"role": "assistant", "content": "looking", "tool_calls": [{"id": "c1", "name": "read_file", "args": {"path": "a.rs"}}]},
        {"role": "tool", "content": tool_out, "tool_call_id": "c1"},
        {"role": "assistant", "content": final_text}
    ])
}

fn fake(data: &Path, run: &str, goal: &str, old: bool) {
    let dir = data.join("runs").join(run);
    let start = json!({"type": "swarm_started", "swarm": run, "goal": goal, "pattern": "FanOut", "agents": 2, "repo": "/work/myrepo", "provider": "ollama", "model": "qwen"});
    w(&dir.join("events.jsonl"), &format!("{start}\n{}\n", json!({"type": "agent_spawned", "agent": "a1", "idx": 0, "role": "worker", "task": "do it"})));
    w(&dir.join("result.json"), &json!({"id": run, "status": "verified", "winner": "a1", "tokens": 200, "cost_usd": 0.5, "verified_agents": 1}).to_string());
    w(&dir.join("result.patch"), "--- a/a.rs\n+++ b/a.rs\n@@\n-x\n+y\n");
    let big = format!("HEAD{}TAIL", "z".repeat(20_000));
    agent_file(&dir, "a1", "verified", true, transcript("done, fixed", &format!("{big} {KEY}")), "fixed it");
    agent_file(&dir, "a2", "failed", false, transcript("gave up", "nope"), "failed");
    if old {
        let f = std::fs::File::options().write(true).open(dir.join("events.jsonl")).unwrap();
        f.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(86400 * 365)).unwrap();
    }
}

fn session(data: &Path) {
    let lines = [
        json!({"t": "meta", "id": "s1", "repo": "/work/myrepo", "created_ms": 1_000_000u64, "model": "ollama/qwen", "mode": "ask"}),
        json!({"t": "msg", "m": {"role": "user", "content": "hello session"}}),
        json!({"t": "msg", "m": {"role": "assistant", "content": "hi there"}}),
    ];
    let text: Vec<String> = lines.iter().map(|l| l.to_string()).collect();
    w(&data.join("sessions").join("s1.jsonl"), &text.join("\n"));
}

fn opts(data: &Path, format: Format) -> Options {
    Options { data_dir: data.to_path_buf(), repo: None, since_ms: None, only_verified: false, format }
}

fn export(o: &Options, dir: &Path) -> Vec<Value> {
    let out = dir.join("out.jsonl");
    traces::export(o, &out).unwrap();
    std::fs::read_to_string(out).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect()
}

#[test]
fn chat_records_are_labelled_and_complete() {
    let t = tempfile::tempdir().unwrap();
    fake(t.path(), "r1", "fix the bug", false);
    session(t.path());
    let recs = export(&opts(t.path(), Format::Chat), t.path());
    assert_eq!(recs.len(), 3);
    let a1 = recs.iter().find(|r| r["agent"] == "a1").unwrap();
    let a2 = recs.iter().find(|r| r["agent"] == "a2").unwrap();
    assert_eq!(a1["label"], "chosen");
    assert_eq!(a2["label"], "rejected");
    assert_eq!(a1["verified"], true);
    assert_eq!(a2["verified"], false);
    assert_eq!(a1["pair_id"], a2["pair_id"]);
    assert_eq!(a1["paired"], true);
    assert_eq!(a1["repo"]["name"], "myrepo");
    assert_eq!(a1["goal"], "fix the bug");
    assert_eq!(a1["task"], "do it");
    assert_eq!(a1["model"], "ollama/qwen");
    assert_eq!(a1["verification"]["profile"], "default");
    assert_eq!(a1["verification"]["passed"], 7);
    assert_eq!(a2["verification"]["failed"], 2);
    assert!(a1["diff"].as_str().unwrap().contains("+y"));
    assert!(a2["diff"].is_null());
    assert_eq!(a1["tokens"], 100);
    assert!((a1["cost_usd"].as_f64().unwrap() - 0.25).abs() < 1e-9);
    let m = a1["messages"].as_array().unwrap();
    assert_eq!(m[2]["tool_calls"][0]["function"]["name"], "read_file");
    assert_eq!(m[3]["role"], "tool");
    let s = recs.iter().find(|r| r["source"] == "session").unwrap();
    assert_eq!(s["label"], "unlabeled");
    assert_eq!(s["messages"][1]["content"], "hi there");
}

#[test]
fn sft_has_only_verified_attempts_ending_on_assistant() {
    let t = tempfile::tempdir().unwrap();
    fake(t.path(), "r1", "fix the bug", false);
    session(t.path());
    let recs = export(&opts(t.path(), Format::Sft), t.path());
    assert_eq!(recs.len(), 1);
    let m = recs[0]["messages"].as_array().unwrap();
    assert_eq!(m.last().unwrap()["role"], "assistant");
    assert_eq!(m.last().unwrap()["content"], "done, fixed");
    assert_eq!(recs[0].as_object().unwrap().len(), 1);
    assert!(!std::fs::read_to_string(t.path().join("out.jsonl")).unwrap().contains("gave up"));
}

#[test]
fn secrets_are_redacted_and_tool_output_clipped() {
    let t = tempfile::tempdir().unwrap();
    fake(t.path(), "r1", "fix the bug", false);
    let out = t.path().join("out.jsonl");
    traces::export(&opts(t.path(), Format::Chat), &out).unwrap();
    let text = std::fs::read_to_string(&out).unwrap();
    assert!(!text.contains("PLANTEDSECRET"));
    assert!(text.contains("[redacted:anthropic-key]"));
    let recs = export(&opts(t.path(), Format::Chat), t.path());
    let a1 = recs.iter().find(|r| r["agent"] == "a1").unwrap();
    let tool = a1["messages"][3]["content"].as_str().unwrap();
    assert!(tool.len() < 4096 + 100, "{}", tool.len());
    assert!(tool.starts_with("HEAD") && tool.contains("clipped"));
}

#[test]
fn private_key_records_are_dropped() {
    let t = tempfile::tempdir().unwrap();
    fake(t.path(), "r1", "fix the bug", false);
    let pk = "-----BEGIN RSA PRIVATE KEY-----\nMIIabc\n-----END RSA PRIVATE KEY-----";
    agent_file(&t.path().join("runs/r1"), "a2", "failed", false, transcript("x", pk), "f");
    let recs = export(&opts(t.path(), Format::Chat), t.path());
    assert_eq!(recs.len(), 1);
    assert_eq!(recs[0]["agent"], "a1");
}

#[test]
fn since_filters_runs_and_sessions() {
    let t = tempfile::tempdir().unwrap();
    fake(t.path(), "old", "old goal", true);
    fake(t.path(), "new", "new goal", false);
    session(t.path());
    let mut o = opts(t.path(), Format::Chat);
    o.since_ms = traces::parse_since("1960-01-01");
    assert_eq!(export(&o, t.path()).len(), 5);
    // the old run is stamped 1971, the session 1970
    o.since_ms = traces::parse_since("1972-01-01");
    let recs = export(&o, t.path());
    assert_eq!(recs.len(), 2);
    assert!(recs.iter().all(|r| r["run"] == "new"));
    o.since_ms = traces::parse_since("2999-01-01");
    assert_eq!(export(&o, t.path()).len(), 0);
    assert_eq!(traces::parse_since("1970-01-02"), Some(86_400_000));
    assert_eq!(traces::parse_since("bogus"), None);
}
