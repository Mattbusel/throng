//! Regression: a multi-package Cargo workspace through the real engine.
//! 0.2.0 built `cargo test --no-run --lib --lib ...` for two lib crates and cargo refused it.

use std::path::Path;
use throng_engine::tree::{BaseTree, HashMemo, WorkspaceState};
use throng_engine::{Engine, EngineConfig, Outcome, Priority};

fn write(root: &Path, rel: &str, s: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, s).unwrap();
}

const ALPHA_LIB: &str = "pub fn add(a: i32, b: i32) -> i32 { a + b }\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn alpha_one() { assert_eq!(super::add(1, 1), 2); }\n    #[test]\n    fn alpha_two() { assert_eq!(super::add(2, 2), 4); }\n}\n";
const SMOKE: &str = "#[test]\nfn smoke() { assert_eq!(beta::triple(2), 6); }\n";

fn workspace(root: &Path) {
    write(root, "Cargo.toml", "[workspace]\nresolver = \"2\"\nmembers = [\"alpha\", \"beta\", \"gamma\"]\n");
    write(root, "alpha/Cargo.toml", "[package]\nname = \"alpha\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\n");
    write(root, "alpha/src/lib.rs", ALPHA_LIB);
    write(root, "beta/Cargo.toml", "[package]\nname = \"beta\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\nalpha = { path = \"../alpha\" }\n");
    write(
        root,
        "beta/src/lib.rs",
        "pub fn triple(a: i32) -> i32 { alpha::add(a, alpha::add(a, a)) }\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn beta_triple() { assert_eq!(super::triple(1), 3); }\n}\n",
    );
    write(root, "beta/tests/smoke.rs", SMOKE);
    write(root, "gamma/Cargo.toml", "[package]\nname = \"gamma\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\n");
    write(
        root,
        "gamma/src/main.rs",
        "fn double(a: i32) -> i32 { a * 2 }\nfn main() { println!(\"{}\", double(2)); }\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn gamma_double() { assert_eq!(super::double(3), 6); }\n}\n",
    );
    write(root, "README.md", "ws\n");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn multi_package_workspace() {
    let repo = tempfile::tempdir().unwrap();
    workspace(repo.path());
    let data = tempfile::tempdir().unwrap();
    let mut cfg = EngineConfig::default_in(data.path().to_path_buf());
    cfg.slots_per_project = 2;
    let engine = Engine::new(cfg);
    let project = engine.open_project(repo.path(), "ws").unwrap();
    let memo = HashMemo::default();
    let base = BaseTree::index(repo.path(), &memo).unwrap();
    let s0 = WorkspaceState::new(base);

    let dump = |r: &throng_engine::CheckResult| {
        format!(
            "{}\n{}",
            r.summary,
            r.units.iter().map(|u| format!("[{}] {}", u.unit, u.output.lines().rev().take(15).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("\n"))).collect::<Vec<_>>().join("\n")
        )
    };

    let r = engine.check(&project, &s0, "test", "a1", Priority::Blocking, false).await.unwrap();
    assert!(r.ok, "{}", dump(&r));
    let model = project.model().expect("model learned");
    let ids: Vec<&str> = model.units.iter().map(|u| u.id.as_str()).collect();
    for want in ["lib:alpha", "lib:beta", "bin:gamma:gamma", "test:beta:smoke"] {
        assert!(ids.contains(&want), "missing {want} in {ids:?}");
    }
    // alpha 2 + beta 1 lib tests, gamma 1 bin test, beta smoke 1 integration test.
    assert_eq!(r.counts().passed, 5, "{}", dump(&r));

    // Editing beta's integration test re-runs only that unit.
    let s_smoke = s0.with_file("beta/tests/smoke.rs", format!("{SMOKE}#[test]\nfn smoke2() {{ assert_eq!(beta::triple(3), 9); }}\n").into_bytes());
    let r = engine.check(&project, &s_smoke, "test", "a1", Priority::Blocking, false).await.unwrap();
    assert!(r.ok, "{}", dump(&r));
    assert_eq!(r.outcome, Outcome::Partial, "{}", dump(&r));
    assert_eq!(r.units_ran, 1, "{}", dump(&r));
    assert_eq!(r.counts().passed, 6);

    // Breaking alpha's lib fails, with the alpha test name recorded.
    let bad = ALPHA_LIB.replace("a + b", "a - b");
    let s_bad = s0.with_file("alpha/src/lib.rs", bad.into_bytes());
    let r = engine.check(&project, &s_bad, "test", "a2", Priority::Blocking, false).await.unwrap();
    assert!(!r.ok, "{}", dump(&r));
    assert!(r.units.iter().any(|u| u.failing.iter().any(|t| t.contains("alpha_one") || t.contains("alpha_two"))), "{}", dump(&r));
}
