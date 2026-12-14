//! Regressions found running `throng check` on real projects (Dec 14 2026):
//! a binary-only crate with a path-dependency library got a `doc` unit that
//! failed ("no library targets") while `cargo test` passed; a Node project's
//! slot had no `node_modules`, so `npm test` (vitest) failed with no output.

use std::path::Path;
use throng_engine::tree::{BaseTree, HashMemo, WorkspaceState};
use throng_engine::{link_dependency_dirs, CheckResult, Engine, EngineConfig, Priority};

fn write(root: &Path, rel: &str, s: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, s).unwrap();
}

fn have(cmd: &str, arg: &str) -> bool {
    let ok = std::process::Command::new(cmd).arg(arg).output().map(|o| o.status.success()).unwrap_or(false);
    if !ok {
        println!("skipped: {cmd} is not available");
    }
    ok
}

fn dump(r: &CheckResult) -> String {
    format!("{}\n{}", r.summary, r.units.iter().map(|u| format!("[{}] ok={} {}", u.unit, u.ok, u.output)).collect::<Vec<_>>().join("\n"))
}

async fn check(repo: &Path, profile: &str) -> CheckResult {
    let data = tempfile::tempdir().unwrap();
    let engine = Engine::new(EngineConfig::default_in(data.path().to_path_buf()));
    let project = engine.open_project(repo, "reg").unwrap();
    let base = BaseTree::index(repo, &HashMemo::default()).unwrap();
    engine.check(&project, &WorkspaceState::new(base), profile, "gate", Priority::Blocking, false).await.unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_binary_only_crate_with_a_path_dependency_has_no_doc_unit() {
    if !have("cargo", "--version") {
        return;
    }
    let repo = tempfile::tempdir().unwrap();
    let root = repo.path();
    write(
        root,
        "Cargo.toml",
        "[package]\nname = \"actor\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[[bin]]\nname = \"actor\"\npath = \"src/main.rs\"\n\n[dependencies]\nhelper = { path = \"helper\" }\n",
    );
    write(root, "src/main.rs", "fn main() { println!(\"{}\", helper::one()); }\n#[cfg(test)]\nmod t { #[test] fn one() { assert_eq!(helper::one(), 1); } }\n");
    write(root, "helper/Cargo.toml", "[package]\nname = \"helper\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    write(root, "helper/src/lib.rs", "pub fn one() -> i32 { 1 }\n");
    let r = check(root, "test").await;
    assert!(r.ok, "{}", dump(&r));
    assert!(!r.units.iter().any(|u| u.unit == "doc"), "{}", dump(&r));
    assert_eq!(r.counts().passed, 1, "{}", dump(&r));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_library_crate_keeps_its_doc_unit() {
    if !have("cargo", "--version") {
        return;
    }
    let repo = tempfile::tempdir().unwrap();
    let root = repo.path();
    write(root, "Cargo.toml", "[package]\nname = \"lib1\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    write(root, "src/lib.rs", "/// ```\n/// assert_eq!(lib1::two(), 2);\n/// ```\npub fn two() -> i32 { 2 }\n");
    let r = check(root, "test").await;
    assert!(r.ok, "{}", dump(&r));
    assert!(r.units.iter().any(|u| u.unit == "doc" && u.ok), "{}", dump(&r));
}

#[test]
fn node_modules_are_linked_into_a_slot_and_a_missing_install_is_named() {
    let repo = tempfile::tempdir().unwrap();
    let slot = tempfile::tempdir().unwrap();
    write(repo.path(), "package.json", "{}");
    write(repo.path(), "node_modules/dep/index.js", "module.exports = 1;\n");
    write(repo.path(), "web/package.json", "{}");
    write(slot.path(), "package.json", "{}");
    write(slot.path(), "web/package.json", "{}");
    let l = link_dependency_dirs(repo.path(), slot.path());
    assert_eq!(l.linked, vec!["node_modules".to_string()]);
    assert_eq!(l.missing_node_modules, vec!["web".to_string()]);
    assert_eq!(std::fs::read_to_string(slot.path().join("node_modules/dep/index.js")).unwrap(), "module.exports = 1;\n");
    // A second call keeps the link.
    assert!(link_dependency_dirs(repo.path(), slot.path()).linked.is_empty());
    // Paths written with forward slashes (a `--data-dir C:/...` argument) link too.
    let slot2 = tempfile::tempdir().unwrap();
    write(slot2.path(), "package.json", "{}");
    let fwd = |p: &Path| std::path::PathBuf::from(p.to_string_lossy().replace('\\', "/"));
    assert_eq!(link_dependency_dirs(&fwd(repo.path()), &fwd(slot2.path())).linked, vec!["node_modules".to_string()]);
    assert!(slot2.path().join("node_modules/dep/index.js").is_file());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_npm_test_script_sees_the_installed_node_modules() {
    if !have("node", "--version") || !have(if cfg!(windows) { "npm.cmd" } else { "npm" }, "--version") {
        return;
    }
    let repo = tempfile::tempdir().unwrap();
    let root = repo.path();
    // A test runner that lives only in node_modules, as vitest does.
    write(root, "package.json", r#"{"name":"n","version":"1.0.0","scripts":{"test":"node node_modules/runner/run.js"}}"#);
    write(
        root,
        "node_modules/runner/run.js",
        "const add = require('../../add.js');\nif (add(1, 2) !== 3) { console.log('Tests  1 failed (1)'); process.exit(1); }\nconsole.log('Tests  1 passed (1)');\n",
    );
    write(root, "add.js", "module.exports = (a, b) => a + b;\n");
    let r = check(root, "test").await;
    assert!(r.ok, "{}", dump(&r));
    assert!(r.units[0].output.contains("1 passed"), "{}", dump(&r));
}

/// A data dir outside the user profile (C:\work, as benchmark and CI setups
/// use) inherits only Modify, not WRITE_OWNER; jobs there found no writable
/// temp dir and every Python check failed before its tests ran.
#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn jobs_can_write_temp_under_a_data_dir_outside_the_profile() {
    if !have("python", "--version") {
        return;
    }
    let base = std::path::PathBuf::from(format!("C:\\throng-reg-{}", std::process::id()));
    if std::fs::create_dir_all(&base).is_err() {
        println!("skipped: cannot create a folder at C:\\");
        return;
    }
    let repo = base.join("repo");
    write(&repo, "pyproject.toml", "[tool.pytest.ini_options]\n");
    write(&repo, "tests/test_tmp.py", "import tempfile\n\ndef test_tmp():\n    with tempfile.NamedTemporaryFile() as f:\n        f.write(b'x')\n");
    let mut cfg = EngineConfig::default_in(base.join("data"));
    cfg.sandbox = Some(throng_engine::sandbox::Level::Standard);
    let engine = Engine::new(cfg);
    let project = engine.open_project(&repo, "reg").unwrap();
    let state = WorkspaceState::new(BaseTree::index(&repo, &HashMemo::default()).unwrap());
    let r = engine.check(&project, &state, "test", "gate", Priority::Blocking, false).await.unwrap();
    let ok = r.ok;
    let text = dump(&r);
    drop(engine);
    let _ = std::process::Command::new("cmd").args(["/C", "rmdir", "/S", "/Q"]).arg(&base).status();
    if text.contains("No module named pytest") {
        println!("skipped: pytest is not installed");
        return;
    }
    assert!(ok, "{text}");
}
