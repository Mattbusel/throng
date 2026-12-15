//! The narrow interface between the Economic Node and throng's router
//! coordinator: submit a job, read its state, and produce the scheduler entry
//! that runs the node. Every job carries a [`Cleared`] action, so the
//! coordinator never sees work the policy did not clear.
//!
//! [`FileCoordinator`] is the job store: an append-only `jobs.jsonl` event
//! log. `queued` events come from the policy; `dispatched`, `done` and
//! `failed` events come from the executor ([`crate::executor`]), which sends
//! each job to throng's router and records what came back, or from any other
//! authorized worker that answers in the same file
//! (`{"ev":"done"|"failed","id",..}`).

use crate::actions::Cleared;
use crate::policy::Action;
use crate::util::{blake3_hex, now};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobState {
    Queued,
    /// Sent to the router; the router's job id.
    Running(String),
    Done(String),
    Failed(String),
}

impl JobState {
    pub fn name(&self) -> &'static str {
        match self {
            JobState::Queued => "queued",
            JobState::Running(_) => "running",
            JobState::Done(_) => "done",
            JobState::Failed(_) => "failed",
        }
    }
    pub fn finished(&self) -> bool {
        matches!(self, JobState::Done(_) | JobState::Failed(_))
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Job {
    pub id: String,
    pub created_at: u64,
    pub strategy: Option<String>,
    pub action: Action,
    /// The limits the action was checked against.
    pub limits: Value,
    /// Model budget the worker may spend on it, USD.
    pub budget_usd: f64,
    /// What the node set aside when it cleared the action (the recipient's
    /// history before a message, a spend's amount), so the execution-time
    /// policy check judges the job without counting it twice.
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub reserved: Value,
}

/// A job and everything the executor recorded about it.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct JobRec {
    pub job: Job,
    pub state: JobState,
    pub router_job: Option<String>,
    /// Machine-readable reason of a failure (`missing_capability:...`,
    /// `forbidden_at_execution`, `router_failed`, ...).
    pub code: Option<String>,
    pub artifacts: Vec<String>,
    pub updated: u64,
    /// Times the executor queued it again after a transient failure of the
    /// work itself (counted against `executor.retry.max_attempts`).
    pub attempts: u32,
    /// Times it was queued again after a failure of the node's own
    /// infrastructure (a worker could not clone, had no free slot, a restart):
    /// not counted against the work's retry budget.
    pub infra_retries: u32,
    /// Not sent before this time (a retry's backoff).
    pub not_before: u64,
}

impl JobRec {
    /// The outcome as the node and `status.json` see it.
    pub fn outcome(&self) -> Value {
        let detail = match &self.state {
            JobState::Done(s) | JobState::Failed(s) => s.clone(),
            JobState::Running(r) => format!("running on the router as {r}"),
            JobState::Queued => "waiting for the executor".into(),
        };
        serde_json::json!({
            "job": self.job.id, "state": self.state.name(), "code": self.code, "detail": detail,
            "router_job": self.router_job, "artifacts": self.artifacts, "updated": crate::util::rfc3339(self.updated),
            "retries": self.attempts,
            "infra_retries": self.infra_retries,
        })
    }
}

pub trait Coordinator {
    /// Queue a cleared action as a job. Idempotent per (strategy, action).
    fn submit(&mut self, cleared: &Cleared, strategy: Option<&str>, budget_usd: f64) -> Result<String>;
    /// [`Coordinator::submit`], recording what the node reserved for it.
    fn submit_reserved(&mut self, cleared: &Cleared, strategy: Option<&str>, budget_usd: f64, _reserved: Value) -> Result<String> {
        self.submit(cleared, strategy, budget_usd)
    }
    fn state(&self, id: &str) -> Option<JobState>;
    /// The scheduler entry that runs one tick every `minutes` (cron syntax for
    /// OpenWrt's busybox crond). Returned, never installed by this crate.
    fn schedule_entry(&self, minutes: u32, command: &str) -> String {
        format!("*/{minutes} * * * * {command} >/dev/null 2>&1")
    }
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "ev", rename_all = "snake_case")]
enum Ev {
    Queued {
        job: Job,
    },
    Dispatched {
        id: String,
        router_job: String,
        #[serde(default)]
        at: u64,
    },
    Done {
        id: String,
        result: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        artifacts: Vec<String>,
        #[serde(default)]
        at: u64,
    },
    Failed {
        id: String,
        error: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        code: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        artifacts: Vec<String>,
        #[serde(default)]
        at: u64,
    },
    /// A transient failure: queued again (by the executor's retry).
    Retry {
        id: String,
        attempt: u32,
        not_before: u64,
        #[serde(default)]
        reason: String,
        #[serde(default)]
        at: u64,
    },
}

pub struct FileCoordinator {
    path: PathBuf,
    jobs: BTreeMap<String, JobRec>,
}

impl FileCoordinator {
    pub fn open(path: &Path) -> Result<FileCoordinator> {
        let mut c = FileCoordinator { path: path.to_path_buf(), jobs: BTreeMap::new() };
        if let Ok(t) = std::fs::read_to_string(path) {
            for l in t.lines() {
                if let Ok(ev) = serde_json::from_str::<Ev>(l) {
                    c.apply(ev);
                }
            }
        }
        Ok(c)
    }

    fn apply(&mut self, ev: Ev) {
        match ev {
            Ev::Queued { job } => {
                let updated = job.created_at;
                self.jobs.entry(job.id.clone()).or_insert(JobRec {
                    job,
                    state: JobState::Queued,
                    router_job: None,
                    code: None,
                    artifacts: vec![],
                    updated,
                    attempts: 0,
                    infra_retries: 0,
                    not_before: 0,
                });
            }
            Ev::Dispatched { id, router_job, at } => {
                if let Some(j) = self.jobs.get_mut(&id).filter(|j| !j.state.finished()) {
                    j.state = JobState::Running(router_job.clone());
                    j.router_job = Some(router_job);
                    j.updated = at;
                }
            }
            Ev::Done { id, result, artifacts, at } => {
                if let Some(j) = self.jobs.get_mut(&id) {
                    j.state = JobState::Done(result);
                    j.code = None;
                    j.artifacts.extend(artifacts);
                    j.updated = at;
                }
            }
            Ev::Failed { id, error, code, artifacts, at } => {
                if let Some(j) = self.jobs.get_mut(&id) {
                    j.state = JobState::Failed(error);
                    j.code = code;
                    j.artifacts.extend(artifacts);
                    j.updated = at;
                }
            }
            Ev::Retry { id, attempt, not_before, at, reason } => {
                if let Some(j) = self.jobs.get_mut(&id).filter(|j| matches!(j.state, JobState::Failed(_))) {
                    j.state = JobState::Queued;
                    j.router_job = None;
                    j.code = None;
                    // infrastructure failures do not use up the work's attempts
                    // (judged from the recorded reason, so older logs count right too)
                    if crate::executor::infra_failure(&reason) {
                        j.infra_retries += 1;
                    } else {
                        j.attempts = attempt.min(j.attempts + 1);
                    }
                    j.not_before = not_before;
                    j.updated = at;
                }
            }
        }
    }

    fn append(&mut self, ev: Ev) -> Result<()> {
        if let Some(d) = self.path.parent() {
            std::fs::create_dir_all(d)?;
        }
        let mut f = OpenOptions::new().create(true).append(true).open(&self.path)?;
        let mut line = serde_json::to_string(&ev)?;
        line.push('\n');
        f.write_all(line.as_bytes())?;
        f.sync_data()?;
        self.apply(ev);
        Ok(())
    }

    pub fn jobs(&self) -> impl Iterator<Item = &JobRec> {
        self.jobs.values()
    }

    pub fn get(&self, id: &str) -> Option<&JobRec> {
        self.jobs.get(id)
    }

    /// The executor sent the job to the router.
    pub fn dispatched(&mut self, id: &str, router_job: &str) -> Result<()> {
        self.append(Ev::Dispatched { id: id.into(), router_job: router_job.into(), at: now() })
    }

    pub fn done(&mut self, id: &str, result: &str, artifacts: Vec<String>) -> Result<()> {
        self.append(Ev::Done { id: id.into(), result: result.into(), artifacts, at: now() })
    }

    pub fn failed(&mut self, id: &str, code: &str, error: &str, artifacts: Vec<String>) -> Result<()> {
        self.append(Ev::Failed { id: id.into(), error: error.into(), code: Some(code.into()), artifacts, at: now() })
    }

    /// Queue a failed job again (attempt `attempt`, not before `not_before`).
    pub fn retry(&mut self, id: &str, attempt: u32, not_before: u64, reason: &str) -> Result<()> {
        self.append(Ev::Retry { id: id.into(), attempt, not_before, reason: reason.chars().take(300).collect(), at: now() })
    }
}

impl Coordinator for FileCoordinator {
    fn submit(&mut self, cleared: &Cleared, strategy: Option<&str>, budget_usd: f64) -> Result<String> {
        self.submit_reserved(cleared, strategy, budget_usd, Value::Null)
    }

    fn submit_reserved(&mut self, cleared: &Cleared, strategy: Option<&str>, budget_usd: f64, reserved: Value) -> Result<String> {
        let key = serde_json::json!({"s": strategy, "a": cleared.action()}).to_string();
        let id = format!("job-{}", &blake3_hex(key.as_bytes())[..12]);
        if self.jobs.contains_key(&id) {
            return Ok(id);
        }
        let job = Job { id: id.clone(), created_at: now(), strategy: strategy.map(String::from), action: cleared.action().clone(), limits: cleared.limits().clone(), budget_usd, reserved };
        self.append(Ev::Queued { job })?;
        Ok(id)
    }

    fn state(&self, id: &str) -> Option<JobState> {
        self.jobs.get(id).map(|j| j.state.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::actions::authorize;
    use crate::policy::{test_config, Ctx, Policy};

    #[test]
    fn jobs_need_a_cleared_action_and_dedupe() {
        let d = tempfile::tempdir().unwrap();
        let p = Policy::new(test_config());
        let mut c = FileCoordinator::open(&d.path().join("jobs.jsonl")).unwrap();
        let ok = authorize(&p, Action::LocalWork { description: "build".into() }, &Ctx::default()).unwrap();
        let a = c.submit(&ok, Some("s"), 1.0).unwrap();
        assert_eq!(c.submit(&ok, Some("s"), 1.0).unwrap(), a);
        assert_eq!(c.state(&a), Some(JobState::Queued));
        std::fs::OpenOptions::new().append(true).open(d.path().join("jobs.jsonl")).unwrap().write_all(format!("{{\"ev\":\"done\",\"id\":\"{a}\",\"result\":\"ok\"}}\n").as_bytes()).unwrap();
        let c2 = FileCoordinator::open(&d.path().join("jobs.jsonl")).unwrap();
        assert_eq!(c2.state(&a), Some(JobState::Done("ok".into())));
        assert!(c.schedule_entry(15, "/usr/bin/throng-economy tick").starts_with("*/15 "));
    }

    #[test]
    fn lifecycle_events_survive_a_reopen() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("jobs.jsonl");
        let p = Policy::new(test_config());
        let mut c = FileCoordinator::open(&path).unwrap();
        let ok = authorize(&p, Action::LocalWork { description: "build".into() }, &Ctx::default()).unwrap();
        let a = c.submit(&ok, Some("s"), 1.0).unwrap();
        c.dispatched(&a, "jabc").unwrap();
        assert_eq!(FileCoordinator::open(&path).unwrap().state(&a), Some(JobState::Running("jabc".into())));
        c.failed(&a, "router_failed", "planning: boom", vec!["artifacts/x/report.md".into()]).unwrap();
        let c2 = FileCoordinator::open(&path).unwrap();
        let r = c2.get(&a).unwrap();
        assert_eq!(r.state, JobState::Failed("planning: boom".into()));
        assert_eq!(r.code.as_deref(), Some("router_failed"));
        assert_eq!(r.router_job.as_deref(), Some("jabc"));
        assert_eq!(r.outcome()["state"], "failed");
        // a late "dispatched" never reopens a finished job
        let mut c3 = FileCoordinator::open(&path).unwrap();
        c3.dispatched(&a, "jlate").unwrap();
        assert!(c3.get(&a).unwrap().state.finished());
    }
}
