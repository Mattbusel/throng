//! Mutation check against a tiny real crate.

use std::path::Path;
use throng_engine::mutate::{self, MutantOutcome};
use throng_engine::tree::{BaseTree, HashMemo, WorkspaceState};
use throng_engine::{Engine, EngineConfig};

fn write(root: &Path, rel: &str, s: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, s).unwrap();
}

const BASE: &str = "pub fn keep() -> i32 {\n    1\n}\n";

fn tiny(root: &Path) {
    write(root, "Cargo.toml", "[package]\nname = \"tiny\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\n");
    write(root, "src/lib.rs", BASE);
    write(root, "tests/t.rs", "#[test]\nfn keep() { assert_eq!(tiny::keep(), 1); }\n");
}

/// `add` is fully tested; `clamp_low` has an untested branch.
const NEW: &str =
    "pub fn keep() -> i32 {\n    1\n}\n\npub fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n\npub fn clamp_low(x: i32) -> i32 {\n    if x < 0 {\n        0\n    } else {\n        x\n    }\n}\n";
const TESTS: &str = "#[test]\nfn keep() { assert_eq!(tiny::keep(), 1); }\n#[test]\nfn add() { assert_eq!(tiny::add(2, 3), 5); assert_eq!(tiny::add(0, 0), 0); }\n";

struct Fx {
    _repo: tempfile::TempDir,
    _data: tempfile::TempDir,
    engine: Engine,
    project: std::sync::Arc<throng_engine::Project>,
    base: WorkspaceState,
}

fn fx() -> Fx {
    let repo = tempfile::tempdir().unwrap();
    tiny(repo.path());
    let data = tempfile::tempdir().unwrap();
    let mut cfg = EngineConfig::default_in(data.path().to_path_buf());
    cfg.slots_per_project = 2;
    let engine = Engine::new(cfg);
    let project = engine.open_project(repo.path(), "tiny").unwrap();
    let base = WorkspaceState::new(BaseTree::index(repo.path(), &HashMemo::default()).unwrap());
    Fx { _repo: repo, _data: data, engine, project, base }
}

fn files() -> Vec<String> {
    vec!["src/lib.rs".to_string(), "tests/t.rs".to_string()]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mutants_only_touch_changed_lines_and_are_deterministic() {
    let f = fx();
    let st = f.base.with_file("src/lib.rs", NEW.as_bytes().to_vec());
    let a = mutate::generate(&st, &f.base, &files(), 50);
    let b = mutate::generate(&st, &f.base, &files(), 50);
    assert!(!a.is_empty());
    assert_eq!(a.iter().map(|m| &m.0).collect::<Vec<_>>(), b.iter().map(|m| &m.0).collect::<Vec<_>>());
    assert_eq!(a.iter().map(|m| m.1.id()).collect::<Vec<_>>(), b.iter().map(|m| m.1.id()).collect::<Vec<_>>());
    for (m, s) in &a {
        assert_eq!(m.file, "src/lib.rs");
        assert!(m.line >= 4, "line 1-3 are unchanged: {m:?}");
        assert_ne!(m.line, 1);
        // Only the one file changed, and the unchanged lines are intact.
        let new = String::from_utf8(s.read("src/lib.rs").unwrap()).unwrap();
        let old_lines: Vec<&str> = NEW.lines().collect();
        let new_lines: Vec<&str> = new.lines().collect();
        for (i, (x, y)) in old_lines.iter().zip(new_lines.iter()).enumerate() {
            if i + 1 != m.line {
                assert_eq!(x, y, "line {} changed for {m:?}", i + 1);
            }
        }
    }
    // The cap holds and is deterministic.
    let c = mutate::generate(&st, &f.base, &files(), 3);
    assert_eq!(c.len(), 3);
    assert_eq!(c.iter().map(|m| &m.0).collect::<Vec<_>>(), mutate::generate(&st, &f.base, &files(), 3).iter().map(|m| &m.0).collect::<Vec<_>>());
    // An unchanged state has nothing to mutate.
    assert!(mutate::generate(&f.base, &f.base, &files(), 12).is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn well_tested_function_scores_high_untested_branch_survives() {
    let f = fx();
    let st = f.base.with_file("src/lib.rs", NEW.as_bytes().to_vec()).with_file("tests/t.rs", TESTS.as_bytes().to_vec());
    let r1 = mutate::run(&f.engine, &f.project, &st, 50, "m").await.unwrap();
    // Survivors sit in clamp_low (lines 9-15), never in add.
    assert!(r1.killed >= 1, "{r1:?}");
    assert!(r1.survived >= 1, "{r1:?}");
    for m in r1.survivors() {
        assert!(m.line >= 9, "{}", m.describe());
    }
    assert!(r1.results.iter().any(|r| r.mutant.line == 6 && r.outcome == MutantOutcome::Killed), "{r1:?}");
    assert!(r1.survivors_text(3).contains("src/lib.rs:"), "{}", r1.survivors_text(3));
    assert!(r1.headline().starts_with(&format!("mutation {}/{} killed", r1.killed, r1.killed + r1.survived)), "{}", r1.headline());

    // Determinism: same input, same report.
    let r2 = mutate::run(&f.engine, &f.project, &st, 50, "m").await.unwrap();
    let key = |r: &mutate::MutationReport| r.results.iter().map(|x| (x.mutant.clone(), x.outcome)).collect::<Vec<_>>();
    assert_eq!(key(&r1), key(&r2));

    // Only the well-tested function changed: a high score.
    let only_add = "pub fn keep() -> i32 {\n    1\n}\n\npub fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n";
    let st2 = f.base.with_file("src/lib.rs", only_add.as_bytes().to_vec()).with_file("tests/t.rs", TESTS.as_bytes().to_vec());
    let r3 = mutate::run(&f.engine, &f.project, &st2, 50, "m").await.unwrap();
    assert!(r3.killed >= 1 && r3.survived == 0, "{r3:?}");
    assert_eq!(r3.score(), Some(1.0));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn invalid_mutants_are_not_counted() {
    let f = fx();
    // `x` is unused except through a comparison; turning `!flag` into `flag`
    // on a bool-returning fn is fine, but `a + b` -> `a - b` on a `&str`-free
    // function stays valid; use an integer literal in a type position to force
    // an uncompilable mutant: [0u8; 2] indexed constant length.
    let src = "pub fn keep() -> i32 {\n    1\n}\n\npub fn arr() -> [u8; 2] {\n    [7; 2]\n}\n";
    let tests = "#[test]\nfn keep() { assert_eq!(tiny::keep(), 1); }\n#[test]\nfn arr() { assert_eq!(tiny::arr(), [7, 7]); }\n";
    let st = f.base.with_file("src/lib.rs", src.as_bytes().to_vec()).with_file("tests/t.rs", tests.as_bytes().to_vec());
    let r = mutate::run(&f.engine, &f.project, &st, 50, "m").await.unwrap();
    // `[7; 2]` -> `[7; 3]` does not compile against `[u8; 2]`.
    assert!(r.invalid >= 1, "{r:?}");
    assert_eq!(r.results.len(), r.killed + r.survived + r.invalid);
    assert_eq!(r.score().map(|s| (s * 100.0).round()), Some(100.0), "{r:?}");
    assert!(r.headline().contains("invalid"), "{}", r.headline());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mutation_profile_and_non_rust_skip() {
    let f = fx();
    assert!(f.project.profile("mutation").is_some());
    let st = f.base.with_file("src/lib.rs", NEW.as_bytes().to_vec()).with_file("tests/t.rs", TESTS.as_bytes().to_vec());
    let r = f.engine.check(&f.project, &st, "mutation", "m", throng_engine::Priority::Speculative, false).await.unwrap();
    assert_eq!(r.profile, "mutation");
    assert!(r.summary.contains("mutation") && r.summary.contains("killed"), "{}", r.summary);

    let d = tempfile::tempdir().unwrap();
    write(d.path(), "a.txt", "x");
    let data = tempfile::tempdir().unwrap();
    let engine = Engine::new(EngineConfig::default_in(data.path().to_path_buf()));
    let p = engine.open_project(d.path(), "plain").unwrap();
    let s = WorkspaceState::new(p.base.clone());
    let r = engine.check(&p, &s, "mutation", "m", throng_engine::Priority::Speculative, false).await.unwrap();
    assert!(r.ok && r.summary.contains("skipped") && r.summary.contains("Rust"), "{}", r.summary);
}
