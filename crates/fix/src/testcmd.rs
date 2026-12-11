//! The repository's own full-test command: which one, and running it.

use anyhow::Result;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

/// Where the command came from (reported in diagnoses).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    /// `.github/throng-fix.toml` `test = ...`
    RepoConfig,
    /// `throng.toml` `[check.test] run = ...`
    ThrongToml,
    /// Detected from the project's files.
    Detected,
    /// The service's `fix.default_test_command`.
    ServiceDefault,
}

#[derive(Clone, Debug)]
pub struct TestCommand {
    pub cmd: String,
    pub source: Source,
}

/// Pick the command: the repo's explicit setting, then its throng.toml,
/// then what the files say (Cargo, npm, pytest, go, ...), then the service
/// default.
pub fn resolve(root: &Path, repo_cfg: Option<&str>, service_default: Option<&str>) -> Option<TestCommand> {
    if let Some(c) = repo_cfg.filter(|c| !c.trim().is_empty()) {
        return Some(TestCommand { cmd: c.to_string(), source: Source::RepoConfig });
    }
    if let Ok(t) = std::fs::read_to_string(root.join("throng.toml")) {
        if let Ok(v) = toml::from_str::<toml::Value>(&t) {
            if let Some(r) = v.get("check").and_then(|c| c.get("test")).and_then(|t| t.get("run")).and_then(|r| r.as_str()) {
                return Some(TestCommand { cmd: r.to_string(), source: Source::ThrongToml });
            }
        }
    }
    if root.join("Cargo.toml").exists() {
        return Some(TestCommand { cmd: "cargo test --workspace".into(), source: Source::Detected });
    }
    if let Some(p) = throng_engine::detect::detect_profiles(root).into_iter().find(|p| p.name == "test") {
        let cmd = std::iter::once(p.program).chain(p.args).collect::<Vec<_>>().join(" ");
        return Some(TestCommand { cmd, source: Source::Detected });
    }
    service_default.map(|c| TestCommand { cmd: c.to_string(), source: Source::ServiceDefault })
}

#[derive(Clone, Debug)]
pub struct RunResult {
    pub passed: bool,
    pub timed_out: bool,
    pub output: String,
}

/// Run `cmd` through the shell in `dir` with a time limit. Output is
/// interleaved stdout then stderr, tail-clipped.
pub async fn run(dir: &Path, cmd: &str, timeout: Duration) -> Result<RunResult> {
    let mut c = tokio::process::Command::new("sh");
    c.arg("-c").arg(cmd).current_dir(dir).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    // Never hand the service's own secrets to the code under test.
    for (k, _) in std::env::vars() {
        let u = k.to_ascii_uppercase();
        if ["KEY", "TOKEN", "SECRET", "PASSWORD", "CREDENTIAL"].iter().any(|s| u.contains(s)) {
            c.env_remove(&k);
        }
    }
    let child = c.spawn()?;
    match tokio::time::timeout(timeout, child.wait_with_output()).await {
        Ok(out) => {
            let out = out?;
            let mut text = String::from_utf8_lossy(&out.stdout).to_string();
            text.push_str(&String::from_utf8_lossy(&out.stderr));
            Ok(RunResult { passed: out.status.success(), timed_out: false, output: crate::logs::clip_tail(&text, 64_000) })
        }
        Err(_) => Ok(RunResult { passed: false, timed_out: true, output: format!("timed out after {}s", timeout.as_secs()) }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolution_order() {
        let d = tempfile::tempdir().unwrap();
        assert!(resolve(d.path(), None, None).is_none());
        assert_eq!(resolve(d.path(), None, Some("make ci")).unwrap().source, Source::ServiceDefault);
        std::fs::write(d.path().join("Cargo.toml"), "[package]\nname=\"x\"\n").unwrap();
        assert_eq!(resolve(d.path(), None, Some("make ci")).unwrap().cmd, "cargo test --workspace");
        std::fs::write(d.path().join("throng.toml"), "[check.test]\nrun = \"cargo nextest run\"\n").unwrap();
        assert_eq!(resolve(d.path(), None, None).unwrap().source, Source::ThrongToml);
        let r = resolve(d.path(), Some("just test"), None).unwrap();
        assert_eq!((r.cmd.as_str(), r.source), ("just test", Source::RepoConfig));
    }

    #[test]
    fn detects_python() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("pyproject.toml"), "[project]\nname='x'\n").unwrap();
        let r = resolve(d.path(), None, None).unwrap();
        assert_eq!(r.source, Source::Detected);
        assert!(r.cmd.contains("pytest"), "{}", r.cmd);
    }

    #[tokio::test]
    async fn runs_with_timeout_and_scrubbed_env() {
        let d = tempfile::tempdir().unwrap();
        let r = run(d.path(), "exit 0", Duration::from_secs(10)).await.unwrap();
        assert!(r.passed);
        let r = run(d.path(), "echo boom; exit 3", Duration::from_secs(10)).await.unwrap();
        assert!(!r.passed && r.output.contains("boom"));
        let r = run(d.path(), "sleep 5", Duration::from_millis(200)).await.unwrap();
        assert!(r.timed_out && !r.passed);
        // SAFETY of the check: set a key-shaped var only in this process.
        std::env::set_var("THRONG_FIX_TEST_API_KEY", "should-not-leak");
        let r = run(d.path(), "echo \"[${THRONG_FIX_TEST_API_KEY}]\"", Duration::from_secs(10)).await.unwrap();
        assert!(r.output.contains("[]"), "{}", r.output);
    }
}
