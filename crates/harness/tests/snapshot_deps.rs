//! `throng check` snapshots the repository before checking it; installed
//! node_modules are not copied but must be reachable from the snapshot, or a
//! test runner that lives in node_modules (vitest) fails in every slot.

#[test]
fn a_snapshot_links_the_repositorys_node_modules() {
    let repo = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    std::fs::write(repo.path().join("package.json"), "{}").unwrap();
    std::fs::create_dir_all(repo.path().join("node_modules/vitest")).unwrap();
    std::fs::write(repo.path().join("node_modules/vitest/index.js"), "x").unwrap();
    let dest = throng_harness::repo::snapshot(repo.path(), data.path()).unwrap();
    assert_eq!(std::fs::read_to_string(dest.join("node_modules/vitest/index.js")).unwrap(), "x");
    // Snapshotting again keeps working with the link in place.
    let again = throng_harness::repo::snapshot(repo.path(), data.path()).unwrap();
    assert_eq!(std::fs::read_to_string(again.join("node_modules/vitest/index.js")).unwrap(), "x");
}

fn write(root: &std::path::Path, rel: &str, s: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, s).unwrap();
}

fn git(dir: &std::path::Path, args: &[&str]) -> bool {
    std::process::Command::new("git").args(args).current_dir(dir).output().map(|o| o.status.success()).unwrap_or(false)
}

/// Sphinx keeps the package its autodoc tests import in
/// `tests/roots/test-ext-autodoc/target/`. A Cargo-style "skip every target/"
/// rule left it out of the snapshot and every build slot, so 16 of 17 autodoc
/// tests failed with "No module named 'target'" (v1 dev task sphinx-8035).
/// Now a file git tracks is never dropped (a fixture force-added under an
/// ignored pattern included), build output is left out only beside its
/// manifest, and the engine's slot, which has no git, gets every file of the
/// snapshot and never reports one a command did not touch as deleted.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sphinx_fixture_named_target_and_tracked_files_reach_the_build_slot() {
    use throng_engine::tree::WorkspaceState;
    use throng_engine::{Engine, EngineConfig};
    let repo = tempfile::tempdir().unwrap();
    let r = repo.path();
    if !git(r, &["init", "-q"]) {
        assert!(std::env::var_os("CI").is_none(), "CI must have git");
        return;
    }
    write(r, "setup.py", "from setuptools import setup\n");
    write(r, ".gitignore", "*.log\nbuild/\n");
    write(r, "tests/roots/test-ext-autodoc/conf.py", "extensions = ['sphinx.ext.autodoc']\n");
    write(r, "tests/roots/test-ext-autodoc/target/__init__.py", "FIXTURE = 1\n");
    write(r, "tests/data/expected.log", "tracked fixture\n");
    write(r, "debug.log", "untracked noise\n");
    write(r, "tools/fast/Cargo.toml", "[package]\nname = \"fast\"\n");
    write(r, "tools/fast/target/debug/junk.rlib", "build output");
    // The helper crate's build output is never added: it stays untracked.
    assert!(git(r, &["add", "setup.py", ".gitignore", "tests/roots", "tools/fast/Cargo.toml"]));
    assert!(git(r, &["add", "-f", "tests/data/expected.log"]));
    let data = tempfile::tempdir().unwrap();
    let dest = throng_harness::repo::snapshot(r, data.path()).unwrap();
    let engine = Engine::new(EngineConfig::default_in(data.path().join("engine")));
    let project = engine.open_project(&dest, "sphinx-like").unwrap();
    let files: Vec<&String> = project.base.files.keys().collect();
    for keep in ["tests/roots/test-ext-autodoc/target/__init__.py", "tests/data/expected.log", "setup.py"] {
        assert!(project.base.files.contains_key(keep), "{keep} must be in the engine's snapshot: {files:?}");
    }
    assert!(!files.iter().any(|f| *f == "debug.log" || f.starts_with("tools/fast/target/")), "{files:?}");
    let cmd = if cfg!(windows) {
        "type tests\\roots\\test-ext-autodoc\\target\\__init__.py && type tests\\data\\expected.log"
    } else {
        "cat tests/roots/test-ext-autodoc/target/__init__.py tests/data/expected.log"
    };
    let st = WorkspaceState::new(project.base.clone());
    let out = engine.run_command(&project, &st, "a1", vec![cmd.into()], std::time::Duration::from_secs(120), false).await.unwrap();
    assert_eq!(out.exit_code, 0, "{}", out.output);
    assert!(out.output.contains("FIXTURE = 1") && out.output.contains("tracked fixture"), "{}", out.output);
    assert!(out.changed_paths.is_empty(), "a command that changed nothing reported {:?}", out.changed_paths);
    // A second snapshot keeps them (it starts from the first one's list).
    let again = throng_harness::repo::snapshot(r, data.path()).unwrap();
    let p2 = engine.open_project(&again, "sphinx-like").unwrap();
    assert!(p2.base.files.contains_key("tests/data/expected.log") && p2.base.files.contains_key("tests/roots/test-ext-autodoc/target/__init__.py"));
}
