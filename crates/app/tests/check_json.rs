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
