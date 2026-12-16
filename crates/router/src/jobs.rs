//! Jobs, the dispatcher and the verified cost ladder.
//!
//! A code job is planned on the coordinator (a model call that splits the
//! goal into independent subtasks), each subtask is sent to the best free
//! worker on the first ladder rung, and a result is accepted only when it is
//! signed by the worker the task went to, answers that exact task, and
//! carries the engine's passing verdict with a non-empty diff whose hash
//! matches. A rejected result moves the subtask one rung up and, when it
//! can, to another worker. When every subtask is accepted, all patches go
//! together to a different worker for an integration check; only a passing
//! integration check completes the job.

use crate::core::Core;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use throng_swarmnet::proto::{role, JobSpec, Msg, RepoRef, TaskKind, TaskResult, TaskSpec};
use throng_swarmnet::signed::Signed;
use throng_swarmnet::{hash_hex, now_s, write_private};

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum JobState {
    Queued,
    Planning,
    Running,
    Integrating,
    Done,
    Failed,
    Cancelled,
}

impl JobState {
    pub fn active(self) -> bool {
        matches!(self, JobState::Queued | JobState::Planning | JobState::Running | JobState::Integrating)
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Attempt {
    pub task_id: String,
    pub node: String,
    pub node_key: String,
    pub model: String,
    pub started: u64,
    pub finished: Option<u64>,
    /// running | accepted | rejected: why | lost: why
    pub outcome: String,
    pub cost_usd: f64,
    pub summary: String,
    pub note: String,
    pub verified: Option<bool>,
    /// Who signed the result (and, through a peer, the worker inside).
    pub signer: String,
    /// The signed task's body hash: a result for this attempt must match it,
    /// also after a coordinator restart.
    #[serde(default)]
    pub task_hash: String,
    /// Model calls answered for this attempt and the tokens they generated
    /// (productive-output metrics).
    #[serde(default)]
    pub model_calls: u32,
    #[serde(default)]
    pub out_tokens: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Sub {
    pub title: String,
    pub prompt: String,
    /// pending | running | accepted | failed
    pub state: String,
    pub attempts: Vec<Attempt>,
    pub rejections: u32,
    pub diff: Option<String>,
    /// Not sent again before this time (a worker refused it for capacity).
    #[serde(default)]
    pub retry_after: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Job {
    pub id: String,
    pub spec: JobSpec,
    pub state: JobState,
    pub submitted_by: String,
    pub created: u64,
    pub updated: u64,
    pub budget_usd: f64,
    pub spent_usd: f64,
    pub subs: Vec<Sub>,
    pub integration: Vec<Attempt>,
    pub patch: Option<String>,
    pub report: Option<String>,
    pub error: Option<String>,
    pub log: Vec<String>,
    pub fetches: u32,
    /// Times planning or research went back to the queue after a transient
    /// failure, and when it may start again.
    #[serde(default)]
    pub retries: u32,
    #[serde(default)]
    pub retry_at: u64,
}

impl Job {
    pub fn say(&mut self, s: impl Into<String>) {
        self.updated = now_s();
        self.log.push(format!("{} {}", now_s(), s.into()));
        if self.log.len() > 200 {
            self.log.remove(0);
        }
    }
    pub fn summary(&self) -> serde_json::Value {
        serde_json::json!({
            "id": self.id, "state": self.state, "kind": self.spec.kind, "goal": self.spec.goal.chars().take(160).collect::<String>(),
            "repo": self.spec.repo.as_ref().map(|r| r.url.clone()), "origin": self.spec.origin, "submitted_by": self.submitted_by,
            "created": self.created, "updated": self.updated, "spent_usd": self.spent_usd, "budget_usd": self.budget_usd,
            "subtasks": self.subs.len(), "accepted": self.subs.iter().filter(|s| s.state == "accepted").count(),
            "attempts": self.subs.iter().map(|s| s.attempts.len()).sum::<usize>() + self.integration.len(),
            "has_patch": self.patch.is_some(), "error": self.error, "retries": self.retries,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Slot {
    Sub(usize),
    Integrate,
}

/// A task executed for a peer coordinator (this one lends its workers).
#[derive(Clone, Debug)]
pub struct UpRef {
    pub peer: String,
    pub orig_task_id: String,
    pub orig_hash: String,
}

pub struct InFlight {
    pub job_id: String,
    pub slot: Option<Slot>,
    pub node_key: String,
    pub task_hash: String,
    pub deadline: Instant,
    pub up: Option<UpRef>,
    /// Set while its worker's link is down: the task keeps running there and
    /// resumes when the worker reconnects (see [`reattach`]).
    pub detached: Option<Instant>,
    /// Liveness evidence: what the task has done, and whether its worker
    /// still reports it.
    pub live: Liveness,
}

/// What a running task has shown of itself. A task is never ended for being
/// slow: only for being gone from its worker.
#[derive(Clone, Debug, Default)]
pub struct Liveness {
    /// When it was assigned (unix s).
    pub assigned: u64,
    /// Model calls answered for it through the gateway, and output tokens.
    pub model_calls: u32,
    pub out_tokens: u64,
    /// Last evidence of work (a model call answered, a progress note), unix s.
    pub last_activity: u64,
    /// Consecutive worker reports (heartbeats) that did not list it.
    pub missing: u32,
    /// The model server slot its session uses (`model_slots`), kept for the
    /// task's life so the server's cached prompt stays valid.
    pub slot: Option<u32>,
    /// The session's tool calls seen in its model requests: file edits,
    /// commands run, build/test checks.
    pub edits: u32,
    pub commands: u32,
    pub checks: u32,
    /// Output tokens since the last file edit or check: a session that keeps
    /// generating without producing anything shows here.
    pub tokens_since_artifact: u64,
}

/// The tool calls in the newest assistant turn of a model request (Anthropic
/// `tool_use` blocks or OpenAI `tool_calls`): (file edits, commands, checks).
/// Each request carries the turn before it, so every call is seen once.
pub fn tool_calls_in_request(body: &str) -> (u32, u32, u32) {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(body) else { return (0, 0, 0) };
    let Some(last) = v["messages"].as_array().and_then(|m| m.iter().rev().find(|m| m["role"] == "assistant")) else { return (0, 0, 0) };
    let mut names: Vec<String> = vec![];
    if let Some(c) = last["content"].as_array() {
        names.extend(c.iter().filter(|b| b["type"] == "tool_use").filter_map(|b| b["name"].as_str().map(String::from)));
    }
    if let Some(c) = last["tool_calls"].as_array() {
        names.extend(c.iter().filter_map(|t| t["function"]["name"].as_str().map(String::from)));
    }
    let n = |f: &dyn Fn(&str) -> bool| names.iter().filter(|x| f(x.as_str())).count() as u32;
    (n(&|x| matches!(x, "edit_file" | "write_file" | "apply_patch")), n(&|x| x == "run"), n(&|x| x == "check"))
}

/// Consecutive heartbeats (one every 15 s) a connected worker may omit a task
/// before the task counts as gone from it: a report taken just before the
/// task arrived does not list it yet.
pub const MISSING_REPORTS: u32 = 3;

pub struct Jobs {
    dir: PathBuf,
    pub map: BTreeMap<String, Job>,
    pub inflight: HashMap<String, InFlight>,
    seen_up: VecDeque<String>,
    last_minute: u64,
}

impl Jobs {
    pub fn load(state: &std::path::Path) -> Jobs {
        let dir = state.join("jobs");
        let mut map = BTreeMap::new();
        let mut restored: Vec<(String, InFlight)> = vec![];
        let far = Instant::now() + Duration::from_secs(crate::config::NO_LIMIT_S);
        if let Ok(rd) = std::fs::read_dir(&dir) {
            for e in rd.flatten() {
                if let Some(mut j) = std::fs::read(e.path()).ok().and_then(|b| serde_json::from_slice::<Job>(&b).ok()) {
                    // Research and planning in flight when we stopped are redone; subtasks running on workers are kept (they resume or report late).
                    match j.state {
                        JobState::Planning if j.subs.is_empty() => j.state = JobState::Queued,
                        JobState::Planning | JobState::Running | JobState::Integrating => {
                            j.state = if j.spec.kind == "research" { JobState::Queued } else { JobState::Running };
                            let jid = j.id.clone();
                            for (i, s) in j.subs.iter_mut().enumerate().filter(|(_, s)| s.state == "running") {
                                // A subtask whose task can still be matched keeps running on
                                // its worker: it waits for the worker to reconnect (and resumes)
                                // or for its result; only older records start over.
                                let mut kept = false;
                                for a in s.attempts.iter_mut().filter(|a| a.outcome == "running") {
                                    // records from before 0.5.12 carry no task hash: matched by task id and the worker's signature
                                    if !a.node_key.is_empty() {
                                        restored.push((
                                            a.task_id.clone(),
                                            InFlight {
                                                job_id: jid.clone(),
                                                slot: Some(Slot::Sub(i)),
                                                node_key: a.node_key.clone(),
                                                task_hash: a.task_hash.clone(),
                                                deadline: far,
                                                up: None,
                                                detached: Some(Instant::now()),
                                                live: Liveness { assigned: a.started, ..Default::default() },
                                            },
                                        ));
                                        kept = true;
                                    } else {
                                        a.outcome = "lost: coordinator restarted".into();
                                    }
                                }
                                if !kept {
                                    s.state = "pending".into();
                                }
                            }
                            for a in j.integration.iter_mut().filter(|a| a.outcome == "running") {
                                a.outcome = "lost: coordinator restarted".into();
                            }
                            j.say("resumed after restart");
                        }
                        _ => {}
                    }
                    map.insert(j.id.clone(), j);
                }
            }
        }
        Jobs { dir, map, inflight: restored.into_iter().collect(), seen_up: VecDeque::new(), last_minute: 0 }
    }

    /// A result for a task this coordinator assigned but no longer tracks
    /// in flight (it restarted, or gave the task up while the worker kept
    /// working): track it again when the task's attempt is on record for this
    /// node with the same task body, in a job that is still running and a
    /// subtask not yet accepted, and that attempt was never answered (a replay
    /// of a judged result changes nothing).
    pub fn recover(&mut self, task_id: &str, key: &str, task_hash: &str) -> bool {
        for j in self.map.values().filter(|j| j.state == JobState::Running) {
            for (i, s) in j.subs.iter().enumerate().filter(|(_, s)| s.state == "pending" || s.state == "running") {
                if s.attempts
                    .iter()
                    .any(|a| a.task_id == task_id && a.node_key == key && (a.task_hash.is_empty() || a.task_hash == task_hash) && (a.outcome == "running" || a.outcome.starts_with("lost")))
                {
                    let f = InFlight {
                        job_id: j.id.clone(),
                        slot: Some(Slot::Sub(i)),
                        node_key: key.into(),
                        task_hash: task_hash.into(),
                        deadline: Instant::now() + Duration::from_secs(60),
                        up: None,
                        detached: None,
                        live: Liveness { assigned: now_s(), ..Default::default() },
                    };
                    self.inflight.insert(task_id.into(), f);
                    return true;
                }
            }
        }
        false
    }

    pub fn save(&self, id: &str) {
        if let Some(j) = self.map.get(id) {
            let _ = write_private(&self.dir.join(format!("{id}.json")), serde_json::to_string(j).unwrap_or_default().as_bytes());
        }
    }

    /// Tasks this coordinator has running on each node.
    pub fn busy_by_node(&self) -> HashMap<String, u32> {
        let mut m = HashMap::new();
        for f in self.inflight.values() {
            *m.entry(f.node_key.clone()).or_insert(0) += 1;
        }
        m
    }

    fn attempt_mut(&mut self, task_id: &str) -> Option<&mut Attempt> {
        let f = self.inflight.get(task_id)?;
        let (jid, slot) = (f.job_id.clone(), f.slot?);
        let j = self.map.get_mut(&jid)?;
        match slot {
            Slot::Sub(i) => j.subs.get_mut(i)?.attempts.iter_mut().find(|a| a.task_id == task_id),
            Slot::Integrate => j.integration.iter_mut().find(|a| a.task_id == task_id),
        }
    }

    /// Evidence that a task is working: a model call answered for it
    /// (`out_tokens` generated) or a progress note.
    pub fn touch(&mut self, task_id: &str, out_tokens: u64) {
        if let Some(f) = self.inflight.get_mut(task_id) {
            f.live.model_calls += u32::from(out_tokens > 0);
            f.live.out_tokens += out_tokens;
            f.live.tokens_since_artifact += out_tokens;
            f.live.last_activity = now_s();
        }
    }

    /// The model slot for a task's calls: with `model_slots` = S > 1, worker
    /// sessions share slots 0..S-2 (each keeps the one it got first, the
    /// least used one) and slot S-1 is the coordinator's own (research,
    /// planning). None when slots are not configured.
    pub fn model_slot(&mut self, task_id: &str, slots: u32) -> Option<u32> {
        if slots < 2 {
            return None;
        }
        if let Some(s) = self.inflight.get(task_id)?.live.slot {
            return Some(s);
        }
        let mut used = vec![0u32; (slots - 1) as usize];
        for f in self.inflight.values() {
            if let Some(s) = f.live.slot {
                if let Some(u) = used.get_mut(s as usize) {
                    *u += 1;
                }
            }
        }
        let pick = (0..slots - 1).min_by_key(|s| used[*s as usize]).unwrap_or(0);
        self.inflight.get_mut(task_id)?.live.slot = Some(pick);
        Some(pick)
    }

    /// A model request from a task's session: count the tool calls of its
    /// previous turn (file edits, commands, checks) as progress evidence.
    pub fn saw_request(&mut self, task_id: &str, body: &str) {
        let (e, c, k) = tool_calls_in_request(body);
        if let Some(f) = self.inflight.get_mut(task_id) {
            f.live.edits += e;
            f.live.commands += c;
            f.live.checks += k;
            if e + k > 0 {
                f.live.tokens_since_artifact = 0;
            }
            if e + c + k > 0 {
                f.live.last_activity = now_s();
            }
        }
    }

    /// The running tasks with their liveness evidence (control API `tasks`).
    pub fn tasks(&self) -> serde_json::Value {
        let now = now_s();
        let mut v: Vec<serde_json::Value> = self
            .inflight
            .iter()
            .map(|(t, f)| {
                let sub = match f.slot {
                    Some(Slot::Sub(i)) => serde_json::json!(i + 1),
                    Some(Slot::Integrate) => serde_json::json!("integration"),
                    None => serde_json::Value::Null,
                };
                serde_json::json!({
                    "task_id": t, "job_id": f.job_id, "subtask": sub, "node_key": f.node_key, "lent_to_peer": f.up.is_some(),
                    "assigned": f.live.assigned, "running_s": now.saturating_sub(f.live.assigned),
                    "model_calls": f.live.model_calls, "out_tokens": f.live.out_tokens,
                    "last_activity": f.live.last_activity, "idle_s": if f.live.last_activity > 0 { Some(now.saturating_sub(f.live.last_activity)) } else { None },
                    "worker_link": if f.detached.is_some() { "down: waiting for the worker" } else { "up" },
                    "missed_reports": f.live.missing,
                    "edits": f.live.edits, "commands": f.live.commands, "checks": f.live.checks,
                    "tokens_since_artifact": f.live.tokens_since_artifact,
                })
            })
            .collect();
        v.sort_by_key(|x| x["assigned"].as_u64().unwrap_or(0));
        serde_json::Value::Array(v)
    }

    /// Productive output since `since` (unix s): attempts finished in the
    /// window by outcome, accepted subtasks, lines changed in accepted diffs,
    /// tests passed in their checks, jobs done, model calls and tokens spent,
    /// per hour; and the tasks running now.
    pub fn metrics(&self, since: u64) -> serde_json::Value {
        let now = now_s();
        let hours = (now.saturating_sub(since) as f64 / 3600.0).max(1.0 / 60.0);
        let (mut accepted, mut rejected, mut lost, mut lines, mut tests, mut calls, mut tokens, mut acc_tokens) = (0u64, 0u64, 0u64, 0u64, 0u64, 0u64, 0u64, 0u64);
        let mut reasons: BTreeMap<String, u64> = BTreeMap::new();
        let mut done = 0u64;
        for j in self.map.values() {
            if j.state == JobState::Done && j.updated >= since && j.spec.kind == "code" {
                done += 1;
            }
            for s in &j.subs {
                for a in s.attempts.iter().filter(|a| a.finished.is_some_and(|f| f >= since)) {
                    calls += a.model_calls as u64;
                    tokens += a.out_tokens;
                    if a.outcome == "accepted" {
                        accepted += 1;
                        acc_tokens += a.out_tokens;
                        if let Some(d) = &s.diff {
                            lines += d.lines().filter(|l| (l.starts_with('+') || l.starts_with('-')) && !l.starts_with("+++") && !l.starts_with("---")).count() as u64;
                        }
                        tests += passed_tests(&a.summary);
                    } else if let Some(w) = a.outcome.strip_prefix("rejected: ") {
                        rejected += 1;
                        *reasons.entry(w.chars().take(60).collect()).or_insert(0) += 1;
                    } else if a.outcome.starts_with("lost") {
                        lost += 1;
                    }
                }
            }
        }
        let live_tokens: u64 = self.inflight.values().map(|f| f.live.out_tokens).sum();
        serde_json::json!({
            "since": since, "hours": (hours * 100.0).round() / 100.0,
            "accepted_subtasks": accepted, "rejected": rejected, "lost_infrastructure": lost, "builds_done": done,
            "lines_changed_accepted": lines, "tests_passed_accepted": tests,
            "model_calls": calls, "out_tokens_finished": tokens, "out_tokens_running": live_tokens,
            "per_hour": {"accepted_subtasks": accepted as f64 / hours, "lines_changed": lines as f64 / hours, "out_tokens": (tokens + live_tokens) as f64 / hours},
            "tokens_per_accepted_subtask": if accepted > 0 { Some(acc_tokens / accepted) } else { None },
            "rejections_by_reason": reasons,
            "running": self.tasks(),
        })
    }

    /// Charge a model call to the job and attempt behind a task.
    pub fn charge(&mut self, task_id: &str, usd: f64) {
        if let Some(a) = self.attempt_mut(task_id) {
            a.cost_usd += usd;
        }
        if let Some(jid) = self.inflight.get(task_id).map(|f| f.job_id.clone()) {
            if let Some(j) = self.map.get_mut(&jid) {
                j.spent_usd += usd;
            }
        }
    }
}

/// Appended to the goal of a schedule with `propose`: the shape in which
/// the job reports proposed opportunities for the Economic Node's inbox.
pub const PROPOSE_FORMAT: &str = "\n\n---\nReport format (added by the router; the goal above is unchanged): for each concrete opportunity you found that already has paying buyers, add one fenced block tagged opportunity holding JSON:\n```opportunity\n{\"title\": \"...\", \"description\": \"...\", \"payment\": {\"rail\": \"x402 | stripe | other\", \"payee\": \"for x402: an existing seller's payout address 0x...\", \"resource\": \"for x402: that seller's paid https endpoint\", \"price_usd\": 0.0}, \"buyer_evidence\": [\"URLs that show real buyers or payments\"], \"expected_margin\": \"...\", \"capabilities_needed\": [\"...\"]}\n```\nThe Economic Node checks every proposal against real payments before it can become a strategy; proposals it cannot check are kept and never acted on.";

/// Longest goal a job may carry (bytes): room for a task plus its standing
/// constraints (an economy job carries the node's rules and limits).
pub const MAX_GOAL: usize = 32_000;

pub fn submit(core: &Arc<Core>, mut spec: JobSpec, by: &str) -> Result<String, String> {
    spec.goal = spec.goal.trim().to_string();
    if spec.goal.is_empty() || spec.goal.len() > MAX_GOAL {
        return Err(format!("goal must be 1-{MAX_GOAL} characters"));
    }
    match spec.kind.as_str() {
        "code" => {
            let r = spec.repo.as_ref().ok_or("a code job needs repo.url")?;
            if r.url.trim().is_empty() || r.url.starts_with('-') || r.rev.starts_with('-') {
                return Err("bad repo url or rev".into());
            }
        }
        "research" => {}
        k => return Err(format!("unknown job kind {k} (code, research)")),
    }
    let (api, _) = core.cfg.planner();
    if core.cfg.key(&api).is_none() {
        return Err(format!("no {api} API key configured on the coordinator (planner {})", core.cfg.planner_model));
    }
    let id = format!("j{}", &throng_swarmnet::random_id()[..12]);
    let budget = spec.budget_usd.unwrap_or(core.cfg.job_budget_usd).clamp(0.01, core.cfg.job_budget_usd.max(0.01));
    let now = now_s();
    let mut job = Job {
        id: id.clone(),
        spec,
        state: JobState::Queued,
        submitted_by: by.into(),
        created: now,
        updated: now,
        budget_usd: budget,
        spent_usd: 0.0,
        subs: vec![],
        integration: vec![],
        patch: None,
        report: None,
        error: None,
        log: vec![],
        fetches: 0,
        retries: 0,
        retry_at: 0,
    };
    job.say(format!("submitted by {by}, budget ${budget:.2}"));
    let mut jobs = core.jobs.lock().unwrap();
    jobs.map.insert(id.clone(), job);
    jobs.save(&id);
    drop(jobs);
    core.note(format!("job {id} submitted by {by}"));
    core.poke();
    Ok(id)
}

pub fn cancel(core: &Arc<Core>, id: &str) -> bool {
    let tasks: Vec<(String, String)> = {
        let mut jobs = core.jobs.lock().unwrap();
        let Some(j) = jobs.map.get_mut(id) else { return false };
        if !j.state.active() {
            return false;
        }
        j.state = JobState::Cancelled;
        j.say("cancelled");
        let t: Vec<(String, String)> = jobs.inflight.iter().filter(|(_, f)| f.job_id == id).map(|(t, f)| (t.clone(), f.node_key.clone())).collect();
        for (t, _) in &t {
            jobs.inflight.remove(t);
        }
        jobs.save(id);
        t
    };
    for (t, k) in tasks {
        if let Some(l) = core.live.lock().unwrap().get(&k) {
            let _ = l.writer.send(&Msg::Cancel { task_id: t });
        }
    }
    true
}

/// Job ids, highest `spec.priority` first, then oldest first.
pub fn by_priority<'a>(jobs: impl Iterator<Item = &'a Job>) -> Vec<String> {
    let mut v: Vec<&Job> = jobs.collect();
    v.sort_by(|a, b| b.spec.priority.cmp(&a.spec.priority).then(a.created.cmp(&b.created)).then(a.id.cmp(&b.id)));
    v.into_iter().map(|j| j.id.clone()).collect()
}

/// The dispatcher: runs until stop, woken by events or every second.
pub fn dispatcher(core: Arc<Core>) {
    while !core.stop.load(std::sync::atomic::Ordering::Relaxed) {
        {
            let (m, c) = &core.wake;
            let g = m.lock().unwrap();
            let (mut g, _) = c.wait_timeout_while(g, Duration::from_secs(1), |w| !*w).unwrap();
            *g = false;
        }
        tick(&core);
    }
}

struct Work {
    /// (tasks its job already has running, the job's place in priority order)
    rank: (u32, usize),
    job_id: String,
    slot: Slot,
    kind: TaskKind,
    repo: RepoRef,
    needs: Vec<String>,
    avoid: Vec<String>,
    model: String,
}

pub fn tick(core: &Arc<Core>) {
    cron(core);
    timeouts(core);
    // Start queued jobs.
    let mut starts = vec![];
    {
        let mut jobs = core.jobs.lock().unwrap();
        let mut active = jobs.map.values().filter(|j| matches!(j.state, JobState::Planning | JobState::Running | JobState::Integrating)).count() as u32;
        let t = now_s();
        let ids = by_priority(jobs.map.values().filter(|j| j.state == JobState::Queued && j.retry_at <= t));
        for id in ids {
            if active >= core.cfg.max_parallel_jobs {
                break;
            }
            let j = jobs.map.get_mut(&id).unwrap();
            j.state = JobState::Planning;
            j.say(if j.spec.kind == "research" { "research started on the coordinator" } else { "planning" });
            starts.push((id.clone(), j.spec.kind.clone()));
            jobs.save(&id);
            active += 1;
        }
    }
    for (id, kind) in starts {
        let c = core.clone();
        let _ =
            std::thread::Builder::new().name("plan".into()).stack_size(512 * 1024).spawn(
                move || {
                    if kind == "research" {
                        crate::research::run_research(&c, &id)
                    } else {
                        crate::research::plan_job(&c, &id)
                    }
                },
            );
    }
    // Collect work.
    let work = {
        let mut jobs = core.jobs.lock().unwrap();
        collect_work(&mut jobs, &core.cfg.ladder)
    };
    dispatch(core, work);
}

/// The work ready to go out, in the order it claims free worker slots: a fair
/// share across running jobs. Each job's next task ranks by how many tasks
/// that job already has running (its first task before any job's second), and
/// within a rank the higher priority, then older, job goes first. A job that
/// keeps retrying its own subtasks can no longer hold every slot while other
/// jobs' subtasks wait.
fn collect_work(jobs: &mut Jobs, ladder: &[String]) -> Vec<Work> {
    let mut work = vec![];
    {
        let mut per_job: HashMap<String, u32> = HashMap::new();
        for f in jobs.inflight.values().filter(|f| f.up.is_none()) {
            *per_job.entry(f.job_id.clone()).or_insert(0) += 1;
        }
        let ids = by_priority(jobs.map.values().filter(|j| j.state == JobState::Running));
        for (pos, id) in ids.into_iter().enumerate() {
            let mut k = per_job.get(&id).copied().unwrap_or(0);
            let mut rank = || {
                k += 1;
                (k - 1, pos)
            };
            let j = jobs.map.get_mut(&id).unwrap();
            let repo = j.spec.repo.clone().unwrap_or_default();
            let pending = j.subs.iter().filter(|s| s.state == "pending").count().max(1);
            let left = (j.budget_usd - j.spent_usd).max(0.0);
            if left <= 0.0 {
                j.state = JobState::Failed;
                j.error = Some("job budget spent".into());
                j.say("failed: budget spent");
                jobs.save(&id);
                continue;
            }
            let goal = j.spec.goal.clone();
            let n = j.subs.len();
            let done = accepted_in_order(j);
            for (i, s) in j.subs.iter().enumerate() {
                if s.state != "pending" || s.retry_after > now_s() {
                    continue;
                }
                let rung = (s.rejections as usize).min(ladder.len() - 1);
                let prompt = format!(
                    "You are worker {} of {n} in a throng swarm coordinated from a router. The whole job: {goal}\n\nYour part: {}\n{}\n\n{}Change only what your part needs. Your change is accepted only if the repository's checks pass on it.",
                    i + 1,
                    s.title,
                    s.prompt,
                    if done.is_empty() { String::new() } else { format!("The repository already contains the {} part(s) of this job accepted so far: build on them, do not redo them. ", done.len()) }
                );
                work.push(Work {
                    rank: rank(),
                    job_id: id.clone(),
                    slot: Slot::Sub(i),
                    kind: TaskKind::Agent { prompt, model: ladder[rung].clone(), budget_usd: (left / pending as f64).max(0.02), base_patches: done.clone() },
                    repo: repo.clone(),
                    needs: j.spec.needs.clone(),
                    // nodes that rejected it rank last; a lost task (a restart) says nothing about the node
                    avoid: s.attempts.iter().filter(|a| a.outcome.starts_with("rejected")).map(|a| a.node_key.clone()).collect(),
                    model: ladder[rung].clone(),
                });
            }
            if !j.subs.is_empty() && j.subs.iter().all(|s| s.state == "accepted") {
                j.state = JobState::Integrating;
                j.say("all subtasks accepted; integration check");
                // in the order they were accepted: each was built on the ones before it
                let patches: Vec<String> = accepted_in_order(j);
                let authors: Vec<String> = j.subs.iter().filter_map(|s| s.attempts.iter().find(|a| a.outcome == "accepted").map(|a| a.node_key.clone())).collect();
                work.push(Work { rank: rank(), job_id: id.clone(), slot: Slot::Integrate, kind: TaskKind::Check { patches }, repo, needs: j.spec.needs.clone(), avoid: authors, model: String::new() });
                jobs.save(&id);
            }
        }
    }
    work.sort_by_key(|w| w.rank);
    work
}

fn dispatch(core: &Arc<Core>, work: Vec<Work>) {
    for w in work {
        let Some((key, name)) = pick_node(core, &w.needs, &w.avoid, true) else {
            if w.slot == Slot::Integrate {
                // Nobody free: try again next tick.
                let mut jobs = core.jobs.lock().unwrap();
                if let Some(j) = jobs.map.get_mut(&w.job_id) {
                    if j.state == JobState::Integrating {
                        j.state = JobState::Running;
                    }
                }
            }
            continue;
        };
        let task_id = format!("t{}", &throng_swarmnet::random_id()[..14]);
        let now = now_s();
        let spec = TaskSpec {
            task_id: task_id.clone(),
            job_id: w.job_id.clone(),
            repo: w.repo.clone(),
            kind: w.kind.clone(),
            issued_at: now,
            expires_at: now + 300,
            // "no limit" goes out as ten years: older workers clamp it to their own maximum
            timeout_s: crate::config::limit_s(core.cfg.task_timeout_s),
            coordinator: core.cfg.name.clone(),
            to: key.clone(),
        };
        let signed = Signed::seal(&core.id, &spec);
        let hash = signed.body_hash();
        // Record before sending, so a fast result finds it.
        {
            let mut jobs = core.jobs.lock().unwrap();
            jobs.inflight.insert(
                task_id.clone(),
                InFlight {
                    job_id: w.job_id.clone(),
                    slot: Some(w.slot),
                    node_key: key.clone(),
                    task_hash: hash.clone(),
                    deadline: Instant::now() + Duration::from_secs(crate::config::limit_s(core.cfg.task_timeout_s) + 60),
                    up: None,
                    detached: None,
                    live: Liveness { assigned: now_s(), ..Default::default() },
                },
            );
            let Some(j) = jobs.map.get_mut(&w.job_id) else { continue };
            let a = Attempt {
                task_id: task_id.clone(),
                node: name.clone(),
                node_key: key.clone(),
                model: w.model.clone(),
                started: now,
                outcome: "running".into(),
                task_hash: hash.clone(),
                ..Default::default()
            };
            match w.slot {
                Slot::Sub(i) => {
                    let s = &mut j.subs[i];
                    s.state = "running".into();
                    s.attempts.push(a);
                    let t = s.title.clone();
                    j.say(format!("subtask {} \"{t}\" -> {name} on {}", i + 1, w.model));
                }
                Slot::Integrate => {
                    j.integration.push(a);
                    j.say(format!("integration check -> {name}"));
                }
            }
            jobs.save(&w.job_id);
        }
        let sent = core.live.lock().unwrap().get(&key).map(|l| l.writer.send(&Msg::Task { task: signed })).unwrap_or_else(|| Err(std::io::Error::new(std::io::ErrorKind::NotConnected, "gone")));
        if sent.is_err() {
            lose(core, &task_id, "send failed");
        }
    }
}

/// The best connected node for a task: free slots, toolchains, load, link
/// quality (RTT, loss, Wi-Fi signal) from the router's own view.
pub fn pick_node(core: &Core, needs: &[String], avoid: &[String], allow_peers: bool) -> Option<(String, String)> {
    let live = core.live.lock().unwrap();
    let busy = core.jobs.lock().unwrap().busy_by_node();
    let net = core.net.lock().unwrap();
    let mut best: Option<(f64, String, String)> = None;
    for (k, l) in live.iter() {
        let is_peer = l.caps.kind == "peer";
        if is_peer {
            if !(allow_peers && l.has(role::FEDERATE)) {
                continue;
            }
        } else if !l.has(role::RUN) {
            continue;
        }
        // A worker's own report counts too: after a coordinator restart it may
        // still be running tasks this coordinator no longer tracks.
        let mine = busy.get(k).copied().unwrap_or(0);
        let used = if is_peer { mine + l.caps.busy } else { mine.max(l.caps.busy) };
        if l.caps.slots == 0 || used >= l.caps.slots {
            continue;
        }
        if !needs.iter().all(|n| l.caps.toolchains.iter().any(|t| t == n)) {
            continue;
        }
        let free = (l.caps.slots - used) as f64 / l.caps.slots as f64;
        let mut s = free + (l.caps.cores.min(32) as f64 / 32.0) * 0.5;
        s -= (l.caps.load1 / l.caps.cores.max(1) as f64).min(2.0) * 0.3;
        s -= (l.rtt_ms().unwrap_or(50.0) / 200.0).min(1.0) * 0.5;
        s -= l.loss() * 2.0;
        let ip = l.addr.rsplit_once(':').map(|(h, _)| h.trim_matches(['[', ']'])).unwrap_or("");
        if let Some(info) = net.link_info(ip) {
            if let Some(sig) = info.signal {
                if sig < -75 {
                    s -= 0.6;
                } else if sig < -67 {
                    s -= 0.25;
                }
            }
        }
        if is_peer {
            s -= 0.3; // local workers first
        }
        // Avoided nodes (rejected or lost this subtask) rank below all others.
        let rank = if avoid.contains(k) { s - 10.0 } else { s };
        if best.as_ref().map(|b| rank > b.0).unwrap_or(true) {
            best = Some((rank, k.clone(), l.name.clone()));
        }
    }
    best.map(|b| (b.1, b.2))
}

fn timeouts(core: &Arc<Core>) {
    let now = Instant::now();
    let late: Vec<(String, String)> = core.jobs.lock().unwrap().inflight.iter().filter(|(_, f)| f.deadline < now).map(|(t, f)| (t.clone(), f.node_key.clone())).collect();
    for (t, k) in late {
        if let Some(l) = core.live.lock().unwrap().get(&k) {
            let _ = l.writer.send(&Msg::Cancel { task_id: t.clone() });
        }
        lose(core, &t, "timed out");
    }
    // a worker that did not come back within the grace period
    let grace = Duration::from_secs(crate::config::limit_s(core.cfg.reconnect_grace_s));
    let gone: Vec<String> = core.jobs.lock().unwrap().inflight.iter().filter(|(_, f)| f.detached.is_some_and(|d| now.saturating_duration_since(d) > grace)).map(|(t, _)| t.clone()).collect();
    for t in gone {
        lose(core, &t, "node disconnected and did not come back");
    }
}

/// A task ended without a usable result: put its subtask back in the queue.
fn lose(core: &Core, task_id: &str, why: &str) {
    let up = {
        let mut jobs = core.jobs.lock().unwrap();
        let live = jobs.inflight.get(task_id).map(|f| f.live.clone()).unwrap_or_default();
        if let Some(a) = jobs.attempt_mut(task_id) {
            a.outcome = format!("lost: {why}");
            a.finished = Some(now_s());
            a.model_calls = live.model_calls;
            a.out_tokens = live.out_tokens;
        }
        let Some(f) = jobs.inflight.remove(task_id) else { return };
        if let Some(up) = f.up {
            Some(up)
        } else {
            if let Some(j) = jobs.map.get_mut(&f.job_id) {
                match f.slot {
                    Some(Slot::Sub(i)) if j.state == JobState::Running => {
                        j.subs[i].state = "pending".into();
                        j.say(format!("subtask {} lost: {why}", i + 1));
                        // A lost task is an infrastructure event (a restart, a dropped
                        // worker): it goes out again at once and never counts
                        // against the subtask's attempts.
                    }
                    Some(Slot::Integrate) if j.state == JobState::Integrating => {
                        j.state = JobState::Running;
                        j.say(format!("integration check lost: {why}"));
                    }
                    _ => {}
                }
                let id = j.id.clone();
                jobs.save(&id);
            }
            None
        }
    };
    if let Some(up) = up {
        reply_up_failure(core, &up, why);
    }
    core.poke();
}

/// A worker's link dropped: its tasks keep running there. They wait for it
/// to reconnect (`reconnect_grace_s`) instead of starting over elsewhere.
pub fn on_disconnect(core: &Core, key: &str) {
    let mut jobs = core.jobs.lock().unwrap();
    let mut n = 0;
    for f in jobs.inflight.values_mut().filter(|f| f.node_key == key && f.detached.is_none()) {
        f.detached = Some(Instant::now());
        n += 1;
    }
    drop(jobs);
    if n > 0 {
        core.note(format!("{n} task(s) of {} wait for it to reconnect", &key[..key.len().min(12)]));
    }
}

/// A worker (re)connected or reported what it runs (every heartbeat). With
/// the list of tasks it is running (`caps.running`, workers 0.5.11+): its
/// detached tasks resume, and a task it no longer has goes back to the queue
/// at once (after a reconnect), or once [`MISSING_REPORTS`] heartbeats in a
/// row leave it out (connected: the worker lost it, its session process is
/// gone). A task that is listed keeps running for as long as it takes.
/// Without the list (older workers), nothing changes: detached tasks keep
/// waiting for their results.
pub fn reattach(core: &Core, key: &str, running: Option<&[String]>) {
    let Some(running) = running else { return };
    let (mut resumed, mut gone) = (0, vec![]);
    {
        let mut jobs = core.jobs.lock().unwrap();
        for (t, f) in jobs.inflight.iter_mut().filter(|(_, f)| f.node_key == key) {
            let listed = running.iter().any(|r| r == t);
            if f.detached.is_some() {
                if listed {
                    f.detached = None;
                    f.live.missing = 0;
                    resumed += 1;
                } else {
                    gone.push((t.clone(), "node restarted without the task"));
                }
            } else if listed {
                f.live.missing = 0;
            } else {
                f.live.missing += 1;
                if f.live.missing >= MISSING_REPORTS {
                    gone.push((t.clone(), "its worker no longer runs it"));
                }
            }
        }
    }
    if resumed > 0 {
        core.note(format!("{resumed} task(s) of {} resumed after it reconnected", &key[..key.len().min(12)]));
    }
    for (t, why) in gone {
        core.note(format!("task {t}: {why}; sent out again"));
        lose(core, &t, why);
    }
}

/// Attempts that were judged (accepted or rejected): lost and cancelled ones
/// were infrastructure, not the work.
pub fn judged_attempts(s: &Sub) -> u32 {
    s.attempts.iter().filter(|a| a.outcome == "accepted" || a.outcome.starts_with("rejected")).count() as u32
}

pub fn on_progress(core: &Core, key: &str, task_id: &str, note: &str) {
    let mut jobs = core.jobs.lock().unwrap();
    let Some(f) = jobs.inflight.get_mut(task_id).filter(|f| f.node_key == key) else { return };
    f.live.last_activity = now_s();
    let jid = f.job_id.clone();
    if let Some(j) = jobs.map.get_mut(&jid) {
        j.say(format!("{task_id}: {}", note.chars().take(200).collect::<String>()));
    }
}

/// Why a result is not acceptable, or None.
pub fn judge(r: &TaskResult, need_diff: bool) -> Option<String> {
    if !r.ok {
        return Some(format!("did not finish: {}", r.error.clone().unwrap_or_default()));
    }
    match r.verified {
        Some(true) => {}
        Some(false) => return Some(format!("engine check failed: {}", if r.note.is_empty() { &r.summary } else { &r.note })),
        None => return Some("no change to verify".into()),
    }
    if hash_hex(r.diff.as_bytes()) != r.diff_hash {
        return Some("diff does not match its hash".into());
    }
    if need_diff && r.diff.trim().is_empty() {
        return Some("empty diff".into());
    }
    if let Some(inner) = &r.inner {
        match inner.open::<TaskResult>(None) {
            Ok(i) if i.diff_hash == r.diff_hash && i.verified == r.verified => {}
            Ok(_) => return Some("peer result does not match the worker's signed result".into()),
            Err(e) => return Some(format!("worker signature inside peer result: {e}")),
        }
    }
    None
}

pub fn on_result(core: &Arc<Core>, key: &str, signed: Signed) {
    let sign_pub = core.live.lock().unwrap().get(key).map(|l| l.sign_pub);
    let Some(sign_pub) = sign_pub else { return };
    let r: TaskResult = match signed.open(Some(&sign_pub)) {
        Ok(r) => r,
        Err(e) => {
            core.note(format!("result rejected from {}: {e}", &key[..12]));
            return;
        }
    };
    let up = {
        let mut jobs = core.jobs.lock().unwrap();
        match jobs.inflight.get(&r.task_id) {
            // an empty hash: a task restored from a record older than 0.5.12
            Some(f) if f.node_key == key && (f.task_hash == r.task_hash || f.task_hash.is_empty()) => f.up.clone(),
            Some(_) => {
                core.note(format!("result for {} from the wrong node or for another task body: ignored", r.task_id));
                return;
            }
            None => {
                if jobs.recover(&r.task_id, key, &r.task_hash) {
                    core.note(format!("late result for {} (assigned before a restart or a lost link): accepted for judging", r.task_id));
                    None
                } else {
                    core.note(format!("result for unknown or finished task {}: ignored", r.task_id));
                    return;
                }
            }
        }
    };
    if let Some(up) = up {
        core.jobs.lock().unwrap().inflight.remove(&r.task_id);
        forward_up(core, &up, &r, signed);
        core.poke();
        return;
    }
    let short = |s: &str| s.chars().take(12).collect::<String>();
    let signer = match &r.inner {
        Some(i) => format!("{} via {}", short(&i.signer), short(&signed.signer)),
        None => short(&signed.signer),
    };
    let mut jobs = core.jobs.lock().unwrap();
    let Some(f) = jobs.inflight.remove(&r.task_id) else { return };
    // other attempts at the same subtask still in flight (a late result raced a retry)
    let siblings: Vec<(String, String)> = jobs.inflight.iter().filter(|(_, g)| g.job_id == f.job_id && g.slot == f.slot && g.up.is_none()).map(|(t, g)| (t.clone(), g.node_key.clone())).collect();
    let mut cancel: Vec<(String, String)> = vec![];
    let max = core.cfg.max_attempts;
    let Some(j) = jobs.map.get_mut(&f.job_id) else { return };
    let now = now_s();
    let live = f.live.clone();
    let fill = |a: &mut Attempt, outcome: String| {
        a.model_calls = live.model_calls;
        a.out_tokens = live.out_tokens;
        a.finished = Some(now);
        a.outcome = outcome;
        a.summary = r.summary.chars().take(400).collect();
        a.note = r.note.chars().take(400).collect();
        a.verified = r.verified;
        a.signer = signer.clone();
    };
    match f.slot {
        Some(Slot::Sub(i)) if j.state == JobState::Running => {
            let verdict = judge(&r, true);
            let s = &mut j.subs[i];
            if let Some(a) = s.attempts.iter_mut().find(|a| a.task_id == r.task_id) {
                fill(a, verdict.as_ref().map(|w| format!("rejected: {w}")).unwrap_or_else(|| "accepted".into()));
            }
            match verdict {
                None => {
                    s.state = "accepted".into();
                    s.diff = Some(r.diff.clone());
                    cancel = siblings.clone();
                    for (t, _) in &siblings {
                        if let Some(a) = s.attempts.iter_mut().find(|a| &a.task_id == t) {
                            a.outcome = "cancelled: another attempt was accepted".into();
                            a.finished = Some(now);
                        }
                    }
                    let lines = r.diff.lines().filter(|l| (l.starts_with('+') || l.starts_with('-')) && !l.starts_with("+++") && !l.starts_with("---")).count();
                    let msg = format!("subtask {} accepted from {} ({}; {lines} changed lines)", i + 1, r.node, r.summary.lines().last().unwrap_or(""));
                    j.say(msg);
                }
                Some(_) if !siblings.is_empty() => {
                    // another attempt is still working on it: leave the subtask to it
                }
                Some(why) if worker_capacity(&why) => {
                    // The worker refused for capacity (still busy after a
                    // restart, a stale slot count): not a judgement of the
                    // work. The attempt is dropped, not counted, and the
                    // subtask waits a minute before it is sent again.
                    s.attempts.retain(|a| a.task_id != r.task_id);
                    s.state = "pending".into();
                    s.retry_after = now + 60;
                    j.say(format!("subtask {} not taken by {}: {why}; sent again in 60 s", i + 1, r.node));
                }
                Some(why) => {
                    s.rejections += 1;
                    let n = judged_attempts(s);
                    if n >= max {
                        s.state = "failed".into();
                        j.state = JobState::Failed;
                        j.error = Some(format!("subtask {} rejected {n} times; last: {why}", i + 1));
                        j.say(format!("failed: subtask {} rejected {n} times", i + 1));
                    } else {
                        s.state = "pending".into();
                        j.say(format!("subtask {} rejected from {}: {why}; next rung", i + 1, r.node));
                    }
                }
            }
        }
        Some(Slot::Integrate) if j.state == JobState::Integrating => {
            let verdict = judge(&r, false);
            if let Some(a) = j.integration.iter_mut().find(|a| a.task_id == r.task_id) {
                fill(a, verdict.as_ref().map(|w| format!("rejected: {w}")).unwrap_or_else(|| "accepted".into()));
            }
            match verdict {
                None => {
                    let patch = if r.diff.trim().is_empty() { j.subs.iter().filter_map(|s| s.diff.clone()).collect::<Vec<_>>().join("\n") } else { r.diff.clone() };
                    j.patch = Some(patch);
                    j.state = JobState::Done;
                    j.say(format!("done: integration check passed on {} ({})", r.node, r.summary.lines().last().unwrap_or("")));
                }
                Some(why) => {
                    j.state = JobState::Failed;
                    j.error = Some(format!("integration check: {why}"));
                    j.say(format!("failed: integration check on {}: {why}", r.node));
                }
            }
        }
        _ => {}
    }
    let id = j.id.clone();
    let line = format!("job {id}: {:?}", j.state);
    for (t, _) in &cancel {
        jobs.inflight.remove(t);
    }
    jobs.save(&id);
    drop(jobs);
    for (t, k) in cancel {
        if let Some(l) = core.live.lock().unwrap().get(&k) {
            let _ = l.writer.send(&Msg::Cancel { task_id: t });
        }
    }
    core.note(line);
    core.poke();
}

// ---- lending workers to a peer coordinator ----

pub fn on_upstream_task(core: &Arc<Core>, peer: &str, signed: Signed) {
    let (w, sign_pub) = match core.upstream.lock().unwrap().get(peer) {
        Some(u) => (u.writer.clone(), u.sign_pub),
        None => return,
    };
    let spec: TaskSpec = match signed.open(Some(&sign_pub)) {
        Ok(s) => s,
        Err(e) => {
            let _ = w.send(&Msg::Error { reason: format!("task refused: {e}") });
            return;
        }
    };
    let up = UpRef { peer: peer.into(), orig_task_id: spec.task_id.clone(), orig_hash: signed.body_hash() };
    if spec.to != core.noise_b64() {
        return reply_up_failure(core, &up, "task addressed to another node");
    }
    {
        let mut jobs = core.jobs.lock().unwrap();
        if jobs.seen_up.contains(&spec.task_id) {
            drop(jobs);
            return reply_up_failure(core, &up, "task replayed");
        }
        jobs.seen_up.push_back(spec.task_id.clone());
        while jobs.seen_up.len() > 4096 {
            jobs.seen_up.pop_front();
        }
    }
    let Some((key, name)) = pick_node(core, &[], &[], false) else { return reply_up_failure(core, &up, "no free worker") };
    let task_id = format!("t{}", &throng_swarmnet::random_id()[..14]);
    let now = now_s();
    let local = TaskSpec { task_id: task_id.clone(), coordinator: core.cfg.name.clone(), to: key.clone(), issued_at: now, expires_at: now + 300, ..spec.clone() };
    let s = Signed::seal(&core.id, &local);
    core.jobs.lock().unwrap().inflight.insert(
        task_id.clone(),
        InFlight {
            job_id: spec.job_id.clone(),
            slot: None,
            node_key: key.clone(),
            task_hash: s.body_hash(),
            deadline: Instant::now() + Duration::from_secs(crate::config::limit_s(spec.timeout_s) + 60),
            up: Some(up.clone()),
            detached: None,
            live: Liveness { assigned: now_s(), ..Default::default() },
        },
    );
    core.note(format!("peer {peer}: task {} -> {name}", spec.task_id));
    let sent = core.live.lock().unwrap().get(&key).map(|l| l.writer.send(&Msg::Task { task: s }).is_ok()).unwrap_or(false);
    if !sent {
        lose(core, &task_id, "send failed");
    }
}

fn forward_up(core: &Core, up: &UpRef, r: &TaskResult, worker_signed: Signed) {
    let outer = TaskResult { task_id: up.orig_task_id.clone(), task_hash: up.orig_hash.clone(), node: format!("{}/{}", core.cfg.name, r.node), inner: Some(worker_signed), ..r.clone() };
    let s = Signed::seal(&core.id, &outer);
    if let Some(u) = core.upstream.lock().unwrap().get(&up.peer) {
        let _ = u.writer.send(&Msg::Result { result: s });
    }
    core.note(format!("peer {}: result for {} returned (verified {:?})", up.peer, up.orig_task_id, r.verified));
}

fn reply_up_failure(core: &Core, up: &UpRef, why: &str) {
    let r = TaskResult {
        task_id: up.orig_task_id.clone(),
        task_hash: up.orig_hash.clone(),
        node: core.cfg.name.clone(),
        ok: false,
        error: Some(why.into()),
        diff_hash: hash_hex(b""),
        ..Default::default()
    };
    let s = Signed::seal(&core.id, &r);
    if let Some(u) = core.upstream.lock().unwrap().get(&up.peer) {
        let _ = u.writer.send(&Msg::Result { result: s });
    }
}

fn drop_up_tasks(core: &Core, pred: impl Fn(&UpRef) -> bool) {
    let hit: Vec<(String, String)> = core.jobs.lock().unwrap().inflight.iter().filter(|(_, f)| f.up.as_ref().map(&pred).unwrap_or(false)).map(|(t, f)| (t.clone(), f.node_key.clone())).collect();
    for (t, k) in hit {
        core.jobs.lock().unwrap().inflight.remove(&t);
        if let Some(l) = core.live.lock().unwrap().get(&k) {
            let _ = l.writer.send(&Msg::Cancel { task_id: t });
        }
    }
}

pub fn cancel_upstream(core: &Core, peer: &str, orig: &str) {
    drop_up_tasks(core, |u| u.peer == peer && u.orig_task_id == orig);
}

pub fn upstream_lost(core: &Core, peer: &str) {
    drop_up_tasks(core, |u| u.peer == peer);
}

// ---- schedules ----

/// A running build has a subtask waiting to go out.
pub fn builds_waiting(jobs: &Jobs) -> bool {
    jobs.map.values().any(|j| j.state == JobState::Running && j.spec.kind == "code" && j.subs.iter().any(|s| s.state == "pending"))
}

fn cron(core: &Arc<Core>) {
    let minute = now_s() / 60;
    {
        let mut jobs = core.jobs.lock().unwrap();
        if jobs.last_minute == minute {
            return;
        }
        let first = jobs.last_minute == 0;
        jobs.last_minute = minute;
        if first {
            return;
        }
    }
    for s in &core.cfg.schedules {
        let Ok(c) = crate::cron::Cron::parse(&s.cron) else { continue };
        if !c.matches(minute * 60) {
            continue;
        }
        let busy = core.jobs.lock().unwrap().map.values().any(|j| j.state.active() && j.spec.origin.as_deref() == Some(s.name.as_str()));
        if busy {
            core.note(format!("schedule {}: previous run still active, skipped", s.name));
            continue;
        }
        if s.job.kind == "research" && builds_waiting(&core.jobs.lock().unwrap()) {
            core.note(format!("schedule {}: builds are waiting for workers, skipped (research runs at the next time nothing waits)", s.name));
            continue;
        }
        let mut spec = s.job.clone();
        spec.origin = Some(s.name.clone());
        if s.propose {
            spec.goal.push_str(PROPOSE_FORMAT);
        }
        match submit(core, spec, &format!("schedule:{}", s.name)) {
            Ok(id) => core.note(format!("schedule {} started job {id}", s.name)),
            Err(e) => core.note(format!("schedule {}: {e}", s.name)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn res(verified: Option<bool>, diff: &str) -> TaskResult {
        TaskResult { ok: true, verified, diff: diff.into(), diff_hash: hash_hex(diff.as_bytes()), ..Default::default() }
    }
    #[test]
    fn tasks_of_a_worker_that_reconnects_resume_instead_of_starting_over() {
        let dir = std::env::temp_dir().join(format!("throng-router-detach-{}", throng_swarmnet::random_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = crate::config::Config { state_dir: dir, mdns: false, ..Default::default() };
        assert_eq!((cfg.task_timeout_s, cfg.model_timeout_s), (0, 0), "no time limits by default");
        assert_eq!(crate::config::limit_s(0), crate::config::NO_LIMIT_S);
        let core = Core::new(cfg, throng_swarmnet::Identity::generate());
        let sub = |title: &str| Sub {
            title: title.into(),
            state: "running".into(),
            attempts: vec![Attempt { task_id: format!("t-{title}"), outcome: "running".into(), ..Default::default() }],
            ..Default::default()
        };
        {
            let mut jobs = core.jobs.lock().unwrap();
            jobs.map.insert(
                "j1".into(),
                Job {
                    id: "j1".into(),
                    spec: JobSpec { kind: "code".into(), goal: "g".into(), ..Default::default() },
                    state: JobState::Running,
                    submitted_by: "t".into(),
                    created: 0,
                    updated: 0,
                    budget_usd: 1.0,
                    spent_usd: 0.0,
                    subs: vec![sub("a"), sub("b")],
                    integration: vec![],
                    patch: None,
                    report: None,
                    error: None,
                    log: vec![],
                    fetches: 0,
                    retries: 0,
                    retry_at: 0,
                },
            );
            for (i, t) in ["t-a", "t-b"].iter().enumerate() {
                jobs.inflight.insert(
                    t.to_string(),
                    InFlight {
                        job_id: "j1".into(),
                        slot: Some(Slot::Sub(i)),
                        node_key: "workerkey000000".into(),
                        task_hash: "h".into(),
                        deadline: Instant::now() + Duration::from_secs(3600),
                        up: None,
                        detached: None,
                        live: Liveness { assigned: now_s(), ..Default::default() },
                    },
                );
            }
        }
        on_disconnect(&core, "workerkey000000");
        {
            let jobs = core.jobs.lock().unwrap();
            assert_eq!(jobs.inflight.len(), 2, "a dropped link does not lose running tasks");
            assert!(jobs.inflight.values().all(|f| f.detached.is_some()));
        }
        // an old worker (no running list): they keep waiting
        reattach(&core, "workerkey000000", None);
        assert_eq!(core.jobs.lock().unwrap().inflight.len(), 2);
        // it came back still running t-a; t-b is gone (it restarted mid-task)
        reattach(&core, "workerkey000000", Some(&["t-a".to_string()]));
        let jobs = core.jobs.lock().unwrap();
        assert!(jobs.inflight.get("t-a").is_some_and(|f| f.detached.is_none()), "resumed");
        assert!(!jobs.inflight.contains_key("t-b"));
        let j = &jobs.map["j1"];
        assert_eq!((j.subs[0].state.as_str(), j.subs[1].state.as_str()), ("running", "pending"));
        assert!(j.subs[1].attempts[0].outcome.starts_with("lost"));
    }

    #[test]
    fn running_subtasks_survive_a_coordinator_restart_and_late_results_are_recovered() {
        let dir = std::env::temp_dir().join(format!("throng-router-restart-{}", throng_swarmnet::random_id()));
        std::fs::create_dir_all(dir.join("jobs")).unwrap();
        let att = |t: &str, hash: &str, outcome: &str| Attempt { task_id: t.into(), node_key: "wk".into(), task_hash: hash.into(), outcome: outcome.into(), ..Default::default() };
        let job = Job {
            id: "j1".into(),
            spec: JobSpec { kind: "code".into(), goal: "g".into(), ..Default::default() },
            state: JobState::Running,
            submitted_by: "t".into(),
            created: 0,
            updated: 0,
            budget_usd: 1.0,
            spent_usd: 0.0,
            subs: vec![
                Sub { title: "new".into(), state: "running".into(), attempts: vec![att("t-new", "h1", "running")], ..Default::default() },
                Sub { title: "old record".into(), state: "running".into(), attempts: vec![att("t-old", "", "running")], ..Default::default() },
                Sub { title: "no node".into(), state: "running".into(), attempts: vec![Attempt { task_id: "t-x".into(), outcome: "running".into(), ..Default::default() }], ..Default::default() },
                Sub { title: "lost earlier".into(), state: "pending".into(), attempts: vec![att("t-late", "h3", "lost: node disconnected")], ..Default::default() },
            ],
            integration: vec![],
            patch: None,
            report: None,
            error: None,
            log: vec![],
            fetches: 0,
            retries: 0,
            retry_at: 0,
        };
        std::fs::write(dir.join("jobs").join("j1.json"), serde_json::to_vec(&job).unwrap()).unwrap();
        let mut jobs = Jobs::load(&dir);
        let j = &jobs.map["j1"];
        assert_eq!(j.subs[0].state, "running", "kept: it runs on its worker");
        assert_eq!(j.subs[1].state, "running", "an older record (no hash) is kept too");
        assert_eq!(j.subs[2].state, "pending", "no worker on record: started over");
        let f = &jobs.inflight["t-new"];
        assert!(f.detached.is_some() && f.node_key == "wk" && f.task_hash == "h1");
        assert!(jobs.inflight["t-old"].task_hash.is_empty());
        assert!(!jobs.inflight.contains_key("t-x"));
        // a late result for a task given up earlier: tracked again when it matches the record
        assert!(!jobs.recover("t-late", "wk", "other-body"));
        assert!(!jobs.recover("t-late", "another-node", "h3"));
        assert!(jobs.recover("t-late", "wk", "h3"));
        assert_eq!(jobs.inflight["t-late"].slot, Some(Slot::Sub(3)));
        // an attempt that was already judged is never reopened
        jobs.inflight.clear();
        jobs.map.get_mut("j1").unwrap().subs[3].attempts[0].outcome = "rejected: tests fail".into();
        assert!(!jobs.recover("t-late", "wk", "h3"));
    }

    #[test]
    fn higher_priority_jobs_go_first_then_oldest() {
        let job = |id: &str, created: u64, priority: i64| Job {
            id: id.into(),
            spec: JobSpec { kind: "code".into(), goal: "g".into(), priority, ..Default::default() },
            state: JobState::Queued,
            submitted_by: "t".into(),
            created,
            updated: created,
            budget_usd: 1.0,
            spent_usd: 0.0,
            subs: vec![],
            integration: vec![],
            patch: None,
            report: None,
            error: None,
            log: vec![],
            fetches: 0,
            retries: 0,
            retry_at: 0,
        };
        let jobs = [job("a", 1, 0), job("b", 2, 5), job("c", 3, 5), job("d", 0, 1)];
        assert_eq!(by_priority(jobs.iter()), vec!["b", "c", "d", "a"]);
        // priority 0 stays off the wire: older peers see the same spec
        assert!(!serde_json::to_string(&jobs[0].spec).unwrap().contains("priority"));
        assert!(serde_json::to_string(&jobs[1].spec).unwrap().contains("\"priority\":5"));
    }

    fn job_with(id: &str, created: u64, priority: i64, subs: Vec<Sub>) -> Job {
        Job {
            id: id.into(),
            spec: JobSpec { kind: "code".into(), goal: "g".into(), priority, ..Default::default() },
            state: JobState::Running,
            submitted_by: "t".into(),
            created,
            updated: created,
            budget_usd: 1.0,
            spent_usd: 0.0,
            subs,
            integration: vec![],
            patch: None,
            report: None,
            error: None,
            log: vec![],
            fetches: 0,
            retries: 0,
            retry_at: 0,
        }
    }

    fn in_flight(job: &str, i: usize, key: &str) -> InFlight {
        InFlight {
            job_id: job.into(),
            slot: Some(Slot::Sub(i)),
            node_key: key.into(),
            task_hash: "h".into(),
            deadline: Instant::now() + Duration::from_secs(3600),
            up: None,
            detached: None,
            live: Liveness::default(),
        }
    }

    #[test]
    fn free_slots_go_to_the_job_with_the_fewest_running_tasks_so_no_job_starves() {
        let dir = std::env::temp_dir().join(format!("throng-router-fair-{}", throng_swarmnet::random_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut jobs = Jobs::load(&dir);
        let pending = || Sub { title: "p".into(), state: "pending".into(), ..Default::default() };
        let running = || Sub { title: "r".into(), state: "running".into(), ..Default::default() };
        // the skynet case: an old job and a hot (priority) job each hold tasks and keep retrying,
        // a younger job has four subtasks waiting
        jobs.map.insert("old".into(), job_with("old", 1, 0, vec![running(), pending()]));
        jobs.map.insert("hot".into(), job_with("hot", 5, 14, vec![running(), running(), pending()]));
        jobs.map.insert("young".into(), job_with("young", 3, 0, vec![pending(), pending(), pending(), pending()]));
        jobs.inflight.insert("t1".into(), in_flight("old", 0, "w1"));
        jobs.inflight.insert("t2".into(), in_flight("hot", 0, "w2"));
        jobs.inflight.insert("t3".into(), in_flight("hot", 1, "w2"));
        let ladder = vec!["anthropic/m".to_string()];
        let order: Vec<(String, Slot)> = collect_work(&mut jobs, &ladder).into_iter().map(|w| (w.job_id, w.slot)).collect();
        assert_eq!(order[0], ("young".to_string(), Slot::Sub(0)), "a job with nothing running goes first");
        assert_eq!(order[1], ("old".to_string(), Slot::Sub(1)), "then one task each, oldest first among equals");
        assert_eq!(order[2], ("young".to_string(), Slot::Sub(1)));
        assert_eq!(order[3], ("hot".to_string(), Slot::Sub(2)), "priority breaks ties within a rank");
        assert_eq!(order.len(), 6);
        // equal running counts: priority, then age, decide as before
        jobs.inflight.clear();
        let order: Vec<String> = collect_work(&mut jobs, &ladder).into_iter().map(|w| w.job_id).collect();
        assert_eq!(&order[..3], &["hot".to_string(), "old".to_string(), "young".to_string()]);
        assert!(builds_waiting(&jobs));
    }

    #[test]
    fn a_task_its_connected_worker_stops_reporting_goes_out_again_and_a_listed_one_runs_forever() {
        let dir = std::env::temp_dir().join(format!("throng-router-live-{}", throng_swarmnet::random_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = crate::config::Config { state_dir: dir, mdns: false, max_attempts: 1, ..Default::default() };
        let core = Core::new(cfg, throng_swarmnet::Identity::generate());
        let sub = |t: &str| Sub {
            title: t.into(),
            state: "running".into(),
            attempts: vec![Attempt { task_id: t.into(), node_key: "wk".into(), outcome: "running".into(), ..Default::default() }],
            ..Default::default()
        };
        {
            let mut jobs = core.jobs.lock().unwrap();
            jobs.map.insert("j1".into(), job_with("j1", 0, 0, vec![sub("t-a"), sub("t-b")]));
            jobs.inflight.insert("t-a".into(), in_flight("j1", 0, "wk"));
            jobs.inflight.insert("t-b".into(), in_flight("j1", 1, "wk"));
            jobs.touch("t-a", 120);
        }
        let report = ["t-a".to_string()];
        for n in 1..MISSING_REPORTS {
            reattach(&core, "wk", Some(&report));
            let jobs = core.jobs.lock().unwrap();
            assert!(jobs.inflight.contains_key("t-b"), "missing from {n} report(s): could be a report from before the task arrived");
        }
        // an older worker without a list never loses anything
        reattach(&core, "wk", None);
        assert!(core.jobs.lock().unwrap().inflight.contains_key("t-b"));
        reattach(&core, "wk", Some(&report));
        {
            let jobs = core.jobs.lock().unwrap();
            assert!(!jobs.inflight.contains_key("t-b"), "gone from its worker: back in the queue");
            let j = &jobs.map["j1"];
            assert_eq!(j.subs[1].state, "pending");
            assert_eq!(j.state, JobState::Running, "an infrastructure loss never fails the job, even with max_attempts 1");
            assert!(j.subs[1].attempts[0].outcome.contains("no longer runs it"));
            assert_eq!(judged_attempts(&j.subs[1]), 0, "not counted as an attempt");
            let a = &jobs.inflight["t-a"];
            assert_eq!((a.live.missing, a.live.model_calls, a.live.out_tokens), (0, 1, 120), "listed every time: keeps running, with its evidence");
            assert!(jobs.tasks().as_array().unwrap().iter().any(|t| t["task_id"] == "t-a" && t["out_tokens"] == 120));
        }
        // a report that lists it again resets the count
        {
            let mut jobs = core.jobs.lock().unwrap();
            jobs.inflight.insert("t-c".into(), in_flight("j1", 1, "wk"));
        }
        reattach(&core, "wk", Some(&report));
        reattach(&core, "wk", Some(&["t-a".to_string(), "t-c".to_string()]));
        reattach(&core, "wk", Some(&report));
        reattach(&core, "wk", Some(&report));
        assert!(core.jobs.lock().unwrap().inflight.contains_key("t-c"));
    }

    #[test]
    fn later_subtasks_build_on_accepted_ones_in_acceptance_order() {
        let acc = |at: u64, d: &str| Sub {
            state: "accepted".into(),
            diff: Some(d.into()),
            attempts: vec![Attempt { outcome: "accepted".into(), finished: Some(at), ..Default::default() }],
            ..Default::default()
        };
        let pend = Sub { state: "pending".into(), ..Default::default() };
        let j = job_with("j", 0, 0, vec![acc(20, "+second\n"), pend.clone(), acc(10, "+first\n"), acc(30, "  \n")]);
        assert_eq!(accepted_in_order(&j), vec!["+first\n".to_string(), "+second\n".to_string()], "accepted order; empty diffs left out");
        let dir = std::env::temp_dir().join(format!("throng-router-base-{}", throng_swarmnet::random_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut jobs = Jobs::load(&dir);
        jobs.map.insert("j".into(), j);
        let w = collect_work(&mut jobs, &["anthropic/m".to_string()]);
        let TaskKind::Agent { base_patches, prompt, .. } = &w[0].kind else { panic!() };
        assert_eq!(base_patches.len(), 2);
        assert!(prompt.contains("already contains the 2 part(s)"));
    }

    #[test]
    fn tool_calls_in_model_requests_are_progress_evidence() {
        let body = r#"{"model":"m","messages":[{"role":"user","content":"go"},{"role":"assistant","content":[{"type":"tool_use","name":"read_file"}]},{"role":"user","content":"r"},{"role":"assistant","content":[{"type":"text","text":"x"},{"type":"tool_use","name":"write_file"},{"type":"tool_use","name":"run"},{"type":"tool_use","name":"check"}]},{"role":"user","content":"ok"}]}"#;
        assert_eq!(tool_calls_in_request(body), (1, 1, 1), "only the newest assistant turn counts");
        let oa = r#"{"messages":[{"role":"assistant","tool_calls":[{"function":{"name":"edit_file"}},{"function":{"name":"edit_file"}}]}]}"#;
        assert_eq!(tool_calls_in_request(oa), (2, 0, 0));
        assert_eq!(tool_calls_in_request("not json"), (0, 0, 0));
        let dir = std::env::temp_dir().join(format!("throng-router-tools-{}", throng_swarmnet::random_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut jobs = Jobs::load(&dir);
        jobs.inflight.insert("t".into(), in_flight("j", 0, "w"));
        jobs.touch("t", 500);
        assert_eq!(jobs.inflight["t"].live.tokens_since_artifact, 500);
        jobs.saw_request("t", body);
        let l = &jobs.inflight["t"].live;
        assert_eq!((l.edits, l.commands, l.checks, l.tokens_since_artifact), (1, 1, 1, 0));
    }

    #[test]
    fn each_session_keeps_its_own_model_slot_and_the_last_is_the_coordinators() {
        let dir = std::env::temp_dir().join(format!("throng-router-slot-{}", throng_swarmnet::random_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut jobs = Jobs::load(&dir);
        for t in ["a", "b", "c"] {
            jobs.inflight.insert(t.into(), in_flight("j", 0, "w"));
        }
        assert_eq!(jobs.model_slot("a", 0), None, "not configured");
        assert_eq!(jobs.model_slot("a", 1), None);
        assert_eq!(jobs.model_slot("a", 3), Some(0));
        assert_eq!(jobs.model_slot("b", 3), Some(1));
        assert_eq!(jobs.model_slot("a", 3), Some(0), "kept");
        assert!(jobs.model_slot("c", 3).unwrap() < 2, "never the coordinator's slot");
        assert!(crate::gateway::pin_slot(r#"{"model":"m"}"#, 1).contains(r#""id_slot":1"#));
        assert_eq!(crate::gateway::pin_slot("x", 1), "x");
    }

    #[test]
    fn metrics_count_productive_output() {
        assert_eq!(passed_tests("PASS test, 12 passed, 0 failed (1 unit(s): 1 cached, 0 ran; Hit) in 0 ms"), 12);
        assert_eq!(passed_tests("PASS test (1 unit(s): 1 cached, 0 ran; Hit)"), 0);
        let dir = std::env::temp_dir().join(format!("throng-router-metrics-{}", throng_swarmnet::random_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut jobs = Jobs::load(&dir);
        let now = now_s();
        let att = |o: &str, toks: u64| Attempt { outcome: o.into(), finished: Some(now), out_tokens: toks, model_calls: 2, summary: "PASS test, 3 passed, 0 failed".into(), ..Default::default() };
        let s1 = Sub { state: "accepted".into(), diff: Some("+++ b/x\n+a\n+b\n-c\n".into()), attempts: vec![att("rejected: did not finish: x", 50), att("accepted", 100)], ..Default::default() };
        let s2 = Sub { state: "pending".into(), attempts: vec![att("lost: node restarted without the task", 10)], ..Default::default() };
        jobs.map.insert("j".into(), job_with("j", 0, 0, vec![s1, s2]));
        let m = jobs.metrics(now - 3600);
        assert_eq!((m["accepted_subtasks"].as_u64(), m["rejected"].as_u64(), m["lost_infrastructure"].as_u64()), (Some(1), Some(1), Some(1)));
        assert_eq!(m["lines_changed_accepted"], 3);
        assert_eq!(m["tests_passed_accepted"], 3);
        assert_eq!(m["out_tokens_finished"], 160);
        assert_eq!(m["tokens_per_accepted_subtask"], 100);
    }

    #[test]
    fn judge_accepts_only_verified_matching_diffs() {
        assert!(judge(&res(Some(true), "+x\n"), true).is_none());
        assert!(judge(&res(Some(false), "+x\n"), true).is_some());
        assert!(judge(&res(None, ""), true).is_some());
        assert!(judge(&res(Some(true), ""), true).is_some());
        assert!(judge(&res(Some(true), ""), false).is_none());
        let mut r = res(Some(true), "+x\n");
        r.diff = "+y\n".into();
        assert!(judge(&r, true).unwrap().contains("hash"));
        let mut r = res(Some(true), "+x\n");
        r.ok = false;
        assert!(judge(&r, true).is_some());
        // A peer result whose inner worker result disagrees is refused.
        let w = throng_swarmnet::Identity::generate();
        let mut r = res(Some(true), "+x\n");
        r.inner = Some(Signed::seal(&w, &res(Some(false), "+x\n")));
        assert!(judge(&r, true).is_some());
        r.inner = Some(Signed::seal(&w, &res(Some(true), "+x\n")));
        assert!(judge(&r, true).is_none());
    }
}

/// The diffs of a job's accepted subtasks, in the order they were accepted.
pub fn accepted_in_order(j: &Job) -> Vec<String> {
    let mut v: Vec<(u64, usize, String)> = j
        .subs
        .iter()
        .enumerate()
        .filter(|(_, s)| s.state == "accepted")
        .filter_map(|(i, s)| {
            let at = s.attempts.iter().find(|a| a.outcome == "accepted").and_then(|a| a.finished).unwrap_or(0);
            s.diff.clone().filter(|d| !d.trim().is_empty()).map(|d| (at, i, d))
        })
        .collect();
    v.sort();
    v.into_iter().map(|(_, _, d)| d).collect()
}

/// Tests passed, from an engine check summary ("PASS test, 12 passed, 0 failed").
pub fn passed_tests(summary: &str) -> u64 {
    summary.split(|c: char| c == ',' || c == '(' || c == ';').filter_map(|p| p.trim().strip_suffix(" passed")).filter_map(|n| n.trim().parse::<u64>().ok()).sum()
}

/// A worker's refusal for capacity, not for the work.
pub fn worker_capacity(why: &str) -> bool {
    let w = why.to_ascii_lowercase();
    w.contains("no free slot") || w.contains("task replayed")
}
