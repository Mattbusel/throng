//! The narrow interface between the Economic Node and throng's router
//! coordinator: submit a job, read its state, and produce the scheduler entry
//! that runs the node. Every job carries a [`Cleared`] action, so the
//! coordinator never sees work the policy did not clear.
//!
//! [`FileCoordinator`] is the built-in implementation: an append-only
//! `jobs.jsonl` that authorized workers consume and answer in the same file
//! (`{"ev":"done"|"failed","id",..}`). The OpenWrt coordinator (swarmnet)
//! implements the same trait by sending the job as a signed task to an
//! enrolled worker.

use crate::actions::Cleared;
use crate::policy::Action;
use crate::util::{blake3_hex, now};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobState {
    Queued,
    Done(String),
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Job {
    pub id: String,
    pub created_at: u64,
    pub strategy: Option<String>,
    pub action: Action,
    /// The limits the action was checked against.
    pub limits: serde_json::Value,
    /// Model budget the worker may spend on it, USD.
    pub budget_usd: f64,
}

pub trait Coordinator {
    /// Queue a cleared action as a job. Idempotent per (strategy, action).
    fn submit(&mut self, cleared: &Cleared, strategy: Option<&str>, budget_usd: f64) -> Result<String>;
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
    Queued { job: Job },
    Done { id: String, result: String },
    Failed { id: String, error: String },
}

pub struct FileCoordinator {
    path: PathBuf,
    jobs: BTreeMap<String, (Job, JobState)>,
}

impl FileCoordinator {
    pub fn open(path: &Path) -> Result<FileCoordinator> {
        let mut jobs = BTreeMap::new();
        if let Ok(t) = std::fs::read_to_string(path) {
            for l in t.lines() {
                match serde_json::from_str::<Ev>(l) {
                    Ok(Ev::Queued { job }) => {
                        jobs.entry(job.id.clone()).or_insert((job, JobState::Queued));
                    }
                    Ok(Ev::Done { id, result }) => {
                        if let Some(j) = jobs.get_mut(&id) {
                            j.1 = JobState::Done(result);
                        }
                    }
                    Ok(Ev::Failed { id, error }) => {
                        if let Some(j) = jobs.get_mut(&id) {
                            j.1 = JobState::Failed(error);
                        }
                    }
                    Err(_) => {}
                }
            }
        }
        Ok(FileCoordinator { path: path.to_path_buf(), jobs })
    }

    pub fn jobs(&self) -> impl Iterator<Item = &(Job, JobState)> {
        self.jobs.values()
    }
}

impl Coordinator for FileCoordinator {
    fn submit(&mut self, cleared: &Cleared, strategy: Option<&str>, budget_usd: f64) -> Result<String> {
        let key = serde_json::json!({"s": strategy, "a": cleared.action()}).to_string();
        let id = format!("job-{}", &blake3_hex(key.as_bytes())[..12]);
        if self.jobs.contains_key(&id) {
            return Ok(id);
        }
        let job = Job { id: id.clone(), created_at: now(), strategy: strategy.map(String::from), action: cleared.action().clone(), limits: cleared.limits().clone(), budget_usd };
        if let Some(d) = self.path.parent() {
            std::fs::create_dir_all(d)?;
        }
        let mut f = OpenOptions::new().create(true).append(true).open(&self.path)?;
        let mut line = serde_json::to_string(&Ev::Queued { job: job.clone() })?;
        line.push('\n');
        f.write_all(line.as_bytes())?;
        f.sync_data()?;
        self.jobs.insert(id.clone(), (job, JobState::Queued));
        Ok(id)
    }

    fn state(&self, id: &str) -> Option<JobState> {
        self.jobs.get(id).map(|j| j.1.clone())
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
}
