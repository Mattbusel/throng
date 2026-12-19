//! `throng check --json`: one JSON object on stdout, same exit codes as text.
//! The Claude Code and Codex Stop hooks (editors/claude-code/hooks) parse it.

use std::{fs, path::Path, process::Command};

fn run(repo: &Path, data: &Path, json: bool) -> std::process::Output {
    let mut c = Command::new(env!("CARGO_BIN_EXE_throng"));
    c.env("THRONG_HOME", data).env("THRONG_CONFIG", data.join("config.toml")).arg("check").arg("--repo").arg(repo);
    if json {
        c.arg("--json");
    }
    c.output().unwrap()
}

#[test]
fn check_json_prints_one_object_with_the_same_exit_codes() {
    let repo = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    fs::write(data.path().join("config.toml"), "").unwrap();
    let check = if cfg!(windows) { "findstr /C:x a.txt" } else { "grep -q x a.txt" };
    fs::write(repo.path().join("throng.toml"), format!("[check.test]\nrun = \"{check}\"\ninputs = [\"a.txt\"]\n")).unwrap();

    fs::write(repo.path().join("a.txt"), "x\n").unwrap();
    let pass = run(repo.path(), data.path(), true);
    assert_eq!(pass.status.code(), Some(0), "{pass:?}");
    let v: serde_json::Value = serde_json::from_slice(&pass.stdout).unwrap_or_else(|e| panic!("stdout is not one JSON object ({e}): {}", String::from_utf8_lossy(&pass.stdout)));
    assert_eq!(v["ok"], true);
    assert_eq!(v["profile"], "test");
    assert_eq!(v["source"], "configured", "a throng.toml check is configured");
    assert!(v["summary"].is_string());
    assert_eq!(v["units"][0]["ok"], true);

    fs::write(repo.path().join("a.txt"), "y\n").unwrap();
    let fail = run(repo.path(), data.path(), true);
    assert_eq!(fail.status.code(), Some(2), "{fail:?}");
    let v: serde_json::Value = serde_json::from_slice(&fail.stdout).unwrap();
    assert_eq!(v["ok"], false);
    let unit = &v["units"][0];
    assert_eq!(unit["ok"], false);
    assert!(unit["failing"].is_array(), "{unit}");
    assert!(unit["output_tail"].is_string(), "{unit}");

    // Text output is unchanged and is not JSON.
    let text = run(repo.path(), data.path(), false);
    assert_eq!(text.status.code(), Some(2));
    assert!(serde_json::from_slice::<serde_json::Value>(&text.stdout).is_err());
}

/// A Python suite of more than 50 test files: no check runs on every change.
fn large_suite(root: &Path) {
    fs::write(root.join("setup.py"), "from setuptools import setup\nsetup(name='big')\n").unwrap();
    fs::create_dir_all(root.join("tests")).unwrap();
    for i in 0..51 {
        fs::write(root.join("tests").join(format!("test_{i}.py")), "def test_ok():\n    assert True\n").unwrap();
    }
}

/// upgrade F3: `throng check` on a repository with no check says why and
/// exits 3, never a bare "not verified" or "unknown check profile" error.
/// Stop hooks still read "unknown check profile" on stderr as "no checks".
#[test]
fn no_check_says_why_and_exits_3() {
    let data = tempfile::tempdir().unwrap();
    fs::write(data.path().join("config.toml"), "").unwrap();
    let repo = tempfile::tempdir().unwrap();
    large_suite(repo.path());
    for json in [true, false] {
        let o = run(repo.path(), data.path(), json);
        assert_eq!(o.status.code(), Some(3), "{o:?}");
        let err = String::from_utf8_lossy(&o.stderr);
        assert!(err.contains("no check: the suite is too large to run on every change; set [check.test] in throng.toml"), "{err}");
        assert!(err.contains("unknown check profile"), "the Stop hook's no-checks marker: {err}");
        if json {
            let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
            assert_eq!((v["ok"].as_bool(), v["outcome"].as_str(), v["ran"].as_bool()), (Some(false), Some("unchecked"), Some(false)), "{v}");
            assert!(v["units"].as_array().is_some_and(|u| u.is_empty()), "{v}");
        }
    }
    // FV-3: only lint, build and typecheck checks: no main check either.
    let repo = tempfile::tempdir().unwrap();
    let ok = if cfg!(windows) { "cmd /C exit 0" } else { "true" };
    fs::write(repo.path().join("throng.toml"), format!("[check.lint]\nrun = \"{ok}\"\n\n[check.build]\nrun = \"{ok}\"\n")).unwrap();
    let o = run(repo.path(), data.path(), false);
    assert_eq!(o.status.code(), Some(3), "{o:?}");
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains("no check: this repository's checks (build, lint) run no tests"), "{err}");
}
