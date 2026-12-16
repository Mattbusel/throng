//! Messages on a swarm link, and the signed documents they carry.

use crate::caps::Caps;
use crate::signed::Signed;
use serde::{Deserialize, Serialize};

/// Roles a coordinator grants an enrolled node.
pub mod role {
    /// Run tasks the coordinator assigns (workers).
    pub const RUN: &str = "run";
    /// Submit jobs and read their results.
    pub const SUBMIT: &str = "submit";
    /// A peer coordinator that lends its workers to this one.
    pub const FEDERATE: &str = "federate";
    /// Register as a relay target (a coordinator reachable only through this one).
    pub const RELAY: &str = "relay";
    /// Enroll, revoke and read status over the swarm link.
    pub const ADMIN: &str = "admin";
    pub const ALL: &[&str] = &[RUN, SUBMIT, FEDERATE, RELAY, ADMIN];
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum Msg {
    /// First message of a node that holds an invite instead of an enrollment.
    Join {
        invite: String,
        name: String,
        sign_pub: String,
    },
    /// First message of an enrolled node.
    Hello {
        name: String,
        sign_pub: String,
        caps: Caps,
    },
    Enrolled {
        record: Signed,
    },
    Welcome {
        coordinator: String,
        sign_pub: String,
        roles: Vec<String>,
    },
    Denied {
        reason: String,
    },
    Ping {
        seq: u32,
        ts: u64,
    },
    Pong {
        seq: u32,
        ts: u64,
    },
    Caps {
        caps: Caps,
    },
    /// Coordinator -> member: a signed `TaskSpec`.
    Task {
        task: Signed,
    },
    Cancel {
        task_id: String,
    },
    /// Member -> coordinator: a signed `TaskResult`.
    Result {
        result: Signed,
    },
    Progress {
        task_id: String,
        note: String,
    },
    /// Member -> coordinator: a model API call for a running task. The
    /// coordinator holds the API key, meters the spend and enforces budgets.
    ModelReq {
        id: u64,
        task_id: String,
        api: String,
        path: String,
        body: String,
        version: Option<String>,
        beta: Option<String>,
    },
    ModelResp {
        id: u64,
        status: u16,
        content_type: String,
        body: String,
    },
    Submit {
        job: JobSpec,
    },
    Submitted {
        job_id: String,
    },
    Query {
        what: String,
        id: Option<String>,
    },
    Answer {
        data: serde_json::Value,
    },
    /// Relay -> relay target: dial back with `accept <session>`.
    RelayOpen {
        session: String,
    },
    Error {
        reason: String,
    },
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct RepoRef {
    /// A git URL the workers can clone (https://, git://, ssh, or a path).
    pub url: String,
    /// Branch, tag or commit; empty = default branch.
    #[serde(default)]
    pub rev: String,
}

/// A job: what a user or a schedule asks the swarm for.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct JobSpec {
    /// "code" (repo change, verified by checks on workers) or "research"
    /// (runs on the coordinator itself: web search and fetch, a report).
    #[serde(default = "code_kind")]
    pub kind: String,
    #[serde(default)]
    pub repo: Option<RepoRef>,
    pub goal: String,
    #[serde(default)]
    pub budget_usd: Option<f64>,
    #[serde(default)]
    pub max_subtasks: Option<u32>,
    /// Toolchains a worker must have (cargo, python3, node, go ...).
    #[serde(default)]
    pub needs: Vec<String>,
    /// Let the planner search and fetch the web before splitting the goal.
    #[serde(default)]
    pub research: bool,
    /// Who scheduled it (a schedule name), for the record.
    #[serde(default)]
    pub origin: Option<String>,
    /// Higher goes first when jobs wait for planning or for worker slots
    /// (ties: oldest first). The Economic Node sets it from its ranking;
    /// scheduled jobs and other clients leave it at 0.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub priority: i64,
}

fn is_zero(v: &i64) -> bool {
    *v == 0
}

fn code_kind() -> String {
    "code".into()
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TaskKind {
    /// Run a verified agent session on the repo: change it so the goal is
    /// met and the engine's check passes.
    /// `base_patches`: the job's subtasks accepted so far, in the order they
    /// were accepted; the worker applies them first, so the session builds on
    /// finished work and its diff holds only its own change (older workers
    /// ignore them and work from the plain revision).
    Agent {
        prompt: String,
        model: String,
        budget_usd: f64,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        base_patches: Vec<String>,
    },
    /// Apply these patches in order and run the engine's check.
    Check { patches: Vec<String> },
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct TaskSpec {
    pub task_id: String,
    pub job_id: String,
    pub repo: RepoRef,
    #[serde(flatten)]
    pub kind: TaskKind,
    pub issued_at: u64,
    pub expires_at: u64,
    pub timeout_s: u64,
    /// The coordinator that issued it.
    pub coordinator: String,
    /// The member it is addressed to (its Noise key, base64): a task cannot
    /// be replayed to another node.
    pub to: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct TaskResult {
    pub task_id: String,
    pub job_id: String,
    /// `Signed::body_hash` of the task this answers.
    pub task_hash: String,
    /// Name of the node that ran it.
    pub node: String,
    /// The session or check ran to completion (no crash, no timeout).
    pub ok: bool,
    /// The engine's verdict on the final state: Some(true) only when its
    /// check passed.
    pub verified: Option<bool>,
    /// The engine's check summary line(s).
    pub summary: String,
    /// The verify note ("verified (2 pre-existing failures unchanged)", or
    /// the newly failing tests).
    pub note: String,
    /// Units the check ran: name, ok, passed, failed.
    #[serde(default)]
    pub units: Vec<CheckUnit>,
    /// Unified diff against the task's base revision.
    pub diff: String,
    pub diff_hash: String,
    /// Base commit the diff applies to.
    pub base: String,
    pub cost_usd: f64,
    pub duration_ms: u64,
    pub error: Option<String>,
    /// For a result relayed through a peer coordinator: the original result
    /// signed by the worker that ran it.
    #[serde(default)]
    pub inner: Option<Signed>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct CheckUnit {
    pub unit: String,
    pub ok: bool,
    pub passed: u32,
    pub failed: u32,
}

/// What a coordinator signs when it enrolls a node.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Enrollment {
    pub name: String,
    pub noise_pub: String,
    pub sign_pub: String,
    pub roles: Vec<String>,
    pub issued_at: u64,
    pub coordinator: String,
    pub coordinator_sign_pub: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn task_roundtrip() {
        let t = TaskSpec {
            task_id: "a".into(),
            job_id: "j".into(),
            repo: RepoRef { url: "git://x/y".into(), rev: "main".into() },
            kind: TaskKind::Agent { prompt: "p".into(), model: "anthropic/claude-haiku-5-5".into(), budget_usd: 0.2, base_patches: vec![] },
            issued_at: 1,
            expires_at: 2,
            timeout_s: 3,
            coordinator: "r".into(),
            to: "k".into(),
        };
        let s = serde_json::to_string(&t).unwrap();
        assert!(s.contains("\"kind\":\"agent\""));
        assert_eq!(serde_json::from_str::<TaskSpec>(&s).unwrap(), t);
        let m = Msg::Ping { seq: 1, ts: 2 };
        assert_eq!(serde_json::to_string(&m).unwrap(), r#"{"t":"ping","seq":1,"ts":2}"#);
    }
}
