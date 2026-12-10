//! Solve pattern: reproduction tests are proven on the base state, candidate
//! patches are scored in a candidate x test matrix, and the best one wins.

use serde_json::json;
use std::path::Path;
use std::sync::Arc;
use throng_engine::{Engine, EngineConfig};
use throng_harness::events::SwarmEvent;
use throng_harness::llm::sched::LlmScheduler;
use throng_harness::llm::ProviderConfig;
use throng_harness::session::mock::{call, reply, Scripted};
use throng_harness::swarm::{Escalation, Pattern, Swarm, SwarmResult, SwarmSpec};

fn write(root: &Path, rel: &str, s: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, s).unwrap();
}

const LIB: &str = "pub fn add(a: i32, b: i32) -> i32 {\n    a - b\n}\n\npub fn double(x: i32) -> i32 {\n    x * 2\n}\n";

fn pc(kind: &str) -> ProviderConfig {
    ProviderConfig { kind: kind.into(), base_url: None, api_key: None, model: "m".into(), concurrency: None, rpm: None, price_in: None, price_out: None }
}

fn edit(old: &str, new: &str) -> serde_json::Value {
    json!({"path": "src/lib.rs", "old": old, "new": new})
}

fn finish() -> throng_harness::llm::ChatResponse {
    call("finish", json!({"summary": "done"}))
}

async fn run(kind: &str, repro_scripts: Vec<(&str, &str, &str)>, k_r: usize, patches: Vec<Vec<throng_harness::llm::ChatResponse>>) -> (SwarmResult, Vec<SwarmEvent>) {
    run_with(kind, repro_scripts, k_r, patches, Escalation::AllAtOnce).await
}

async fn run_with(kind: &str, repro_scripts: Vec<(&str, &str, &str)>, k_r: usize, patches: Vec<Vec<throng_harness::llm::ChatResponse>>, esc: Escalation) -> (SwarmResult, Vec<SwarmEvent>) {
    let repo = tempfile::tempdir().unwrap();
    write(repo.path(), "Cargo.toml", "[package]\nname = \"tiny\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\n");
    write(repo.path(), "src/lib.rs", LIB);
    write(repo.path(), "tests/existing.rs", "use tiny::*;\n#[test]\nfn doubles() {\n    assert_eq!(double(4), 8);\n}\n");
    let data = tempfile::tempdir().unwrap();
    let engine = Engine::new(EngineConfig::default_in(data.path().to_path_buf()));
    let m = Scripted::register(kind);
    for (agent, file, content) in repro_scripts {
        m.script(&format!("agent {agent}"), vec![call("write_file", json!({"path": file, "content": content})), finish()]);
    }
    let n = patches.len();
    for (i, p) in patches.into_iter().enumerate() {
        m.script(&format!("agent patch-{i}"), p);
    }
    m.script("", vec![reply("done")]);
    let mut spec = SwarmSpec::new(repo.path().to_path_buf(), "add() subtracts instead of adding", Pattern::Solve, 4, pc(kind));
    spec.stream_tokens = false;
    spec.learn = false;
    spec.max_steps = 8;
    spec.solve_repro = Some(k_r);
    spec.solve_patch = Some(n);
    spec.escalation = esc;
    let sw = Swarm::prepare(spec, engine, Arc::new(LlmScheduler::new())).await.unwrap();
    let mut rx = sw.subscribe();
    let r = sw.run().await.unwrap();
    let mut evs = Vec::new();
    while let Ok(e) = rx.try_recv() {
        evs.push(e);
    }
    drop((repo, data));
    (r, evs)
}

const FAILING: &str = "use tiny::*;\n#[test]\nfn adds() {\n    assert_eq!(add(2, 3), 5);\n}\n";
const PASSING: &str = "use tiny::*;\n#[test]\nfn adds_zero() {\n    assert_eq!(add(0, 0), 0);\n}\n";

fn three() -> Vec<Vec<throng_harness::llm::ChatResponse>> {
    vec![
        // correct
        vec![call("edit_file", edit("a - b", "a + b")), finish()],
        // wrong
        vec![call("edit_file", edit("a - b", "a * b")), finish()],
        // correct but breaks the existing doubles test
        vec![call("edit_file", edit("a - b", "a + b")), call("edit_file", edit("x * 2", "x * 3")), finish()],
    ]
}

fn selection(evs: &[SwarmEvent]) -> (Vec<String>, Vec<String>, Vec<Vec<bool>>, Option<String>) {
    evs.iter()
        .find_map(|e| match e {
            SwarmEvent::Selection { candidates, tests, matrix, selected, .. } => Some((candidates.clone(), tests.clone(), matrix.clone(), selected.clone())),
            _ => None,
        })
        .expect("a selection event")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn keeps_failing_repro_discards_passing_and_selects_the_correct_patch() {
    let (r, evs) = run("mock-solve-a", vec![("repro-0", "tests/repro_0.rs", FAILING), ("repro-1", "tests/repro_1.rs", PASSING)], 2, three()).await;
    let (cands, tests, matrix, selected) = selection(&evs);
    assert_eq!(cands, vec!["patch-0", "patch-1", "patch-2"]);
    // The passing reproduction test was discarded; the failing one kept.
    assert!(tests.contains(&"repro:repro_0".to_string()), "{tests:?}");
    assert!(!tests.iter().any(|t| t.contains("repro_1")), "{tests:?}");
    assert!(tests.iter().any(|t| t.starts_with("existing:")));
    assert_eq!(matrix.len(), 3);
    assert!(matrix.iter().all(|row| row.len() == tests.len()));
    let col = tests.iter().position(|t| t == "repro:repro_0").unwrap();
    assert_eq!(matrix.iter().map(|row| row[col]).collect::<Vec<_>>(), vec![true, false, true]);
    let ex = tests.iter().position(|t| t == "existing:test:existing").unwrap();
    assert_eq!(matrix.iter().map(|row| row[ex]).collect::<Vec<_>>(), vec![true, true, false]);
    assert_eq!(selected.as_deref(), Some("patch-0"));
    assert_eq!(r.winner.as_deref(), Some("patch-0"));
    assert!(r.summary.contains("selection matrix") && r.summary.contains("patch-2"), "{}", r.summary);
    assert!(r.summary.contains("tests/repro_1.rs: discarded"), "{}", r.summary);
    assert!(r.verified.as_ref().map(|v| v.ok).unwrap_or(false), "{r:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn compile_error_reproduction_is_discarded() {
    let (_, evs) = run("mock-solve-b", vec![("repro-0", "tests/repro_0.rs", "use tiny::*;\n#[test]\nfn t() {\n    assert_eq!(nonexistent(), 1);\n}\n")], 1, three()).await;
    let (_, tests, _, _) = selection(&evs);
    assert!(!tests.iter().any(|t| t.starts_with("repro:")), "{tests:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn without_kept_repro_tests_it_falls_back_to_the_existing_profile() {
    let (r, evs) = run("mock-solve-c", vec![("repro-0", "tests/repro_0.rs", PASSING)], 1, three()).await;
    let (_, tests, matrix, selected) = selection(&evs);
    assert!(tests.iter().all(|t| t.starts_with("existing:")), "{tests:?}");
    assert_eq!(matrix.len(), 3);
    // Candidate 2 breaks an existing test, so it cannot win; the smallest of the rest does.
    assert_ne!(selected.as_deref(), Some("patch-2"));
    assert!(r.summary.contains("existing test profile"), "{}", r.summary);
}

#[test]
fn pattern_parses() {
    assert_eq!("solve".parse::<Pattern>().unwrap(), Pattern::Solve);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn adaptive_solve_stops_after_the_first_verified_patch() {
    let (r, evs) = run_with("mock-solve-d", vec![("repro-0", "tests/repro_0.rs", FAILING)], 1, three(), Escalation::Adaptive).await;
    let (cands, _, _, selected) = selection(&evs);
    assert_eq!(cands, vec!["patch-0"]);
    assert_eq!(selected.as_deref(), Some("patch-0"));
    assert_eq!(r.waves.len(), 1);
    assert_eq!(r.waves[0].workers, 1);
    assert!(r.waves[0].verified);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn adaptive_solve_escalates_when_the_first_patch_fails() {
    let patches = vec![
        vec![call("edit_file", edit("a - b", "a * b")), finish()],
        vec![call("edit_file", edit("a - b", "a + b")), finish()],
        vec![call("edit_file", edit("a - b", "a + b")), finish()],
    ];
    let (r, evs) = run_with("mock-solve-e", vec![("repro-0", "tests/repro_0.rs", FAILING)], 1, patches, Escalation::Adaptive).await;
    let (cands, _, _, selected) = selection(&evs);
    assert_eq!(cands, vec!["patch-0", "patch-1", "patch-2"]);
    assert_ne!(selected.as_deref(), Some("patch-0"));
    assert_eq!(r.waves.iter().map(|w| w.workers).collect::<Vec<_>>(), vec![1, 2]);
    assert!(r.waves[1].verified && !r.waves[0].verified);
}
