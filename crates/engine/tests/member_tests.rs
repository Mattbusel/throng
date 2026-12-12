//! Regression: a new integration test under a workspace member
//! (`a/tests/x.rs`) must become a unit that is run, counted and keyed.

use std::path::Path;
use throng_engine::tree::{BaseTree, HashMemo, WorkspaceState};
use throng_engine::{CheckResult, Engine, EngineConfig, Priority};

fn write(root: &Path, rel: &str, s: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, s).unwrap();
}

fn cargo_available() -> bool {
    let ok = std::process::Command::new("cargo").arg("--version").output().map(|o| o.status.success()).unwrap_or(false);
    if !ok {
        println!("skipped: cargo is not available");
    }
    ok
}

fn package(name: &str) -> String {
    format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n")
}

fn dump(r: &CheckResult) -> String {
    format!("{}\n{}", r.summary, r.units.iter().map(|u| format!("[{}] ok={} {}", u.unit, u.ok, u.output)).collect::<Vec<_>>().join("\n"))
}

fn ids(r: &CheckResult) -> Vec<&str> {
    r.units.iter().map(|u| u.unit.as_str()).collect()
}

async fn check(engine: &Engine, repo: &Path, state: impl FnOnce(WorkspaceState) -> WorkspaceState, data_name: &str) -> (CheckResult, CheckResult) {
    let project = engine.open_project(repo, data_name).unwrap();
    let base = BaseTree::index(repo, &HashMemo::default()).unwrap();
    let s0 = WorkspaceState::new(base);
    let primed = engine.check(&project, &s0, "test", "worker", Priority::Blocking, false).await.unwrap();
    let after = engine.check_accept(&project, &state(s0), "test", "gate", Priority::Blocking).await.unwrap();
    (primed, after)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn new_member_integration_tests_are_units() {
    if !cargo_available() {
        return;
    }
    let repo = tempfile::tempdir().unwrap();
    let root = repo.path();
    write(root, "Cargo.toml", "[workspace]\nresolver = \"2\"\nmembers = [\"a\", \"b\"]\n");
    write(root, "a/Cargo.toml", &package("a"));
    write(root, "a/src/lib.rs", "pub fn one() -> i32 { 1 }\n");
    write(root, "a/tests/first.rs", "#[test]\nfn first() { assert_eq!(a::one(), 1); }\n");
    write(root, "b/Cargo.toml", &package("b"));
    write(root, "b/src/lib.rs", "pub fn two() -> i32 { 2 }\n");
    let data = tempfile::tempdir().unwrap();
    let engine = Engine::new(EngineConfig::default_in(data.path().to_path_buf()));

    // A new failing test is run and fails the check, despite a primed cache.
    let (primed, r) = check(&engine, root, |s| s.with_file("a/tests/new_fail.rs", b"#[test]\nfn brand_new_fails() { assert_eq!(a::one(), 2); }\n".to_vec()), "ws").await;
    assert!(primed.ok, "{}", dump(&primed));
    assert!(!r.ok, "{}", dump(&r));
    assert!(ids(&r).contains(&"test:a:new_fail"), "{}", dump(&r));
    assert!(r.units.iter().any(|u| u.failing.iter().any(|t| t == "brand_new_fails")), "{}", dump(&r));

    // A new passing test adds exactly one test.
    let pass = |s: WorkspaceState| s.with_file("a/tests/new_pass.rs", b"#[test]\nfn brand_new_passes() { assert_eq!(a::one(), 1); }\n".to_vec());
    let (_, r) = check(&engine, root, pass, "ws").await;
    assert!(r.ok, "{}", dump(&r));
    assert_eq!(r.counts().passed, primed.counts().passed + 1, "{}", dump(&r));

    // Deleting it again removes the unit.
    let project = engine.open_project(root, "ws").unwrap();
    let base = BaseTree::index(root, &HashMemo::default()).unwrap();
    let s = pass(WorkspaceState::new(base)).with_deleted("a/tests/new_pass.rs");
    let r = engine.check(&project, &s, "test", "gate", Priority::Blocking, false).await.unwrap();
    assert!(r.ok, "{}", dump(&r));
    assert_eq!(ids(&r), ids(&primed));
    let model = project.model().unwrap();
    assert!(!model.units_for(&s.with_deleted("a/tests/first.rs")).iter().any(|u| u.id == "test:a:first"));

    // Helpers in a member's tests subdirectory re-key only that member's tests.
    let helper = s.with_file("a/tests/common/mod.rs", b"pub fn h() {}\n".to_vec());
    let units = model.units_for(&s);
    let (before, after) = (model.unit_keys(&units, &s, b"salt"), model.unit_keys(&units, &helper, b"salt"));
    for (i, u) in units.iter().enumerate() {
        assert_eq!(before[i] != after[i], u.id == "test:a:first", "{}", u.id);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn root_package_tests_are_unchanged() {
    if !cargo_available() {
        return;
    }
    let repo = tempfile::tempdir().unwrap();
    let root = repo.path();
    write(root, "Cargo.toml", &package("solo"));
    write(root, "src/lib.rs", "pub fn one() -> i32 { 1 }\n");
    let data = tempfile::tempdir().unwrap();
    let engine = Engine::new(EngineConfig::default_in(data.path().to_path_buf()));
    let (primed, r) = check(&engine, root, |s| s.with_file("tests/extra.rs", b"#[test]\nfn extra() { assert_eq!(solo::one(), 1); }\n".to_vec()), "solo").await;
    assert!(r.ok, "{}", dump(&r));
    assert!(ids(&r).contains(&"test:extra"), "{}", dump(&r));
    assert_eq!(r.counts().passed, primed.counts().passed + 1, "{}", dump(&r));
}
