//! Every check result must belong to the state it was asked for, no matter
//! how many different states run at once in a project's build slots.
//!
//! Regression: cargo's build-dir layout (`target/debug/build/<package>/<hash>/`)
//! made new slots hard-link the workspace's own test binaries from slot 0, so
//! one slot's build rewrote the binary another slot was running and a check
//! reported another state's code as its own.

use std::collections::BTreeSet;
use std::path::Path;
use throng_engine::rust::{parse_artifacts, share_rule, workspace_names};
use throng_engine::slots::{clone_warm_target, ShareRule, Slot, SLOT_MARK};
use throng_engine::tree::{hex, BaseTree, HashMemo, WorkspaceState};
use throng_engine::{CheckResult, Engine, EngineConfig, Priority};

fn write(root: &Path, rel: &str, s: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, s).unwrap();
}

/// Library source for state `k`: value() is k and there are k unit tests
/// named `t_<k>_<i>`, so a result names the code that produced it.
fn lib_for(k: u32) -> String {
    let mut s = format!("pub fn value() -> u32 {{\n    {k}\n}}\n\n#[cfg(test)]\nmod tests {{\n");
    for i in 0..k {
        s.push_str(&format!("    #[test]\n    fn t_{k}_{i}() {{\n        assert_eq!(super::value(), {k});\n    }}\n"));
    }
    s.push_str("}\n");
    s
}

fn tiny_crate(root: &Path, k: u32) {
    write(root, "Cargo.toml", "[package]\nname = \"tiny\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\n");
    write(root, "src/lib.rs", &lib_for(k));
    write(root, "tests/it.rs", "#[test]\nfn it_sees_the_lib() {\n    assert!(tiny::value() > 0);\n}\n");
}

fn engine_in(data: &Path, slots: usize) -> Engine {
    let mut cfg = EngineConfig::default_in(data.to_path_buf());
    cfg.slots_per_project = slots;
    cfg.persist_cache = false;
    Engine::new(cfg)
}

fn describe(r: &CheckResult) -> String {
    let mut s = format!("{} [state {}]\n", r.summary, r.state_id);
    for u in &r.units {
        let tail: Vec<&str> = u.output.lines().rev().take(25).collect();
        s.push_str(&format!("--- {} exit {} ran_for {}\n{}\n", u.unit, u.exit_code, u.ran_for, tail.into_iter().rev().collect::<Vec<_>>().join("\n")));
    }
    s
}

/// `r` is the result of state `k` (`st`) and of no other state in `all`.
fn assert_belongs(r: &CheckResult, k: u32, st: &WorkspaceState, all: &[u32]) {
    assert_eq!(r.state_id, hex(&st.id())[..16], "result carries another state's id\n{}", describe(r));
    assert!(r.ok, "state {k} should pass\n{}", describe(r));
    assert_eq!(r.counts().passed, k + 1, "state {k}: {k} lib tests + 1 integration test\n{}", describe(r));
    let lib = r.units.iter().find(|u| u.unit == "lib").unwrap_or_else(|| panic!("no lib unit\n{}", describe(r)));
    assert!(lib.output.contains(&format!("t_{k}_0")), "lib output is not from state {k}\n{}", describe(r));
    for j in all.iter().filter(|j| **j != k) {
        assert!(!lib.output.contains(&format!("t_{j}_")), "state {k} ran state {j}'s binary\n{}", describe(r));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_states_on_a_fresh_project_each_get_their_own_result() {
    let repo = tempfile::tempdir().unwrap();
    tiny_crate(repo.path(), 1);
    let data = tempfile::tempdir().unwrap();
    let engine = engine_in(data.path(), 3);
    // Fresh project: no warm-up has run, no model, no warm slot yet.
    let project = engine.open_project(repo.path(), "tiny").unwrap();
    assert!(project.model().is_none());
    let base = WorkspaceState::new(project.base.clone());
    let all = [1u32, 2, 3, 4, 5];
    let states: Vec<(u32, WorkspaceState)> = all.iter().map(|&k| (k, if k == 1 { base.clone() } else { base.with_file("src/lib.rs", lib_for(k).into_bytes()) })).collect();
    let roles: [(&str, Priority); 5] = [
        ("baseline", Priority::Speculative),
        ("lead", Priority::Speculative),
        ("session", Priority::Blocking),
        ("w1", Priority::Blocking),
        ("w2", Priority::Speculative),
    ];

    for round in 0..3 {
        // Unrelated speculative work competes for the same slots; the second
        // pre-check cancels the first.
        engine.speculate(&project, &base.with_file("src/lib.rs", lib_for(6).into_bytes()), "spec");
        engine.speculate(&project, &base.with_file("src/lib.rs", lib_for(7).into_bytes()), "spec");
        let mut tasks = Vec::new();
        for (i, (k, st)) in states.iter().enumerate() {
            // Rotate who asks for which state, and force re-runs in round 1 so
            // slots are reused for different states than before.
            let (agent, prio) = roles[(i + round) % roles.len()];
            let (e, p, st, k) = (engine.clone(), project.clone(), st.clone(), *k);
            tasks.push(tokio::spawn(async move { (k, e.check(&p, &st, "test", agent, prio, round == 1).await) }));
        }
        for t in tasks {
            let (k, r) = t.await.unwrap();
            let r = r.unwrap_or_else(|e| panic!("round {round}, state {k}: {e:#}"));
            let st = &states.iter().find(|s| s.0 == k).unwrap().1;
            assert_belongs(&r, k, st, &all);
        }
    }
    assert!(project.slots_created() <= 3, "slot pool grew past its limit: {}", project.slots_created());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_reopened_project_shares_its_slots_and_never_mixes_states() {
    let repo = tempfile::tempdir().unwrap();
    tiny_crate(repo.path(), 1);
    let data = tempfile::tempdir().unwrap();
    let engine = engine_in(data.path(), 2);
    let p1 = engine.open_project(repo.path(), "tiny").unwrap();
    let s1 = WorkspaceState::new(p1.base.clone());
    let r = engine.check(&p1, &s1, "test", "a", Priority::Blocking, false).await.unwrap();
    assert_belongs(&r, 1, &s1, &[1, 2, 3, 4, 5]);

    // The user edits the repo: a new base for the same folder, so the same
    // slot folders. Both projects must draw on one pool.
    write(repo.path(), "src/lib.rs", &lib_for(2));
    let p2 = engine.open_project(repo.path(), "tiny").unwrap();
    assert_ne!(p1.base.id, p2.base.id);
    assert_eq!(p1.slots_created(), p2.slots_created(), "re-opened project must share the slot pool");
    let s2 = WorkspaceState::new(p2.base.clone());
    let jobs: Vec<(u32, std::sync::Arc<throng_engine::Project>, WorkspaceState, &str, Priority)> = vec![
        (3, p1.clone(), s1.with_file("src/lib.rs", lib_for(3).into_bytes()), "old-session", Priority::Blocking),
        (2, p2.clone(), s2.clone(), "baseline", Priority::Speculative),
        (4, p2.clone(), s2.with_file("src/lib.rs", lib_for(4).into_bytes()), "session", Priority::Blocking),
        (5, p1.clone(), s1.with_file("src/lib.rs", lib_for(5).into_bytes()), "old-lead", Priority::Speculative),
    ];
    let mut tasks = Vec::new();
    for (k, p, st, agent, prio) in jobs {
        let e = engine.clone();
        tasks.push(tokio::spawn(async move {
            let r = e.check(&p, &st, "test", agent, prio, false).await;
            (k, st, r)
        }));
    }
    for t in tasks {
        let (k, st, r) = t.await.unwrap();
        assert_belongs(&r.unwrap(), k, &st, &[1, 2, 3, 4, 5]);
    }
    assert!(p2.slots_created() <= 2, "two projects on one folder made {} slots (limit 2)", p2.slots_created());

    // A state of the old base that needs src/lib.rs from disk can no longer
    // be built faithfully (the file changed): it must fail, or (if a slot
    // already holds the right bytes) pass as itself, never report other code.
    let s1_it = s1.with_file("tests/it.rs", "#[test]\nfn it_sees_the_lib() {\n    assert_eq!(tiny::value(), 1);\n}\n".into());
    let r = engine.check(&p1, &s1_it, "test", "old-lead", Priority::Blocking, false).await.unwrap();
    if r.ok {
        assert_belongs(&r, 1, &s1_it, &[1, 2, 3, 4, 5]);
    } else {
        assert!(r.units.iter().any(|u| u.output.contains("changed on disk")), "{}", describe(&r));
    }
}

#[test]
fn slot_sync_refuses_content_that_changed_under_the_state() {
    let base_dir = tempfile::tempdir().unwrap();
    std::fs::write(base_dir.path().join("a.rs"), b"one").unwrap();
    let base = BaseTree::index(base_dir.path(), &HashMemo::default()).unwrap();
    let st = WorkspaceState::new(base);
    std::fs::write(base_dir.path().join("a.rs"), b"two").unwrap();
    let slot_dir = tempfile::tempdir().unwrap();
    let err = Slot::create(0, slot_dir.path().to_path_buf(), &st).err().expect("sync must refuse changed content");
    assert!(format!("{err:#}").contains("changed on disk"), "{err:#}");
}

#[test]
fn slot_targets_from_older_engines_are_discarded() {
    let base_dir = tempfile::tempdir().unwrap();
    std::fs::write(base_dir.path().join("a.rs"), b"one").unwrap();
    let st = WorkspaceState::new(BaseTree::index(base_dir.path(), &HashMemo::default()).unwrap());
    let root = tempfile::tempdir().unwrap();
    write(root.path(), "target/debug/build/tiny/h/out/tiny-h.exe", "maybe linked to another slot");
    let slot = Slot::create(1, root.path().to_path_buf(), &st).unwrap();
    assert!(!slot.target.join("debug").exists(), "unmarked target dir must be discarded");
    assert!(slot.target.join(SLOT_MARK).exists());
    write(root.path(), "target/debug/build/tiny/h/out/tiny-h.exe", "built by this engine");
    let slot = Slot::create(1, root.path().to_path_buf(), &st).unwrap();
    assert!(slot.target.join("debug/build/tiny/h/out/tiny-h.exe").exists(), "marked target dir is kept warm");
}

#[test]
fn warm_clone_shares_external_artifacts_only() {
    let t = tempfile::tempdir().unwrap();
    let tpl = t.path().join("template");
    for f in [
        // cargo 1.9x build-dir layout
        "debug/build/tiny/h1/out/tiny-h1.exe",
        "debug/build/tiny/h1/fingerprint/lib-tiny",
        "debug/build/my-app/h2/out/my_app-h2.exe",
        "debug/build/anyhow/h3/out/libanyhow-h3.rlib",
        "debug/build/anyhow/h3/fingerprint/lib-anyhow",
        "debug/build/mystery/h4/out/x",
        // older deps/ + .fingerprint/ layout
        "debug/deps/libtiny-1.rlib",
        "debug/deps/tiny-1.exe",
        "debug/deps/libanyhow-2.rlib",
        "debug/deps/unknown-3.rlib",
        "debug/.fingerprint/tiny-1/lib-tiny",
        "debug/.fingerprint/anyhow-2/lib-anyhow",
        "debug/incremental/anyhow-2/s",
    ] {
        write(&tpl, f, f);
    }
    let rule = ShareRule {
        local: ["tiny", "my-app", "my_app"].iter().map(|s| s.to_string()).collect(),
        external: ["anyhow"].iter().map(|s| s.to_string()).collect(),
    };
    let dest = t.path().join("slot1");
    clone_warm_target(&tpl, &dest, &rule).unwrap();
    for shared in ["debug/build/anyhow/h3/out/libanyhow-h3.rlib", "debug/build/anyhow/h3/fingerprint/lib-anyhow", "debug/deps/libanyhow-2.rlib", "debug/.fingerprint/anyhow-2/lib-anyhow"] {
        assert!(dest.join(shared).exists(), "{shared} should be shared");
    }
    for own in [
        "debug/build/tiny",
        "debug/build/my-app",
        "debug/build/mystery",
        "debug/deps/libtiny-1.rlib",
        "debug/deps/tiny-1.exe",
        "debug/deps/unknown-3.rlib",
        "debug/.fingerprint/tiny-1",
        "debug/incremental",
    ] {
        assert!(!dest.join(own).exists(), "{own} must not be shared with another slot");
    }
}

#[test]
fn share_rule_comes_from_the_build_and_the_manifests() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "Cargo.toml", "[workspace]\nmembers = [\"app\"]\n");
    write(dir.path(), "app/Cargo.toml", "[package]\nname = \"my-app\"\nversion = \"0.1.0\"\n\n[[bin]]\nname = \"helper\"\npath = \"src/helper.rs\"\n");
    write(dir.path(), "app/src/lib.rs", "");
    write(dir.path(), "app/tests/smoke.rs", "");
    write(dir.path(), "app/tests/big/main.rs", "");
    write(dir.path(), "app/src/bin/tool.rs", "");
    let st = WorkspaceState::new(BaseTree::index(dir.path(), &HashMemo::default()).unwrap());
    let names = workspace_names(&st);
    for n in ["my-app", "helper", "smoke", "big", "tool"] {
        assert!(names.contains(n), "{n} missing from {names:?}");
    }
    let lines: Vec<String> = vec![
        r#"{"reason":"compiler-artifact","package_id":"registry+https://github.com/rust-lang/crates.io-index#proc-macro2@1.0.86","target":{"kind":["lib"],"name":"proc_macro2","src_path":"/r/lib.rs"},"profile":{"test":false},"filenames":[],"executable":null}"#.into(),
        r#"{"reason":"compiler-artifact","package_id":"registry+https://github.com/rust-lang/crates.io-index#proc-macro2@1.0.86","target":{"kind":["custom-build"],"name":"build-script-build","src_path":"/r/build.rs"},"profile":{"test":false},"filenames":[],"executable":null}"#.into(),
        r#"{"reason":"compiler-artifact","package_id":"path+file:///w/app#my-app@0.1.0","target":{"kind":["lib"],"name":"my_app","src_path":"/w/app/src/lib.rs"},"profile":{"test":true},"filenames":[],"executable":"/w/t/my_app-1.exe"}"#.into(),
    ];
    let rule = share_rule(&parse_artifacts(&lines), &st);
    let external: BTreeSet<&str> = rule.external.iter().map(|s| s.as_str()).collect();
    assert!(external.contains("proc-macro2") && external.contains("proc_macro2"), "{external:?}");
    assert!(!external.contains("build-script-build"), "{external:?}");
    assert!(rule.local.contains("my-app") && rule.local.contains("my_app"));
    assert!(rule.shareable("proc-macro2") && rule.shareable("libproc_macro2-9.rlib"));
    assert!(!rule.shareable("my-app") && !rule.shareable("my_app-1.exe") && !rule.shareable("smoke-2.exe"));
}
