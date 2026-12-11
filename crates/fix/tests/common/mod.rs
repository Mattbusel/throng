//! Test doubles: a GitHub that records calls, and a local bare repository
//! standing in for the PR's head repository (file:// clone and push).

#![allow(dead_code)]

use anyhow::Result;
use async_trait::async_trait;
use parking_lot::Mutex;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use throng_fix::billing::{Meter, MeterOutcome};
use throng_fix::config::Config;
use throng_fix::github::{FailedCheck, GitHub, PullRequest, Token};
use throng_fix::webhook::Job;

pub fn sh(dir: &Path, args: &[&str]) -> String {
    let o = Command::new("git").args(args).current_dir(dir).output().unwrap();
    assert!(o.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stdout).trim().to_string()
}

pub fn write(root: &Path, rel: &str, s: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, s).unwrap();
}

/// A bare "remote" with branch `feat` whose head is built by `files`.
/// Returns (tempdir, bare path, head sha).
pub fn remote(files: &[(&str, &str)], head_msg: &str) -> (tempfile::TempDir, PathBuf, String) {
    let t = tempfile::tempdir().unwrap();
    let bare = t.path().join("origin.git");
    let seed = t.path().join("seed");
    std::fs::create_dir_all(&seed).unwrap();
    sh(t.path(), &["init", "--quiet", "--bare", bare.to_str().unwrap()]);
    sh(&seed, &["init", "--quiet", "-b", "feat"]);
    for (p, c) in files {
        write(&seed, p, c);
    }
    sh(&seed, &["add", "-A"]);
    sh(&seed, &["-c", "user.name=dev", "-c", "user.email=dev@example.com", "commit", "--quiet", "-m", head_msg]);
    sh(&seed, &["push", "--quiet", bare.to_str().unwrap(), "feat"]);
    let sha = sh(&seed, &["rev-parse", "HEAD"]);
    (t, bare, sha)
}

pub fn branch_head(bare: &Path) -> String {
    sh(bare, &["rev-parse", "refs/heads/feat"])
}

#[derive(Default)]
pub struct FakeGitHub {
    pub pr: Mutex<Option<PullRequest>>,
    pub comments: Mutex<Vec<String>>,
    pub logs: Mutex<String>,
}

impl FakeGitHub {
    pub fn new(bare: &Path, sha: &str) -> Arc<FakeGitHub> {
        let g = FakeGitHub::default();
        *g.pr.lock() = Some(PullRequest {
            number: 5,
            state: "open".into(),
            head_sha: sha.into(),
            head_ref: "feat".into(),
            head_clone_url: format!("file://{}", bare.display()),
            head_repo: "acme/demo".into(),
            base_repo: "acme/demo".into(),
        });
        *g.logs.lock() = "2026-12-01T10:00:00Z ##[error]check.sh: value.txt must contain 2\n2026-12-01T10:00:01Z ##[error]Process completed with exit code 1.\n".into();
        Arc::new(g)
    }
}

#[async_trait]
impl GitHub for FakeGitHub {
    async fn installation_token(&self, _: u64) -> Result<Token> {
        Ok(Token("ghs_fake_installation_token_for_tests".into()))
    }
    async fn pull_request(&self, _: &Token, _: &str, _: &str, _: u64) -> Result<PullRequest> {
        Ok(self.pr.lock().clone().unwrap())
    }
    async fn failed_checks(&self, _: &Token, _: &str, _: &str, _: &str) -> Result<Vec<FailedCheck>> {
        Ok(vec![FailedCheck { id: 7, name: "test".into(), actions_job: true }])
    }
    async fn job_logs(&self, _: &Token, _: &str, _: &str, _: u64) -> Result<String> {
        Ok(self.logs.lock().clone())
    }
    async fn comment(&self, _: &Token, _: &str, _: &str, _: u64, body: &str) -> Result<()> {
        self.comments.lock().push(body.to_string());
        Ok(())
    }
}

#[derive(Default)]
pub struct CountingMeter {
    pub reports: Mutex<Vec<(u64, String)>>,
}

#[async_trait]
impl Meter for CountingMeter {
    async fn report_fix(&self, inst: u64, sha: &str) -> Result<MeterOutcome> {
        self.reports.lock().push((inst, sha.to_string()));
        Ok(MeterOutcome::Logged)
    }
}

pub fn config(data: &Path, dry_run: bool) -> Config {
    let mut c = Config::parse("[github]\napp_id = 999\nprivate_key_path = \"/dev/null\"\n").unwrap();
    c.data_dir = data.to_path_buf();
    c.dry_run = dry_run;
    c.fix.test_timeout_secs = 120;
    c
}

pub fn job(sha: &str) -> Job {
    Job { installation_id: 42, owner: "acme".into(), repo: "demo".into(), pr_number: 5, head_sha: sha.into(), check_run_id: 7, check_name: "test".into() }
}
