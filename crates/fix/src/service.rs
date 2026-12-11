//! The pipeline for one job: failed check on a PR -> clone the head -> read
//! the failing logs -> N parallel Throng attempts -> rerun the full suite ->
//! push only if it passes, else post a free diagnosis.

use crate::billing::Meter;
use crate::config::{Config, RepoConfig};
use crate::fixer::{FixReport, FixRequest, Fixer};
use crate::github::{GitHub, PullRequest, Token};
use crate::usage::Usage;
use crate::webhook::Job;
use crate::{git, logs, testcmd};
use anyhow::{Context, Result};
use parking_lot::Mutex;
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

/// The trailer on every fix commit. A head commit carrying it is never
/// worked again, so a fix that still fails cannot start a loop.
pub const TRAILER: &str = "Throng-Fix-Attempt:";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// A fix was pushed (or would have been, in dry run).
    Pushed { sha: String, dry_run: bool },
    /// No passing fix; a diagnosis was posted (or logged in dry run).
    Diagnosed { reason: String },
    /// Nothing to do (stale head, closed PR, disabled, capped, own commit ...).
    Skipped(String),
}

pub struct Service {
    pub cfg: Config,
    pub gh: Arc<dyn GitHub>,
    pub fixer: Arc<dyn Fixer>,
    pub usage: Arc<Usage>,
    pub meter: Arc<dyn Meter>,
    in_flight: Mutex<HashSet<String>>,
    slots: tokio::sync::Semaphore,
}

/// Remove the key from the in-flight set however the job ends.
struct InFlight<'a>(&'a Service, String);
impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        self.0.in_flight.lock().remove(&self.1);
    }
}

impl Service {
    pub fn new(cfg: Config, gh: Arc<dyn GitHub>, fixer: Arc<dyn Fixer>, usage: Arc<Usage>, meter: Arc<dyn Meter>) -> Service {
        let n = cfg.fix.max_concurrent_jobs.max(1);
        Service { cfg, gh, fixer, usage, meter, in_flight: Mutex::new(HashSet::new()), slots: tokio::sync::Semaphore::new(n) }
    }

    /// Work one job. Duplicate deliveries for a head already being worked
    /// are skipped.
    pub async fn handle(&self, job: &Job) -> Result<Outcome> {
        let key = format!("{}#{}", job.key(), job.pr_number);
        if !self.in_flight.lock().insert(key.clone()) {
            return Ok(Outcome::Skipped("already working on this head".into()));
        }
        let _guard = InFlight(self, key);
        let _slot = self.slots.acquire().await?;
        let token = self.gh.installation_token(job.installation_id).await.context("installation token")?;
        let pr = self.gh.pull_request(&token, &job.owner, &job.repo, job.pr_number).await?;
        if pr.state != "open" {
            return Ok(Outcome::Skipped(format!("PR is {}", pr.state)));
        }
        if pr.head_sha != job.head_sha {
            return Ok(Outcome::Skipped("PR head moved on; the newer head gets its own checks".into()));
        }
        let work = tempfile::Builder::new().prefix("job-").tempdir_in(self.ensure_dir("work")?)?;
        let dir = work.path().join("repo");
        git::clone_at(&pr.head_clone_url, &pr.head_ref, &pr.head_sha, &dir, Some(&token))?;
        if git::head_message(&dir)?.contains(TRAILER) {
            return Ok(Outcome::Skipped("head is a Throng Fix commit; not retrying our own fix".into()));
        }
        let repo_cfg = RepoConfig::read(&dir).unwrap_or_else(|e| {
            tracing::warn!("ignoring bad .github/throng-fix.toml: {e:#}");
            RepoConfig { enabled: true, ..Default::default() }
        });
        if !repo_cfg.enabled {
            return Ok(Outcome::Skipped("disabled by .github/throng-fix.toml".into()));
        }
        let pr_id = format!("{}/{}#{}", job.owner, job.repo, job.pr_number);
        if !self.usage.take_attempt(job.installation_id, &pr_id, self.cfg.fix.max_attempts_per_pr)? {
            return Ok(Outcome::Skipped(format!("attempt cap ({}) reached for this PR", self.cfg.fix.max_attempts_per_pr)));
        }

        let log_excerpt = self.failing_logs(&token, job).await;
        let Some(test) = testcmd::resolve(&dir, repo_cfg.test.as_deref(), self.cfg.fix.default_test_command.as_deref()) else {
            let reason = "No test command: add `test = \"...\"` to `.github/throng-fix.toml`, and Throng Fix will gate every fix on it.".to_string();
            return self.diagnose(&token, job, &pr, &reason, &log_excerpt, None, None).await;
        };
        // An explicit command reaches the engine through a throng.toml that
        // is excluded from every commit.
        if test.source == testcmd::Source::RepoConfig && !dir.join("throng.toml").exists() {
            std::fs::write(dir.join("throng.toml"), format!("[check.test]\nrun = {}\ninputs = [\"**/*\"]\n", toml::Value::String(test.cmd.clone())))?;
            git::exclude(&dir, "/throng.toml")?;
        }
        let timeout = Duration::from_secs(self.cfg.fix.test_timeout_secs);

        let base = testcmd::run(&dir, &test.cmd, timeout).await?;
        if base.passed {
            let reason = format!(
                "`{}` passes on this commit in Throng Fix's sandbox, so the failure in **{}** looks environmental (secrets, services, OS, flakiness) rather than a code fault. No change was made.",
                test.cmd, job.check_name
            );
            return self.diagnose(&token, job, &pr, &reason, &log_excerpt, None, None).await;
        }
        let excerpt = if log_excerpt.trim().is_empty() { logs::excerpt(&base.output, self.cfg.fix.log_excerpt_bytes) } else { log_excerpt.clone() };

        let req = FixRequest {
            workdir: dir.clone(),
            check_name: job.check_name.clone(),
            log_excerpt: excerpt.clone(),
            test: test.clone(),
            attempts: self.cfg.fix.attempts,
            writable: repo_cfg.writable.clone(),
        };
        let report = match self.fixer.attempt(&req).await {
            Ok(r) => r,
            Err(e) => FixReport { summary: format!("the fix attempts could not run: {e:#}"), attempts: self.cfg.fix.attempts, ..Default::default() },
        };
        if !report.applied || git::changed_paths(&dir)?.is_empty() {
            let reason = format!("None of the {} parallel attempts produced a change that passes `{}`.", report.attempts.max(self.cfg.fix.attempts), test.cmd);
            return self.diagnose(&token, job, &pr, &reason, &excerpt, Some(&report), report.patch.as_deref()).await;
        }

        // Independent of the engine's verdict: the full suite, as the repo
        // runs it, on exactly the tree that would be committed.
        let full = testcmd::run(&dir, &test.cmd, timeout).await?;
        if !full.passed {
            let patch = git::diff(&dir).ok();
            let reason = format!("A candidate fix passed the attempt gate but the full suite (`{}`) still fails, so nothing was pushed.\n\n```\n{}\n```", test.cmd, logs::excerpt(&full.output, 4000));
            return self.diagnose(&token, job, &pr, &reason, &excerpt, Some(&report), patch.as_deref()).await;
        }

        let stat = git::diff_stat(&dir)?;
        let msg = format!("Fix failing check: {}\n\n{}\n\nVerified with `{}` before pushing.\n\n{} {}", job.check_name, logs::clip_tail(&report.summary, 2000), test.cmd, TRAILER, job.check_run_id);
        let sha = git::commit_all(&dir, &self.cfg.github.commit_name, &self.cfg.github.commit_email, &msg)?;
        if pr.is_fork() {
            // An installation token cannot push to someone else's fork.
            let patch = git::diff_against_parent(&dir).ok();
            let reason = "A fix passes the full suite, but this PR's branch is in a fork the App cannot push to. The verified patch is below; apply it with `git apply`.".to_string();
            return self.diagnose(&token, job, &pr, &reason, &excerpt, Some(&report), patch.as_deref()).await;
        }
        if self.cfg.dry_run {
            tracing::info!(pr = %pr_id, %sha, "dry run: would push fix\n{stat}");
            return Ok(Outcome::Pushed { sha, dry_run: true });
        }
        git::push(&dir, &pr.head_clone_url, &pr.head_ref, Some(&token)).context("push (the branch may have moved)")?;
        let n = self.usage.record_fix(job.installation_id, &pr_id, &sha)?;
        if let Err(e) = self.meter.report_fix(job.installation_id, &sha).await {
            tracing::warn!("metering failed (fix still counted locally): {e:#}");
        }
        let body = format!(
            "**Throng Fix** pushed {sha} to fix **{check}**.\n\n{summary}\n\nThe full suite (`{cmd}`) passed on this exact commit before it was pushed. ({n} passing fix{s} for this installation.)\n\n```\n{stat}\n```",
            check = job.check_name,
            summary = logs::clip_tail(&report.summary, 2000),
            cmd = test.cmd,
            s = if n == 1 { "" } else { "es" }
        );
        if let Err(e) = self.gh.comment(&token, &job.owner, &job.repo, job.pr_number, &body).await {
            tracing::warn!("fix pushed but the comment failed: {e:#}");
        }
        Ok(Outcome::Pushed { sha, dry_run: false })
    }

    fn ensure_dir(&self, sub: &str) -> Result<std::path::PathBuf> {
        let d = self.cfg.data_dir.join(sub);
        std::fs::create_dir_all(&d)?;
        Ok(d)
    }

    /// Excerpts of every failing Actions job on the head (the triggering one first).
    async fn failing_logs(&self, token: &Token, job: &Job) -> String {
        let mut checks = self.gh.failed_checks(token, &job.owner, &job.repo, &job.head_sha).await.unwrap_or_default();
        checks.sort_by_key(|c| c.id != job.check_run_id);
        let mut out = String::new();
        let per = self.cfg.fix.log_excerpt_bytes / checks.len().clamp(1, 3);
        for c in checks.iter().filter(|c| c.actions_job).take(3) {
            match self.gh.job_logs(token, &job.owner, &job.repo, c.id).await {
                Ok(raw) => out.push_str(&format!("=== {} ===\n{}\n", c.name, logs::excerpt(&raw, per))),
                Err(e) => tracing::warn!("logs for {}: {e:#}", c.name),
            }
        }
        out
    }

    #[allow(clippy::too_many_arguments)]
    async fn diagnose(&self, token: &Token, job: &Job, pr: &PullRequest, reason: &str, log: &str, report: Option<&FixReport>, patch: Option<&str>) -> Result<Outcome> {
        let body = diagnosis_body(job, reason, log, report, patch);
        if self.cfg.dry_run {
            tracing::info!(pr = pr.number, "dry run: would comment\n{body}");
        } else {
            self.gh.comment(token, &job.owner, &job.repo, job.pr_number, &body).await?;
        }
        self.usage.record_diagnosis(job.installation_id)?;
        Ok(Outcome::Diagnosed { reason: reason.to_string() })
    }
}

pub fn diagnosis_body(job: &Job, reason: &str, log: &str, report: Option<&FixReport>, patch: Option<&str>) -> String {
    let mut b = format!("**Throng Fix could not push a fix for {}** (free diagnosis, not billed).\n\n{reason}\n", job.check_name);
    if let Some(r) = report {
        b.push_str(&format!("\nAttempts: {} ({} verified by the attempt gate).\n", r.attempts, r.verified_attempts));
        if !r.summary.trim().is_empty() {
            b.push_str(&format!("\n<details><summary>What the attempts found</summary>\n\n{}\n\n</details>\n", logs::clip_tail(r.summary.trim(), 3000)));
        }
    }
    if !log.trim().is_empty() {
        b.push_str(&format!("\n<details><summary>Failing log excerpt</summary>\n\n```\n{}\n```\n\n</details>\n", logs::clip_tail(log.trim(), 6000)));
    }
    if let Some(p) = patch.filter(|p| !p.trim().is_empty()) {
        b.push_str(&format!("\n<details><summary>Best candidate patch</summary>\n\n```diff\n{}\n```\n\n</details>\n", logs::clip_tail(p.trim(), 12000)));
    }
    throng_harness::redact::redact(&b).into_owned()
}
