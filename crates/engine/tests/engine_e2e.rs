//! End-to-end: a real (tiny) cargo project through the real engine.

use std::path::Path;
use throng_engine::tree::{BaseTree, HashMemo, WorkspaceState};
use throng_engine::{Engine, EngineConfig, Outcome, Priority};

fn write(root: &Path, rel: &str, s: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, s).unwrap();
}

fn tiny_crate(root: &Path) {
    write(root, "Cargo.toml", "[package]\nname = \"tiny\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\n");
    write(root, "src/lib.rs", "/// Adds.\n///\n/// ```\n/// assert_eq!(tiny::add(1, 2), 3);\n/// ```\npub fn add(a: i32, b: i32) -> i32 { a + b }\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn unit_add() { assert_eq!(super::add(2, 2), 4); }\n}\n");
    write(root, "tests/alpha.rs", "#[test]\nfn alpha() { assert_eq!(tiny::add(1, 1), 2); }\n");
    write(root, "tests/beta.rs", "#[test]\nfn beta() { assert_eq!(tiny::add(0, 5), 5); }\n");
    write(root, "README.md", "tiny\n");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_impact_cache_coalescing_and_failures() {
    let repo = tempfile::tempdir().unwrap();
    tiny_crate(repo.path());
    let data = tempfile::tempdir().unwrap();
    let mut cfg = EngineConfig::default_in(data.path().to_path_buf());
    cfg.slots_per_project = 2;
    let engine = Engine::new(cfg);
    let project = engine.open_project(repo.path(), "tiny").unwrap();
    let memo = HashMemo::default();
    let base = BaseTree::index(repo.path(), &memo).unwrap();
    let s0 = WorkspaceState::new(base.clone());

    // Two agents ask for the same state at once: one run, one coalesced (or hit).
    let (a, b) = tokio::join!(
        engine.check(&project, &s0, "test", "a1", Priority::Blocking, false),
        engine.check(&project, &s0, "test", "a2", Priority::Blocking, false)
    );
    let (a, b) = (a.unwrap(), b.unwrap());
    assert!(
        a.ok && b.ok,
        "{}\n{}\n{}",
        a.summary,
        b.summary,
        a.units.iter().map(|u| format!("[{}] {}", u.unit, u.output.lines().rev().take(15).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("\n"))).collect::<Vec<_>>().join("\n")
    );
    let model = project.model().expect("model learned from dep-info");
    let ids: Vec<&str> = model.units.iter().map(|u| u.id.as_str()).collect();
    assert_eq!(ids, vec!["doc", "lib", "test:alpha", "test:beta"]);
    assert!(model.lib_deps.contains("src/lib.rs"));
    let outcomes = [a.outcome.clone(), b.outcome.clone()];
    assert!(outcomes.contains(&Outcome::Ran), "{outcomes:?}");
    assert!(outcomes.iter().any(|o| *o == Outcome::Coalesced || *o == Outcome::Hit), "{outcomes:?}");
    assert_eq!(a.counts().passed, 4, "{}", a.summary);

    // Docs-only edit: nothing depends on README.md, so it is a pure hit.
    let s_doc = s0.with_file("README.md", b"tiny, now documented\n".to_vec());
    let r = engine.check(&project, &s_doc, "test", "a1", Priority::Blocking, false).await.unwrap();
    assert_eq!(r.outcome, Outcome::Hit, "{}", r.summary);

    // Editing one integration test re-runs only that unit.
    let s_alpha = s0.with_file("tests/alpha.rs", "#[test]\nfn alpha() { assert_eq!(tiny::add(1, 1), 2); }\n#[test]\nfn alpha2() { assert_eq!(tiny::add(2, 1), 3); }\n".into());
    let r = engine.check(&project, &s_alpha, "test", "a1", Priority::Blocking, false).await.unwrap();
    assert_eq!(r.outcome, Outcome::Partial, "{}", r.summary);
    assert_eq!(r.units_ran, 1);
    assert_eq!(r.counts().passed, 5);

    // A failing edit to the library fails, with the real test name recorded.
    let bad = "pub fn add(a: i32, b: i32) -> i32 { a - b }\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn unit_add() { assert_eq!(super::add(2, 2), 4); }\n}\n";
    let s_bad = s0.with_file("src/lib.rs", bad.into());
    let r = engine.check(&project, &s_bad, "test", "a3", Priority::Blocking, false).await.unwrap();
    assert!(!r.ok);
    assert!(r.units.iter().any(|u| u.failing.iter().any(|t| t.contains("unit_add"))), "{}", r.summary);

    // A compile error is reported as a build failure.
    let s_broken = s0.with_file("src/lib.rs", "pub fn add(a: i32, b: i32) -> i32 { a + }\n".into());
    let r = engine.check(&project, &s_broken, "test", "a3", Priority::Blocking, false).await.unwrap();
    assert!(!r.ok);
    assert!(r.summary.starts_with("BUILD FAILED"), "{}", r.summary);

    // Reverting to the base is a hit.
    let r = engine.check(&project, &s0, "test", "a3", Priority::Blocking, false).await.unwrap();
    assert_eq!(r.outcome, Outcome::Hit);

    // Commands run in a slot and report files they changed.
    let out = engine
        .run_command(&project, &s0, "a1", vec![if cfg!(windows) { "echo hi> made.txt".into() } else { "echo hi > made.txt".into() }], std::time::Duration::from_secs(60), false)
        .await
        .unwrap();
    assert_eq!(out.exit_code, 0, "{}", out.output);
    assert_eq!(out.changed_paths, vec!["made.txt".to_string()]);

    let st = engine.stats();
    assert!(st.hits >= 2);
    assert!(st.units_run >= 5);
}
