//! `finish` accepts summary as a string, array or object; parse_items reads them.
use serde_json::{json, Value};
use std::sync::Arc;
use throng_engine::tree::{BaseTree, HashMemo, WorkspaceState};
use throng_engine::{Engine, EngineConfig};
use throng_harness::bus::Bus;
use throng_harness::guard::{Guard, GuardPolicy};
use throng_harness::llm::ToolCall;
use throng_harness::swarm::parse_items;
use throng_harness::tools::ToolCtx;

async fn finish(summary: Value) -> String {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("r");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::write(repo.join("a.txt"), "x").unwrap();
    let engine = Engine::new(EngineConfig::default_in(dir.path().join("data")));
    let project = engine.open_project(&repo, "r").unwrap();
    let base = BaseTree::index(&repo, &HashMemo::default()).unwrap();
    let ctx = ToolCtx {
        agent: "a1".into(),
        state: parking_lot::Mutex::new(WorkspaceState::new(base)),
        project,
        engine,
        guard: Arc::new(Guard::new(GuardPolicy::default())),
        bus: Arc::new(Bus::default()),
        emit: Arc::new(|_| {}),
        notes: Default::default(),
        speculate: false,
        requests: None,
        last_check: Default::default(),
        scope: vec![],
        writable: vec![],
        target: None,
    };
    let out = ctx.execute(&ToolCall { id: "t".into(), name: "finish".into(), args: json!({ "summary": summary }) }).await;
    assert!(out.ok);
    out.finish.expect("finish text")
}

#[tokio::test]
async fn string_summary_unchanged() {
    assert_eq!(finish(json!("all good")).await, "all good");
}

#[tokio::test]
async fn array_summary_preserved_and_parsed() {
    let f = finish(json!([{"task": "add tests", "files": ["src/a.rs"]}, {"title": "fix bug", "scope": "src/b.rs"}])).await;
    let v: Value = serde_json::from_str(&f).unwrap();
    assert_eq!(v.as_array().unwrap().len(), 2);
    let items = parse_items(&f).unwrap();
    assert_eq!(items.len(), 2);
    assert!(items[0].starts_with("add tests") && items[0].contains("src/a.rs"));
    assert!(items[1].starts_with("fix bug"));
}

#[tokio::test]
async fn object_summary_preserved() {
    let f = finish(json!({"items": ["a", "b"]})).await;
    let v: Value = serde_json::from_str(&f).unwrap();
    assert_eq!(v["items"][1], "b");
}

#[tokio::test]
async fn array_of_plain_strings_parsed() {
    let f = finish(json!(["one", "two", "three"])).await;
    assert_eq!(parse_items(&f).unwrap(), vec!["one", "two", "three"]);
}
