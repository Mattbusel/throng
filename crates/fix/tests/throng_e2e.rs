//! The real ThrongFixer (throng-engine + throng-harness fan-out, 3 workers
//! at once) driven by a scripted model, through the whole service: a Rust
//! crate whose test fails is fixed by one worker, verified by the engine's
//! gate and the full `cargo test`, then pushed. No model key, no network.

mod common;

use common::*;
use serde_json::json;
use std::sync::Arc;
use throng_fix::fixer::ThrongFixer;
use throng_fix::service::{Outcome, Service};
use throng_fix::usage::Usage;
use throng_harness::llm::ProviderConfig;
use throng_harness::session::mock::{call, Scripted};

fn crate_files() -> Vec<(&'static str, &'static str)> {
    vec![
        ("Cargo.toml", "[package]\nname = \"tiny\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\n"),
        ("src/lib.rs", "pub fn value() -> i32 {\n    1\n}\n"),
        ("tests/value.rs", "#[test]\nfn value_is_two() {\n    assert_eq!(tiny::value(), 2);\n}\n"),
        (".gitignore", "/target\n"),
    ]
}

fn provider(kind: &str) -> ProviderConfig {
    ProviderConfig { kind: kind.into(), base_url: None, api_key: None, model: "scripted".into(), concurrency: None, rpm: None, price_in: None, price_out: None }
}

async fn run(kind: &str, worker0: Vec<throng_harness::llm::ChatResponse>) -> (Outcome, Arc<Scripted>, String, String, u64) {
    let (_t, bare, sha) = remote(&crate_files(), "feat: expect 2");
    let data = tempfile::tempdir().unwrap();
    let m = Scripted::register(kind);
    m.script("agent w-0", worker0);
    m.script("agent w-", (0..8).map(|_| call("finish", json!({"summary": "no change"}))).collect());
    let gh = FakeGitHub::new(&bare, &sha);
    *gh.logs.lock() = "##[error]test value_is_two ... FAILED\nassertion `left == right` failed\n  left: 1\n right: 2\n".into();
    let mut cfg = config(data.path(), false);
    cfg.fix.max_steps = 6;
    let fixer = Arc::new(ThrongFixer::new(data.path(), provider(kind), 6, 300, "add-only"));
    let usage = Arc::new(Usage::in_memory());
    let svc = Service::new(cfg, gh.clone(), fixer, usage.clone(), Arc::new(CountingMeter::default()));
    let out = svc.handle(&job(&sha)).await.unwrap();
    let head = branch_head(&bare);
    let comments = gh.comments.lock().join("\n---\n");
    let fixes = usage.get(42).fixes;
    drop(data);
    (out, m, format!("{head} {sha}"), comments, fixes)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn throng_swarm_fixes_and_service_pushes() {
    let (out, m, heads, comments, fixes) = run(
        "mock-fix-good",
        vec![call("edit_file", json!({"path": "src/lib.rs", "old": "    1\n", "new": "    2\n"})), call("check", json!({})), call("finish", json!({"summary": "value() now returns 2"}))],
    )
    .await;
    let Outcome::Pushed { dry_run: false, sha } = &out else { panic!("{out:?}\n{comments}") };
    let (head, base) = heads.split_once(' ').unwrap();
    assert_eq!(head, sha);
    assert_ne!(head, base);
    assert_eq!(fixes, 1, "one passing fix counted for the installation");
    // Three workers were started at once, each told about the failure.
    let reqs = m.requests.lock();
    let workers: std::collections::BTreeSet<String> = reqs
        .iter()
        .filter_map(|r| {
            let head = r.messages.iter().take(3).map(|m| m.content.as_str()).collect::<Vec<_>>().join("\n");
            ["agent w-0", "agent w-1", "agent w-2"].iter().find(|n| head.contains(**n)).map(|n| n.to_string())
        })
        .collect();
    assert_eq!(workers.len(), 3, "{workers:?}");
    assert!(reqs.iter().any(|r| r.messages.iter().any(|x| x.content.contains("left: 1"))), "the log excerpt reaches the attempts");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wrong_fix_is_never_pushed() {
    let (out, _m, heads, comments, fixes) = run(
        "mock-fix-bad",
        vec![call("edit_file", json!({"path": "src/lib.rs", "old": "    1\n", "new": "    3\n"})), call("check", json!({})), call("finish", json!({"summary": "value() now returns 3"}))],
    )
    .await;
    assert!(matches!(out, Outcome::Diagnosed { .. }), "{out:?}");
    let (head, base) = heads.split_once(' ').unwrap();
    assert_eq!(head, base, "branch untouched");
    assert!(comments.contains("free diagnosis"), "{comments}");
    assert_eq!(fixes, 0);
}
