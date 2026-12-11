#![allow(dead_code)]
//! Shared helpers for integration tests.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

pub fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

/// Recursively copy a directory tree.
pub fn copy_dir(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).unwrap();
    for e in fs::read_dir(src).unwrap() {
        let e = e.unwrap();
        let to = dst.join(e.file_name());
        if e.file_type().unwrap().is_dir() {
            copy_dir(&e.path(), &to);
        } else {
            fs::copy(e.path(), &to).unwrap();
        }
    }
}

/// Copy a fixture into a fresh temp dir.
pub fn temp_fixture(name: &str) -> tempfile::TempDir {
    let t = tempfile::tempdir().unwrap();
    copy_dir(&fixture(name), t.path());
    t
}

pub fn write(root: &Path, rel: &str, content: &str) {
    let p = root.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, content).unwrap();
}

/// Run git in `dir` with a throwaway identity; panics on failure.
pub fn git(dir: &Path, args: &[&str]) {
    let st = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=agentguard-test",
            "-c",
            "user.email=test@invalid",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        st.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&st.stderr)
    );
}

pub fn git_init(dir: &Path) {
    git(dir, &["init", "-q", "-b", "main"]);
}

pub fn commit_all(dir: &Path, msg: &str) {
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "--allow-empty", "-m", msg]);
}

/// Obviously fake, detector-matching secrets, assembled at runtime so no
/// contiguous secret-looking literal exists in the repository.
pub mod fake {
    const BODY: &str = "FAKEfake0123456789abcdefGHIJKLmnopqrSTUVwxyz";

    pub fn anthropic() -> String {
        format!("{}{}{}", "sk-", "ant-api03-", BODY)
    }
    pub fn github() -> String {
        format!("{}{}", "gh", "p_") + BODY
    }
    pub fn openai() -> String {
        format!("{}{}{}", "sk-", "proj-", BODY)
    }
    pub fn slack() -> String {
        format!("{}{}", "xox", "b-1234567-") + BODY
    }
    /// High-entropy value for generic key/value detection.
    pub fn generic() -> String {
        ["q8Zr", "2LmX", "4vT9", "pWc7", "Kd3N", "FAKE"].concat()
    }
}
