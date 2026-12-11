//! The service pipeline end to end with a local bare repo as the PR's head
//! repository and scripted fixers: push only on a passing full suite,
//! otherwise a diagnosis and an untouched branch.

mod common;

use anyhow::Result;
use async_trait::async_trait;
use common::*;
use std::sync::Arc;
use throng_fix::fixer::{FixReport, FixRequest, Fixer};
use throng_fix::service::{Outcome, Service, TRAILER};
use throng_fix::usage::Usage;

/// A failing project: check.sh wants value.txt to say 2; it says 1.
fn project() -> Vec<(&'static str, &'static str)> {
    vec![
        ("value.txt", "1\n"),
        ("check.sh", "#!/bin/sh\ngrep -qx 2 value.txt || { echo 'value.txt must contain 2'; exit 1; }\n[ ! -f broken ] || { echo 'broken file present'; exit 1; }\n"),
        (".github/throng-fix.toml", "test = \"sh check.sh\"\n"),
    ]
}

/// Writes `files` into the workdir and reports `applied`.
struct ScriptFixer {
    files: Vec<(&'static str, &'static str)>,
    applied: bool,
    patch: Option<&'static str>,
}

#[async_trait]
impl Fixer for ScriptFixer {
    async fn attempt(&self, req: &FixRequest) -> Result<FixReport> {
        assert_eq!(req.attempts, 3);
        assert_eq!(req.test.cmd, "sh check.sh");
        assert!(req.log_excerpt.contains("value.txt must contain 2"), "attempts see the failing log: {}", req.log_excerpt);
        for (p, c) in &self.files {
            write(&req.workdir, p, c);
        }
        Ok(FixReport { applied: self.applied, summary: "set value to 2".into(), attempts: 3, verified_attempts: self.applied as usize, patch: self.patch.map(String::from), ..Default::default() })
    }
}

struct Rig {
    _remote: tempfile::TempDir,
    _data: tempfile::TempDir,
    bare: std::path::PathBuf,
    sha: String,
    gh: Arc<FakeGitHub>,
    meter: Arc<CountingMeter>,
    svc: Service,
}

fn rig(files: Vec<(&'static str, &'static str)>, head_msg: &str, fixer: ScriptFixer, dry_run: bool) -> Rig {
    let (t, bare, sha) = remote(&files, head_msg);
    let data = tempfile::tempdir().unwrap();
    let gh = FakeGitHub::new(&bare, &sha);
    let meter = Arc::new(CountingMeter::default());
    let svc = Service::new(config(data.path(), dry_run), gh.clone(), Arc::new(fixer), Arc::new(Usage::in_memory()), meter.clone());
    Rig { _remote: t, _data: data, bare, sha, gh, meter, svc }
}

#[tokio::test]
async fn passing_fix_is_pushed_counted_and_metered() {
    let r = rig(project(), "feat: work", ScriptFixer { files: vec![("value.txt", "2\n")], applied: true, patch: None }, false);
    let out = r.svc.handle(&job(&r.sha)).await.unwrap();
    let Outcome::Pushed { sha, dry_run: false } = out else { panic!("{out:?}") };
    assert_eq!(branch_head(&r.bare), sha, "branch fast-forwarded to the fix");
    let msg = sh(&r.bare, &["log", "-1", "--format=%B", "refs/heads/feat"]);
    assert!(msg.contains(TRAILER) && msg.contains("Fix failing check: test"), "{msg}");
    assert_eq!(sh(&r.bare, &["rev-parse", "refs/heads/feat~1"]), r.sha, "one commit on top of the PR head");
    let files = sh(&r.bare, &["show", "--name-only", "--format=", "refs/heads/feat"]);
    assert_eq!(files, "value.txt", "only the fix; the generated throng.toml stays out");
    assert_eq!(r.svc.usage.get(42).fixes, 1);
    assert_eq!(r.meter.reports.lock().as_slice(), &[(42, sha.clone())]);
    let c = r.gh.comments.lock();
    assert_eq!(c.len(), 1);
    assert!(c[0].contains("passed on this exact commit"));
}

#[tokio::test]
async fn fix_that_fails_full_suite_is_not_pushed() {
    // Claims success (e.g. the gate ran a narrower check) but leaves the suite red.
    let r = rig(project(), "feat: work", ScriptFixer { files: vec![("value.txt", "2\n"), ("broken", "x")], applied: true, patch: None }, false);
    let out = r.svc.handle(&job(&r.sha)).await.unwrap();
    assert!(matches!(out, Outcome::Diagnosed { ref reason } if reason.contains("still fails")), "{out:?}");
    assert_eq!(branch_head(&r.bare), r.sha, "branch untouched");
    assert_eq!(r.svc.usage.get(42).fixes, 0);
    assert_eq!(r.svc.usage.get(42).diagnoses, 1);
    assert!(r.meter.reports.lock().is_empty(), "diagnoses are never metered");
    let c = r.gh.comments.lock();
    assert!(c[0].contains("free diagnosis") && c[0].contains("Best candidate patch"), "{}", c[0]);
}

#[tokio::test]
async fn no_fix_posts_diagnosis_with_best_patch() {
    let r = rig(project(), "feat: work", ScriptFixer { files: vec![], applied: false, patch: Some("--- a/value.txt\n+++ b/value.txt\n-1\n+3\n") }, false);
    let out = r.svc.handle(&job(&r.sha)).await.unwrap();
    assert!(matches!(out, Outcome::Diagnosed { .. }), "{out:?}");
    assert_eq!(branch_head(&r.bare), r.sha);
    let c = r.gh.comments.lock();
    assert!(c[0].contains("None of the 3 parallel attempts") && c[0].contains("+3") && c[0].contains("value.txt must contain 2"), "{}", c[0]);
}

#[tokio::test]
async fn environmental_failure_is_diagnosed_without_attempts() {
    let mut files = project();
    files[0] = ("value.txt", "2\n"); // passes locally
    let r = rig(files, "feat: work", ScriptFixer { files: vec![("value.txt", "9\n")], applied: true, patch: None }, false);
    let out = r.svc.handle(&job(&r.sha)).await.unwrap();
    assert!(matches!(out, Outcome::Diagnosed { ref reason } if reason.contains("environmental")), "{out:?}");
    assert_eq!(branch_head(&r.bare), r.sha);
}

#[tokio::test]
async fn own_commit_stale_head_and_cap_are_skipped() {
    let r = rig(project(), &format!("Fix failing check: test\n\n{TRAILER} 1"), ScriptFixer { files: vec![("value.txt", "2\n")], applied: true, patch: None }, false);
    assert!(matches!(r.svc.handle(&job(&r.sha)).await.unwrap(), Outcome::Skipped(ref s) if s.contains("our own fix")));

    let r = rig(project(), "feat", ScriptFixer { files: vec![], applied: false, patch: None }, false);
    assert!(matches!(r.svc.handle(&job("0000000")).await.unwrap(), Outcome::Skipped(ref s) if s.contains("moved")));
    for _ in 0..3 {
        assert!(matches!(r.svc.handle(&job(&r.sha)).await.unwrap(), Outcome::Diagnosed { .. }));
    }
    assert!(matches!(r.svc.handle(&job(&r.sha)).await.unwrap(), Outcome::Skipped(ref s) if s.contains("cap")));
    assert!(r.gh.comments.lock().len() == 3);
}

#[tokio::test]
async fn dry_run_pushes_and_posts_nothing() {
    let r = rig(project(), "feat: work", ScriptFixer { files: vec![("value.txt", "2\n")], applied: true, patch: None }, true);
    let out = r.svc.handle(&job(&r.sha)).await.unwrap();
    assert!(matches!(out, Outcome::Pushed { dry_run: true, .. }), "{out:?}");
    assert_eq!(branch_head(&r.bare), r.sha);
    assert!(r.gh.comments.lock().is_empty());
    assert_eq!(r.svc.usage.get(42).fixes, 0, "only pushed fixes count");
}

#[tokio::test]
async fn disabled_repo_is_skipped() {
    let mut files = project();
    files[2] = (".github/throng-fix.toml", "enabled = false\n");
    let r = rig(files, "feat", ScriptFixer { files: vec![], applied: false, patch: None }, false);
    assert!(matches!(r.svc.handle(&job(&r.sha)).await.unwrap(), Outcome::Skipped(ref s) if s.contains("disabled")));
    assert!(r.gh.comments.lock().is_empty());
}
