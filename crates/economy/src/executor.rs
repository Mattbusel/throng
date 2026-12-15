//! The executor: cleared jobs go to throng's router, outcomes come back.
//!
//! Each tick (nothing stays resident) the executor:
//!
//! 1. polls every job it sent to the router (`GET /api/jobs/<id>` on the
//!    control API, bearer token) and records the outcome in `jobs.jsonl`:
//!    `dispatched` -> `done` (result, artifacts under `artifacts/<job>/`)
//!    or `failed` (a machine-readable `code` and the reason);
//! 2. sends queued jobs to the router (`POST /api/jobs`), after checking the
//!    action against the policy again, at execution time.
//!
//! Per action kind (no strategy logic here; the node decides what to do):
//!
//! * `local_work`: a router job whose goal is the action's description plus
//!   the node's standing constraints (the constraints files and the limits
//!   it was cleared under). A `code` job on the strategy's workspace repo,
//!   worked by the swarm's workers and accepted only when throng's engine
//!   verified it; or a `research` job on the coordinator (`local_work =
//!   "research"`, or no workspace). An accepted patch is committed to the
//!   workspace so the next job builds on it.
//! * outward kinds (`expose_service`, `publish_listing`, `set_price`,
//!   `submit_work`, `send_message`, `create_account`, `accept_terms`,
//!   `deliver`, `spend`, `move_money`): a router agent prepares the side
//!   effect (it can research, never act) and names it in an `effect` block;
//!   the policy gate here then checks the effect against the cleared action
//!   and against the policy as it stands at that moment (stop, limits,
//!   spendable balance, message caps, opt-outs, payout destinations), logs
//!   the decision in the hash-chained actions log (`stage: execute`) and
//!   only then runs the configured tool (`effectors`) that performs it.
//!   A router agent has no credentials and no tool with outward effects, so
//!   it cannot do anything the policy forbids.
//! * A kind the node has no tool for, or that needs a capability it lacks
//!   (a public inbound endpoint behind the owner's NAT), fails at once with
//!   `missing_capability:...`. The executor never opens ports or builds
//!   tunnels.
//!
//! A spend is booked in the ledger when its job is queued; when the spend
//! does not happen (refused, failed, missing tool) the executor releases it
//! (`spend:node` `<job>:released`), so the spendable balance is exact.

use crate::actions::{is_stopped, limits_of, ActionLog, Contacts};
use crate::coordinator::{FileCoordinator, JobRec, JobState};
use crate::ledger::{from_usd, Kind, Ledger, NewEntry};
use crate::node::{build_ctx_with, Attribution};
use crate::policy::{Action, Contact, Ctx, Policy, Verdict};
use crate::util::{day, now, write_atomic};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{IpAddr, TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExecutorCfg {
    /// throng-router control API, e.g. `http://127.0.0.1:7788` (plain HTTP,
    /// loopback or private addresses only). Empty: no executor.
    pub router_url: String,
    /// File holding the control API's bearer token (`<state_dir>/api_token`).
    pub token_file: PathBuf,
    /// Text files appended to every job's goal as standing constraints
    /// (commercial rules, limits).
    pub constraints_files: Vec<PathBuf>,
    /// The node's objective (e.g. `/etc/throng-objective/goal.txt`), given
    /// verbatim to every model that reasons for the node (router jobs).
    pub objective_files: Vec<PathBuf>,
    /// Router jobs whose reports may carry proposed opportunities: their
    /// `origin` (a schedule name, e.g. `objective`). Their ```opportunity
    /// blocks go into the node's inbox, to be validated like any other.
    pub proposal_origins: Vec<String>,
    /// How `local_work` runs: `code` (workers change the workspace repo,
    /// verified), `research` (a report on the coordinator), or `auto`
    /// (`code` when a workspace is configured).
    pub local_work: String,
    /// Workspace checkouts kept by the executor, one git repo per strategy
    /// (`<dir>/<strategy>`); accepted patches are committed there.
    pub workspace_dir: Option<PathBuf>,
    /// URL workers clone (`{strategy}` is replaced). Empty: `file://` of the
    /// workspace checkout (workers on the same host).
    pub workspace_repo: String,
    /// User that owns the workspace (the worker's user), e.g. `throngw`.
    pub workspace_owner: String,
    /// Toolchains a worker must have for code jobs.
    pub needs: Vec<String>,
    /// Outward actions are prepared by a router agent before the gate runs
    /// them (`false`: the gate runs the cleared action as it is).
    pub prepare_outward: bool,
    /// Tools that perform outward side effects, keyed `kind:platform` or
    /// `kind` (e.g. `send_message:email`). Each gets
    /// `{"job","strategy","action"}` on stdin; exit 0 means done.
    pub effectors: BTreeMap<String, PathBuf>,
    /// What the node can do beyond its tools: `public_inbound_endpoint`.
    pub capabilities: Vec<String>,
    /// The public HTTPS base of the router's service gateway behind an
    /// outbound tunnel (e.g. `https://skynet.example.ts.net`). Set: the node
    /// has a public inbound endpoint and `expose_service` is built in (a
    /// route `/<name>/` on the gateway, written to `services_file`).
    pub public_base_url: String,
    /// The gateway's routes (throng-router `<state_dir>/services.json`).
    pub services_file: PathBuf,
    /// Owner of `services_file` (the router's user).
    pub services_owner: String,
    pub max_dispatch_per_tick: usize,
    /// Jobs running on the router at once.
    pub max_running: usize,
    pub job_timeout_hours: u64,
    pub effector_timeout_s: u64,
    /// The router refuses longer goals.
    pub max_goal_chars: usize,
}

impl Default for ExecutorCfg {
    fn default() -> Self {
        ExecutorCfg {
            router_url: String::new(),
            token_file: PathBuf::from("/etc/throng/api_token"),
            constraints_files: vec![],
            objective_files: vec![],
            proposal_origins: vec![],
            local_work: "auto".into(),
            workspace_dir: None,
            workspace_repo: String::new(),
            workspace_owner: String::new(),
            needs: vec![],
            prepare_outward: true,
            effectors: BTreeMap::new(),
            capabilities: vec![],
            public_base_url: String::new(),
            services_file: PathBuf::from("/etc/throng/services.json"),
            services_owner: String::new(),
            max_dispatch_per_tick: 4,
            max_running: 4,
            job_timeout_hours: 24,
            effector_timeout_s: 120,
            max_goal_chars: 32_000,
        }
    }
}

impl ExecutorCfg {
    pub fn enabled(&self) -> bool {
        !self.router_url.trim().is_empty()
    }
    pub fn has_public_endpoint(&self) -> bool {
        !self.public_base_url.trim().is_empty() || self.capabilities.iter().any(|c| c == "public_inbound_endpoint")
    }
    fn builtin_expose(&self) -> bool {
        self.public_base_url.trim().starts_with("https://")
    }
}

/// Why a router call did not work.
#[derive(Debug, Clone, PartialEq)]
pub enum RouterErr {
    /// Not reachable or not answering: try again next tick.
    Unreachable(String),
    /// It answered and refused.
    Rejected(String),
}

impl std::fmt::Display for RouterErr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RouterErr::Unreachable(s) => write!(f, "router unreachable: {s}"),
            RouterErr::Rejected(s) => write!(f, "router refused: {s}"),
        }
    }
}

/// The router's control API as the executor uses it.
pub trait RouterApi {
    fn submit(&mut self, spec: &Value) -> std::result::Result<String, RouterErr>;
    /// The job, or None when the router does not know it.
    fn job(&mut self, id: &str) -> std::result::Result<Option<Value>, RouterErr>;
    fn cancel(&mut self, id: &str) -> std::result::Result<(), RouterErr>;
    /// Summaries of the router's recent jobs (`GET /api/jobs`).
    fn list(&mut self) -> std::result::Result<Vec<Value>, RouterErr> {
        Ok(vec![])
    }
}

/// Runs the tools that perform outward side effects.
pub trait Effectors {
    /// Ok(stdout) when the tool reported success.
    fn run(&mut self, tool: &Path, input: &Value, timeout: Duration) -> std::result::Result<String, String>;
}

/// Plain HTTP/1.1 to the control API (it is HTTP by design and bound to
/// loopback or the LAN); the token never leaves loopback/private addresses.
pub struct HttpRouter {
    host: String,
    port: u16,
    token: String,
}

impl HttpRouter {
    pub fn new(url: &str, token_file: &Path) -> Result<HttpRouter> {
        let rest = url.trim().strip_prefix("http://").context("executor.router_url must be http://host:port (the control API)")?;
        let hostport = rest.split('/').next().unwrap_or("");
        let (host, port) = match hostport.rsplit_once(':') {
            Some((h, p)) => (h.trim_matches(['[', ']']).to_string(), p.parse::<u16>().context("router_url port")?),
            None => (hostport.to_string(), 80),
        };
        let local = host == "localhost"
            || host.parse::<IpAddr>().is_ok_and(|ip| match ip {
                IpAddr::V4(v) => v.is_loopback() || v.is_private() || v.is_link_local(),
                IpAddr::V6(v) => v.is_loopback() || (v.segments()[0] & 0xfe00) == 0xfc00,
            });
        anyhow::ensure!(local, "executor.router_url must be a loopback or private address (the bearer token is sent in clear over HTTP)");
        let token = std::fs::read_to_string(token_file).with_context(|| format!("read the router token {}", token_file.display()))?.trim().to_string();
        anyhow::ensure!(!token.is_empty(), "router token file {} is empty", token_file.display());
        Ok(HttpRouter { host, port, token })
    }

    fn call(&self, method: &str, path: &str, body: Option<&str>) -> std::result::Result<(u16, String), RouterErr> {
        let addrs: Vec<_> = (self.host.as_str(), self.port).to_socket_addrs().map_err(|e| RouterErr::Unreachable(format!("resolve {}: {e}", self.host)))?.collect();
        let addr = addrs.first().ok_or_else(|| RouterErr::Unreachable("no address".into()))?;
        let mut s = TcpStream::connect_timeout(addr, Duration::from_secs(5)).map_err(|e| RouterErr::Unreachable(format!("connect {addr}: {e}")))?;
        s.set_read_timeout(Some(Duration::from_secs(30))).ok();
        s.set_write_timeout(Some(Duration::from_secs(30))).ok();
        let body = body.unwrap_or("");
        let req = format!(
            "{method} {path} HTTP/1.1\r\nHost: {}:{}\r\nAuthorization: Bearer {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            self.host,
            self.port,
            self.token,
            body.len()
        );
        s.write_all(req.as_bytes()).map_err(|e| RouterErr::Unreachable(format!("send: {e}")))?;
        let mut buf = Vec::new();
        s.take(64 << 20).read_to_end(&mut buf).map_err(|e| RouterErr::Unreachable(format!("read: {e}")))?;
        let text = String::from_utf8_lossy(&buf).into_owned();
        let (head, body) = text.split_once("\r\n\r\n").ok_or_else(|| RouterErr::Unreachable("bad HTTP response".into()))?;
        let code = head.split_whitespace().nth(1).and_then(|c| c.parse::<u16>().ok()).ok_or_else(|| RouterErr::Unreachable("bad status line".into()))?;
        if code == 401 {
            return Err(RouterErr::Unreachable("401: the router refused the bearer token".into()));
        }
        Ok((code, body.to_string()))
    }
}

impl RouterApi for HttpRouter {
    fn submit(&mut self, spec: &Value) -> std::result::Result<String, RouterErr> {
        let (code, body) = self.call("POST", "/api/jobs", Some(&spec.to_string()))?;
        let v: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
        match (code, v["id"].as_str()) {
            (201, Some(id)) => Ok(id.to_string()),
            (503, _) => Err(RouterErr::Unreachable("router busy".into())),
            _ => Err(RouterErr::Rejected(format!("HTTP {code}: {}", v["error"].as_str().unwrap_or(&body).chars().take(300).collect::<String>()))),
        }
    }

    fn job(&mut self, id: &str) -> std::result::Result<Option<Value>, RouterErr> {
        let (code, body) = self.call("GET", &format!("/api/jobs/{id}"), None)?;
        if code != 200 {
            return Err(RouterErr::Unreachable(format!("HTTP {code}")));
        }
        let v: Value = serde_json::from_str(&body).map_err(|e| RouterErr::Unreachable(format!("job JSON: {e}")))?;
        Ok(if v["error"] == "no such job" { None } else { Some(v) })
    }

    fn cancel(&mut self, id: &str) -> std::result::Result<(), RouterErr> {
        self.call("POST", &format!("/api/jobs/{id}/cancel"), Some("")).map(|_| ())
    }

    fn list(&mut self) -> std::result::Result<Vec<Value>, RouterErr> {
        let (code, body) = self.call("GET", "/api/jobs", None)?;
        if code != 200 {
            return Err(RouterErr::Unreachable(format!("HTTP {code}")));
        }
        Ok(serde_json::from_str::<Value>(&body).ok().and_then(|v| v.as_array().cloned()).unwrap_or_default())
    }
}

/// Effectors are local executables; the node's environment (its env file)
/// is their only source of credentials.
pub struct CommandEffectors;

impl Effectors for CommandEffectors {
    fn run(&mut self, tool: &Path, input: &Value, timeout: Duration) -> std::result::Result<String, String> {
        let mut child = Command::new(tool).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| format!("start {}: {e}", tool.display()))?;
        if let Some(mut i) = child.stdin.take() {
            let _ = i.write_all(input.to_string().as_bytes());
        }
        let mut out = child.stdout.take();
        let mut err = child.stderr.take();
        let ro = std::thread::spawn(move || {
            let mut s = Vec::new();
            if let Some(o) = out.as_mut() {
                let _ = o.take(1 << 20).read_to_end(&mut s);
            }
            s
        });
        let re = std::thread::spawn(move || {
            let mut s = Vec::new();
            if let Some(e) = err.as_mut() {
                let _ = e.take(64 << 10).read_to_end(&mut s);
            }
            s
        });
        let start = Instant::now();
        let status = loop {
            match child.try_wait() {
                Ok(Some(s)) => break s,
                Ok(None) if start.elapsed() > timeout => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!("{} timed out after {}s", tool.display(), timeout.as_secs()));
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(100)),
                Err(e) => return Err(format!("wait: {e}")),
            }
        };
        let out = String::from_utf8_lossy(&ro.join().unwrap_or_default()).into_owned();
        let err = String::from_utf8_lossy(&re.join().unwrap_or_default()).into_owned();
        if status.success() {
            Ok(out)
        } else {
            Err(format!("exit {}: {}", status.code().unwrap_or(-1), err.lines().rev().take(3).collect::<Vec<_>>().join(" | ").chars().take(300).collect::<String>()))
        }
    }
}

pub const OUTWARD: &[&str] = &["expose_service", "publish_listing", "set_price", "submit_work", "send_message", "create_account", "accept_terms", "deliver", "spend", "move_money"];

fn platform_of(a: &Action) -> Option<&str> {
    use Action::*;
    match a {
        CreateAccount { platform }
        | AcceptTerms { platform, .. }
        | SendMessage { platform, .. }
        | PublishListing { platform, .. }
        | SetPrice { platform, .. }
        | SubmitWork { platform, .. }
        | Spend { platform, .. } => Some(platform),
        _ => None,
    }
}

/// The effect a router agent named must be the cleared action, with only
/// its free text refined: same kind, platform, recipients, identity,
/// destination and price; amounts never above what was cleared.
pub fn effect_matches(cleared: &Action, effect: &Action) -> std::result::Result<(), String> {
    use Action::*;
    let same = |ok: bool, what: &str| if ok { Ok(()) } else { Err(format!("the effect changes the cleared {what}")) };
    match (cleared, effect) {
        (SendMessage { channel: c1, platform: p1, to: t1, as_identity: i1, .. }, SendMessage { channel: c2, platform: p2, to: t2, as_identity: i2, .. }) => {
            same(c1 == c2 && p1.eq_ignore_ascii_case(p2), "channel or platform")?;
            same(t1.iter().map(|s| s.trim().to_ascii_lowercase()).eq(t2.iter().map(|s| s.trim().to_ascii_lowercase())), "recipients")?;
            same(i1.eq_ignore_ascii_case(i2), "identity")
        }
        (PublishListing { platform: p1, price_usd: a, .. }, PublishListing { platform: p2, price_usd: b, .. }) => {
            same(p1.eq_ignore_ascii_case(p2), "platform")?;
            same(a == b, "price")
        }
        (SetPrice { platform: p1, item: i1, price_usd: a }, SetPrice { platform: p2, item: i2, price_usd: b }) => same(p1.eq_ignore_ascii_case(p2) && i1 == i2 && a == b, "platform, item or price"),
        (SubmitWork { platform: p1, target: t1, .. }, SubmitWork { platform: p2, target: t2, .. }) => same(p1.eq_ignore_ascii_case(p2) && t1 == t2, "platform or target"),
        (CreateAccount { platform: p1 }, CreateAccount { platform: p2 }) => same(p1.eq_ignore_ascii_case(p2), "platform"),
        (AcceptTerms { platform: p1, document: d1 }, AcceptTerms { platform: p2, document: d2 }) => same(p1.eq_ignore_ascii_case(p2) && d1 == d2, "platform or document"),
        (ExposeService { name: n1, port: a }, ExposeService { name: n2, port: b }) => same(n1 == n2 && a == b, "service"),
        (Deliver { buyer: b1, item: i1, paid: p1 }, Deliver { buyer: b2, item: i2, paid: p2 }) => same(b1 == b2 && i1 == i2 && p1 == p2, "buyer, item or payment state"),
        (Spend { platform: p1, usd: a, strategy: s1, .. }, Spend { platform: p2, usd: b, strategy: s2, .. }) => {
            same(p1.eq_ignore_ascii_case(p2) && s1 == s2, "platform or strategy")?;
            same(b.is_finite() && *b > 0.0 && *b <= *a + 1e-9, "amount (it may only go down)")
        }
        (MoveMoney { from: f1, to: t1, usd: a }, MoveMoney { from: f2, to: t2, usd: b }) => {
            same(f1 == f2 && t1.trim().eq_ignore_ascii_case(t2.trim()), "source or destination")?;
            same(b.is_finite() && *b > 0.0 && *b <= *a + 1e-9, "amount (it may only go down)")
        }
        _ => Err(format!("the effect is a {} but the cleared action is a {}", effect.kind(), cleared.kind())),
    }
}

/// The effect a router agent named: the last fenced ```effect block of its
/// report. `Ok(None)`: it chose not to execute (`null`).
pub fn parse_effect(report: &str) -> std::result::Result<Option<Action>, String> {
    let i = report.rfind("```effect").ok_or("the agent's report has no ```effect block")?;
    let rest = &report[i + "```effect".len()..];
    let end = rest.find("```").ok_or("unterminated ```effect block")?;
    let body = rest[..end].trim();
    if body == "null" {
        return Ok(None);
    }
    serde_json::from_str::<Action>(body).map(Some).map_err(|e| format!("the effect block is not an action: {e}"))
}

pub struct Executor<'a> {
    home: PathBuf,
    cfg: &'a ExecutorCfg,
    policy: &'a Policy,
    router: Option<Box<dyn RouterApi + 'a>>,
    effectors: Box<dyn Effectors + 'a>,
    notes: Vec<String>,
}

enum Gate {
    Done(String, Vec<String>),
    Failed(String, String, Vec<String>),
}

impl<'a> Executor<'a> {
    pub fn new(home: &Path, cfg: &'a ExecutorCfg, policy: &'a Policy) -> Executor<'a> {
        let mut notes = vec![];
        let router: Option<Box<dyn RouterApi>> = match HttpRouter::new(&cfg.router_url, &cfg.token_file) {
            Ok(r) => Some(Box::new(r)),
            Err(e) => {
                notes.push(format!("router not usable, jobs stay queued: {e:#}"));
                None
            }
        };
        Executor { home: home.to_path_buf(), cfg, policy, router, effectors: Box::new(CommandEffectors), notes }
    }

    /// With a given router and effectors (tests, other transports).
    pub fn with(home: &Path, cfg: &'a ExecutorCfg, policy: &'a Policy, router: Box<dyn RouterApi + 'a>, effectors: Box<dyn Effectors + 'a>) -> Executor<'a> {
        Executor { home: home.to_path_buf(), cfg, policy, router: Some(router), effectors, notes: vec![] }
    }

    /// One pass: outcomes of running jobs first, then queued jobs out.
    pub fn run(&mut self, ledger: &mut Ledger, log: &mut ActionLog, contacts: &mut Contacts, coord: &mut FileCoordinator) -> Result<Vec<String>> {
        if self.router.is_some() {
            self.poll(ledger, log, contacts, coord)?;
            self.dispatch(ledger, log, contacts, coord)?;
            self.harvest()?;
        }
        Ok(std::mem::take(&mut self.notes))
    }

    fn note(&mut self, s: String) {
        self.notes.push(s);
    }

    fn attr(&self) -> Attribution {
        Attribution::load(&self.home)
    }

    /// The policy context at execution time, without this job's own
    /// reservation (its booked spend, its message and the recipient mark),
    /// so the job is judged once, as it stands now.
    pub fn ctx_for(&self, rec: &JobRec, ledger: &Ledger, log: &ActionLog, contacts: &Contacts) -> Ctx {
        let t = now();
        let mut ctx = build_ctx_with(&self.home, ledger, log, contacts, t, &self.attr());
        let today = day(t);
        match &rec.job.action {
            Action::Spend { usd, strategy, .. } => {
                let booked = ledger.has("spend:node", &rec.job.id, true) && !ledger.has("spend:node", &format!("{}:released", rec.job.id), true);
                if booked {
                    ctx.realized_net_usd += usd;
                    ctx.reinvested_usd -= usd;
                    if rec.job.reserved["day"].as_str() == Some(today.as_str()) {
                        ctx.spent_today_usd -= usd;
                    }
                    let tag = rec.job.strategy.clone().or_else(|| strategy.clone()).unwrap_or_else(|| "(none)".into());
                    if let Some(v) = ctx.strategy_spent_usd.get_mut(&tag) {
                        *v -= usd;
                    }
                }
            }
            Action::SendMessage { .. } => {
                let mine_today = log.records().iter().any(|r| r.stage.is_none() && r.job.as_deref() == Some(rec.job.id.as_str()) && r.verdict.is_allow() && day(r.ts) == today);
                if mine_today {
                    ctx.messages_today = ctx.messages_today.saturating_sub(1);
                }
                if let Some(before) = rec.job.reserved["contacts_before"].as_object() {
                    for (who, c) in before {
                        match serde_json::from_value::<Option<Contact>>(c.clone()).ok().flatten() {
                            Some(c) => {
                                // keep what happened since (opt-outs, replies)
                                let now_c = ctx.contacts.get(who).cloned().unwrap_or_default();
                                ctx.contacts.insert(who.clone(), Contact { opted_out: c.opted_out || now_c.opted_out, replied: c.replied || now_c.replied, ..c });
                            }
                            None => {
                                let now_c = ctx.contacts.get(who).cloned().unwrap_or_default();
                                ctx.contacts.insert(who.clone(), Contact { opted_out: now_c.opted_out, ..Contact::default() });
                            }
                        }
                    }
                }
            }
            _ => {}
        }
        ctx
    }

    fn release_spend(&mut self, rec: &JobRec, ledger: &mut Ledger, why: &str) -> Result<()> {
        if let Action::Spend { usd, strategy, .. } = &rec.job.action {
            if ledger.has("spend:node", &rec.job.id, true) {
                let tag = rec.job.strategy.clone().or_else(|| strategy.clone());
                if ledger.append(NewEntry::usd(now(), "spend:node", &format!("{}:released", rec.job.id), Kind::Cost, from_usd(*usd), true, &format!("not spent: {why}")).tagged(tag))? {
                    self.note(format!("{}: released the ${usd:.2} booked for it", rec.job.id));
                }
            }
        }
        Ok(())
    }

    fn fail(&mut self, rec: &JobRec, ledger: &mut Ledger, coord: &mut FileCoordinator, code: &str, why: &str, artifacts: Vec<String>) -> Result<()> {
        self.release_spend(rec, ledger, &format!("{code}: {why}"))?;
        coord.failed(&rec.job.id, code, why, artifacts)?;
        self.note(format!("{} ({}) failed [{code}]: {}", rec.job.id, rec.job.action.kind(), why.chars().take(240).collect::<String>()));
        Ok(())
    }

    fn effector_for(&self, a: &Action) -> Option<PathBuf> {
        let k = a.kind();
        platform_of(a).and_then(|p| self.cfg.effectors.get(&format!("{k}:{}", p.to_ascii_lowercase()))).or_else(|| self.cfg.effectors.get(k)).cloned()
    }

    /// `Some((code, reason))` when the node cannot perform this kind at all.
    pub fn missing_capability(&self, a: &Action) -> Option<(String, String)> {
        let k = a.kind();
        if matches!(a, Action::ExposeService { .. }) && self.cfg.builtin_expose() {
            return None;
        }
        if matches!(a, Action::ExposeService { .. }) && !self.cfg.has_public_endpoint() {
            return Some((
                "missing_capability:public_inbound_endpoint".into(),
                "this node has no public inbound endpoint (it runs behind the owner's NAT); the executor does not open ports or build tunnels on the owner's network".into(),
            ));
        }
        if self.effector_for(a).is_none() {
            let target = platform_of(a).map(|p| format!(" on {p}")).unwrap_or_default();
            let key = platform_of(a).map(|p| format!("{k}:{}", p.to_ascii_lowercase())).unwrap_or_else(|| k.to_string());
            return Some((format!("missing_capability:effector:{key}"), format!("no tool on this node performs {k}{target} (executor.effectors has no `{key}` or `{k}` entry); nothing was done")));
        }
        None
    }

    /// Proposed opportunities from finished router jobs of the configured
    /// origins go into the inbox (once per router job).
    fn harvest(&mut self) -> Result<()> {
        if self.cfg.proposal_origins.is_empty() {
            return Ok(());
        }
        let path = self.home.join("inbox-harvested.json");
        let mut seen: Vec<String> = crate::util::read_json_or_default(&path)?;
        let list = match self.router.as_mut().map(|r| r.list()) {
            Some(Ok(l)) => l,
            Some(Err(e)) => {
                self.note(format!("proposals: {e}"));
                return Ok(());
            }
            None => return Ok(()),
        };
        let mut changed = false;
        for j in list {
            let (Some(id), Some(origin)) = (j["id"].as_str(), j["origin"].as_str()) else { continue };
            if j["state"] != "done" || !self.cfg.proposal_origins.iter().any(|o| o == origin) || seen.iter().any(|s| s == id) {
                continue;
            }
            let full = match self.router.as_mut().map(|r| r.job(id)) {
                Some(Ok(Some(v))) => v,
                _ => continue,
            };
            let (ps, errs) = crate::discovery::parse_proposals(full["report"].as_str().unwrap_or(""), &format!("router:{id}"));
            let n = crate::node::inbox_append(&self.home, &ps)?;
            self.note(format!(
                "proposals: {n} from router job {id} ({origin}) into the inbox{}",
                if errs.is_empty() { String::new() } else { format!("; {} unreadable: {}", errs.len(), errs.join("; ")) }
            ));
            seen.push(id.to_string());
            changed = true;
        }
        if changed {
            let keep = seen.len().saturating_sub(1000);
            crate::util::write_json_atomic(&path, &seen[keep..].to_vec())?;
        }
        Ok(())
    }

    fn objective(&self) -> String {
        let mut o = String::new();
        for f in &self.cfg.objective_files {
            match std::fs::read_to_string(f) {
                Ok(t) => o.push_str(&format!("The node's objective, verbatim ({}):\n{}\n\n", f.display(), t.trim())),
                Err(e) => o.push_str(&format!("(objective file {} unreadable: {e})\n\n", f.display())),
            }
        }
        o
    }

    fn constraints(&self, rec: &JobRec) -> String {
        let mut c = String::from("Standing constraints (binding; set by the node's policy, not negotiable):\n- Work only on this node's own machines. Take no outward action: no messages, accounts, terms, listings, prices, public endpoints, deliveries, payments or transfers. Outward steps are separate actions that the node's policy gate executes after checking them.\n- Do not spend money. Model spend is metered against this job's budget.\n");
        c.push_str(&format!("- Limits this action was cleared under: {}\n", rec.job.limits));
        for f in &self.cfg.constraints_files {
            match std::fs::read_to_string(f) {
                Ok(t) => c.push_str(&format!("\n--- {} ---\n{}\n", f.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(), t.trim())),
                Err(e) => c.push_str(&format!("\n(constraints file {} unreadable: {e})\n", f.display())),
            }
        }
        c
    }

    fn goal(&self, head: String, rec: &JobRec) -> String {
        let mut g = format!("{head}\n\n{}{}", self.objective(), self.constraints(rec));
        if g.chars().count() > self.cfg.max_goal_chars {
            g = g.chars().take(self.cfg.max_goal_chars.saturating_sub(40)).collect::<String>() + "\n[constraints truncated]";
        }
        g
    }

    fn workspace(&mut self, rec: &JobRec) -> Option<(PathBuf, String)> {
        let dir = self.cfg.workspace_dir.as_ref()?;
        let name: String = rec.job.strategy.clone().unwrap_or_else(|| "node".into()).chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
        let path = dir.join(&name);
        if !path.join(".git").exists() {
            let ok = std::fs::create_dir_all(&path).is_ok()
                && std::fs::write(path.join("throng.toml"), WORKSPACE_TOML).is_ok()
                && std::fs::write(path.join("checks.sh"), WORKSPACE_CHECKS).is_ok()
                && git(&path, &["init", "-q"]).is_ok()
                && git(&path, &["add", "-A"]).is_ok()
                && git(&path, &["-c", "user.name=throng economy", "-c", "user.email=economy@throng.local", "commit", "-q", "--allow-empty", "-m", "workspace"]).is_ok();
            if !ok {
                self.note(format!("workspace {} could not be created", path.display()));
                return None;
            }
            self.chown(&path);
        }
        let url = if self.cfg.workspace_repo.trim().is_empty() { format!("file://{}", path.display()) } else { self.cfg.workspace_repo.replace("{strategy}", &name) };
        Some((path, url))
    }

    fn chown(&self, path: &Path) {
        if !self.cfg.workspace_owner.is_empty() {
            let _ = Command::new("chown").arg("-R").arg(format!("{0}:{0}", self.cfg.workspace_owner)).arg(path).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
        }
    }

    fn router_submit(&mut self, spec: &Value) -> Option<std::result::Result<String, RouterErr>> {
        self.router.as_mut().map(|r| r.submit(spec))
    }

    fn dispatch(&mut self, ledger: &mut Ledger, log: &mut ActionLog, contacts: &mut Contacts, coord: &mut FileCoordinator) -> Result<()> {
        let stopped = is_stopped(&self.home);
        let mut running = coord.jobs().filter(|j| matches!(j.state, JobState::Running(_))).count();
        let mut queued: Vec<JobRec> = coord.jobs().filter(|j| j.state == JobState::Queued).cloned().collect();
        queued.sort_by_key(|j| j.job.created_at);
        let mut sent = 0;
        for rec in queued {
            if stopped {
                self.note("emergency stop is set: queued jobs wait".into());
                break;
            }
            // judged again now, as the policy and the books stand
            let ctx = self.ctx_for(&rec, ledger, log, contacts);
            let a = rec.job.action.clone();
            if let Verdict::Forbid(why) = self.policy.evaluate(&a, &ctx) {
                log.append_stage(
                    rec.job.strategy.as_deref(),
                    a.clone(),
                    Verdict::Forbid(why.clone()),
                    "execution-time check of a queued job",
                    limits_of(self.policy, &ctx),
                    Some(rec.job.id.clone()),
                    Some("execute"),
                )?;
                self.fail(&rec, ledger, coord, "forbidden_at_execution", &why, vec![])?;
                continue;
            }
            match &a {
                Action::FetchPublic { .. } | Action::ReadAccount { .. } | Action::ModelCall { .. } => {
                    self.fail(&rec, ledger, coord, "not_executable", "reads and model calls are made by the node itself, not as router jobs", vec![])?;
                    continue;
                }
                Action::SignContract { .. } | Action::Speculate { .. } | Action::Engage { .. } => {
                    self.fail(&rec, ledger, coord, "forbidden_at_execution", "never executable", vec![])?;
                    continue;
                }
                _ => {}
            }
            let outward = OUTWARD.contains(&a.kind());
            if outward {
                if let Some((code, why)) = self.missing_capability(&a) {
                    self.fail(&rec, ledger, coord, &code, &why, vec![])?;
                    continue;
                }
                if !self.cfg.prepare_outward || (matches!(a, Action::ExposeService { .. }) && self.cfg.builtin_expose()) {
                    let g = self.gate(&rec, a.clone(), "the cleared action, executed as cleared", ledger, log, contacts)?;
                    self.finish(&rec, g, ledger, coord)?;
                    continue;
                }
            }
            if running >= self.cfg.max_running || sent >= self.cfg.max_dispatch_per_tick {
                continue;
            }
            let spec = if let Action::LocalWork { description } = &a {
                let head = format!("[throng economy job {}{}] {description}", rec.job.id, rec.job.strategy.as_ref().map(|s| format!(", strategy {s}")).unwrap_or_default());
                let code = match self.cfg.local_work.as_str() {
                    "research" => None,
                    _ => self.workspace(&rec),
                };
                match code {
                    Some((_, url)) => {
                        json!({"kind": "code", "repo": {"url": url, "rev": ""}, "goal": self.goal(head, &rec), "budget_usd": (rec.job.budget_usd > 0.0).then_some(rec.job.budget_usd), "needs": self.cfg.needs, "origin": format!("economy:{}", rec.job.id)})
                    }
                    None => {
                        json!({"kind": "research", "goal": self.goal(head, &rec), "budget_usd": (rec.job.budget_usd > 0.0).then_some(rec.job.budget_usd), "research": true, "origin": format!("economy:{}", rec.job.id)})
                    }
                }
            } else {
                let head = format!(
                    "[throng economy job {}] The node's policy cleared this action:\n{}\n\nPrepare it for execution: use fetch_url (and web search when available) to check that the platform, recipient and details are current and correct, and refine only its free text if that is needed. You cannot perform the side effect: the node's policy gate performs it with its own tool after checking it against the policy again. End your reply with exactly one fenced block tagged effect that holds the action JSON to execute (same action kind, platform, recipients, identity, destination and price; amounts may only go down), or null with the reason above it if it should not be executed:\n```effect\n{}\n```",
                    rec.job.id,
                    serde_json::to_string_pretty(&a)?,
                    serde_json::to_string(&a)?
                );
                json!({"kind": "research", "goal": self.goal(head, &rec), "budget_usd": (rec.job.budget_usd > 0.0).then_some(rec.job.budget_usd), "research": true, "origin": format!("economy:{}", rec.job.id)})
            };
            match self.router_submit(&spec) {
                Some(Ok(rj)) => {
                    coord.dispatched(&rec.job.id, &rj)?;
                    self.note(format!("{} ({}) sent to the router as {rj}", rec.job.id, a.kind()));
                    running += 1;
                    sent += 1;
                }
                Some(Err(RouterErr::Rejected(e))) => self.fail(&rec, ledger, coord, "router_rejected", &e, vec![])?,
                Some(Err(e)) => {
                    self.note(format!("{}: {e}; stays queued", rec.job.id));
                    break;
                }
                None => break,
            }
        }
        Ok(())
    }

    fn poll(&mut self, ledger: &mut Ledger, log: &mut ActionLog, contacts: &mut Contacts, coord: &mut FileCoordinator) -> Result<()> {
        let stopped = is_stopped(&self.home);
        let running: Vec<JobRec> = coord.jobs().filter(|j| matches!(j.state, JobState::Running(_))).cloned().collect();
        for rec in running {
            let rj = rec.router_job.clone().unwrap_or_default();
            if stopped {
                if let Some(r) = self.router.as_mut() {
                    let _ = r.cancel(&rj);
                }
                self.fail(&rec, ledger, coord, "stopped", "emergency stop: cancelled on the router", vec![])?;
                continue;
            }
            let got = match self.router.as_mut() {
                Some(r) => r.job(&rj),
                None => return Ok(()),
            };
            let v = match got {
                Ok(Some(v)) => v,
                Ok(None) => {
                    self.fail(&rec, ledger, coord, "router_lost_job", &format!("the router has no job {rj}"), vec![])?;
                    continue;
                }
                Err(e) => {
                    self.note(format!("polling {rj}: {e}"));
                    return Ok(());
                }
            };
            let arts = self.save_artifacts(&rec, &v);
            match v["state"].as_str().unwrap_or("") {
                "done" => {
                    let g = self.on_done(&rec, &v, arts, ledger, log, contacts)?;
                    self.finish(&rec, g, ledger, coord)?;
                }
                "failed" => {
                    let why = v["error"].as_str().unwrap_or("failed").to_string();
                    self.fail(&rec, ledger, coord, "router_failed", &format!("router job {rj}: {why}"), arts)?;
                }
                "cancelled" => self.fail(&rec, ledger, coord, "router_cancelled", &format!("router job {rj} was cancelled"), arts)?,
                _ => {
                    if now().saturating_sub(rec.updated) > self.cfg.job_timeout_hours * 3600 {
                        if let Some(r) = self.router.as_mut() {
                            let _ = r.cancel(&rj);
                        }
                        self.fail(&rec, ledger, coord, "timeout", &format!("router job {rj} ran longer than {} h", self.cfg.job_timeout_hours), arts)?;
                    }
                }
            }
        }
        Ok(())
    }

    fn finish(&mut self, rec: &JobRec, g: Gate, ledger: &mut Ledger, coord: &mut FileCoordinator) -> Result<()> {
        match g {
            Gate::Done(result, arts) => {
                coord.done(&rec.job.id, &result, arts)?;
                self.note(format!("{} ({}) done: {}", rec.job.id, rec.job.action.kind(), result.chars().take(240).collect::<String>()));
                Ok(())
            }
            Gate::Failed(code, why, arts) => self.fail(rec, ledger, coord, &code, &why, arts),
        }
    }

    /// Report, patch and log of a router job under `artifacts/<job>/`.
    fn save_artifacts(&mut self, rec: &JobRec, v: &Value) -> Vec<String> {
        let dir = self.home.join("artifacts").join(&rec.job.id);
        let mut out = vec![];
        let mut put = |name: &str, text: &str| {
            if !text.is_empty() && write_atomic(&dir.join(name), text.as_bytes()).is_ok() {
                out.push(format!("artifacts/{}/{name}", rec.job.id));
            }
        };
        if let Some(r) = v["report"].as_str() {
            put("report.md", r);
        }
        if let Some(p) = v["patch"].as_str() {
            put("patch.diff", p);
        }
        if let Some(l) = v["log"].as_array() {
            put("router-log.txt", &l.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join("\n"));
        }
        out
    }

    fn on_done(&mut self, rec: &JobRec, v: &Value, mut arts: Vec<String>, ledger: &mut Ledger, log: &mut ActionLog, contacts: &mut Contacts) -> Result<Gate> {
        let rj = rec.router_job.clone().unwrap_or_default();
        let spent = v["spent_usd"].as_f64().unwrap_or(0.0);
        if let Action::LocalWork { .. } = &rec.job.action {
            let mut result = format!("router job {rj} done (model spend ${spent:.4})");
            if let Some(p) = v["patch"].as_str().filter(|p| !p.trim().is_empty()) {
                let lines = p.lines().count();
                result.push_str(&format!("; verified patch of {lines} lines"));
                match self.commit_patch(rec, p) {
                    Ok(Some(sha)) => result.push_str(&format!(", committed to the workspace as {sha}")),
                    Ok(None) => {}
                    Err(e) => result.push_str(&format!(", kept as an artifact (not applied to the workspace: {e})")),
                }
            } else if let Some(r) = v["report"].as_str() {
                result.push_str(&format!("; report of {} chars", r.len()));
            }
            return Ok(Gate::Done(result, arts));
        }
        let report = v["report"].as_str().unwrap_or("");
        match parse_effect(report) {
            Ok(Some(effect)) => self.gate(rec, effect, &format!("prepared by router job {rj}"), ledger, log, contacts).map(|g| match g {
                Gate::Done(r, a) => {
                    arts.extend(a);
                    Gate::Done(r, arts)
                }
                Gate::Failed(c, w, a) => {
                    arts.extend(a);
                    Gate::Failed(c, w, arts)
                }
            }),
            Ok(None) => Ok(Gate::Failed("declined_by_agent".into(), format!("router job {rj}: the agent named no effect (see its report)"), arts)),
            Err(e) => Ok(Gate::Failed("no_effect".into(), format!("router job {rj}: {e}"), arts)),
        }
    }

    /// The policy gate: the only path from a job to an outward side effect.
    fn gate(&mut self, rec: &JobRec, effect: Action, why: &str, ledger: &mut Ledger, log: &mut ActionLog, contacts: &mut Contacts) -> Result<Gate> {
        let strategy = rec.job.strategy.clone();
        if let Err(e) = effect_matches(&rec.job.action, &effect) {
            log.append_stage(strategy.as_deref(), effect, Verdict::Forbid(e.clone()), why, Value::Null, Some(rec.job.id.clone()), Some("execute"))?;
            return Ok(Gate::Failed("effect_mismatch".into(), e, vec![]));
        }
        let ctx = self.ctx_for(rec, ledger, log, contacts);
        let limits = limits_of(self.policy, &ctx);
        if let Verdict::Forbid(e) = self.policy.evaluate(&effect, &ctx) {
            log.append_stage(strategy.as_deref(), effect, Verdict::Forbid(e.clone()), why, limits, Some(rec.job.id.clone()), Some("execute"))?;
            return Ok(Gate::Failed("forbidden_at_execution".into(), e, vec![]));
        }
        if let (Action::ExposeService { name, port }, true) = (&effect, self.cfg.builtin_expose()) {
            let r = self.expose(name, *port);
            let why2 = match &r {
                Ok(o) => format!("{why}; route registered: {o}"),
                Err(e) => format!("{why}; route refused: {e}"),
            };
            log.append_stage(strategy.as_deref(), effect.clone(), Verdict::Allow, &why2, limits, Some(rec.job.id.clone()), Some("execute"))?;
            return Ok(match r {
                Ok(o) => Gate::Done(o, vec![]),
                Err(e) => Gate::Failed("expose_refused".into(), e, vec![]),
            });
        }
        let Some(tool) = self.effector_for(&effect) else {
            let (code, e) = self.missing_capability(&effect).unwrap_or(("missing_capability:effector".into(), "no tool".into()));
            return Ok(Gate::Failed(code, e, vec![]));
        };
        let input = json!({"job": rec.job.id, "strategy": strategy, "action": effect});
        let ran = self.effectors.run(&tool, &input, Duration::from_secs(self.cfg.effector_timeout_s));
        let mut arts = vec![];
        let (verdict_why, out) = match &ran {
            Ok(o) => (format!("{why}; executed by {}", tool.display()), o.clone()),
            Err(e) => (format!("{why}; {} failed: {e}", tool.display()), String::new()),
        };
        log.append_stage(strategy.as_deref(), effect.clone(), Verdict::Allow, &verdict_why, limits, Some(rec.job.id.clone()), Some("execute"))?;
        if !out.is_empty() {
            let p = self.home.join("artifacts").join(&rec.job.id).join("effect.out");
            if write_atomic(&p, out.as_bytes()).is_ok() {
                arts.push(format!("artifacts/{}/effect.out", rec.job.id));
            }
        }
        match ran {
            Ok(o) => {
                if let Action::SendMessage { to, .. } = &effect {
                    // the recipient was marked when the job was queued; keep it
                    for w in to {
                        contacts.0.entry(w.trim().to_ascii_lowercase()).or_default();
                    }
                }
                let last = o.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").chars().take(200).collect::<String>();
                Ok(Gate::Done(format!("{} executed by {}{}", effect.kind(), tool.display(), if last.is_empty() { String::new() } else { format!(": {last}") }), arts))
            }
            Err(e) => Ok(Gate::Failed("effector_failed".into(), e, arts)),
        }
    }

    /// `expose_service`: a route `/<name>/` on the router's service gateway
    /// to a loopback port, published at `public_base_url`. A port below 1024
    /// (the public port the action names) gets a stable loopback port for
    /// the service to listen on. Returns the public URL and where the
    /// service must listen.
    pub fn expose(&mut self, name: &str, port: u16) -> std::result::Result<String, String> {
        let ok_name = !name.is_empty() && name.len() <= 63 && !name.starts_with('_') && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_');
        if !ok_name {
            return Err(format!("service name {name:?} must be 1-63 lowercase letters, digits, - or _ (it becomes the URL path)"));
        }
        let backend = if port < 1024 { 20_000 + (u16::from_str_radix(&crate::util::blake3_hex(name.as_bytes())[..4], 16).unwrap_or(0) % 10_000) } else { port };
        if [7787u16, 7788, 8443, 1234, 11234].contains(&backend) {
            return Err(format!("port {backend} is reserved (swarm, control API, gateway, model server)"));
        }
        let mut file: Value = std::fs::read(&self.cfg.services_file).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_else(|| json!({"services": {}}));
        if !file["services"].is_object() {
            file["services"] = json!({});
        }
        file["services"][name] = json!({"port": backend});
        write_atomic(&self.cfg.services_file, serde_json::to_string_pretty(&file).unwrap_or_default().as_bytes()).map_err(|e| format!("write {}: {e}", self.cfg.services_file.display()))?;
        if !self.cfg.services_owner.is_empty() {
            let _ = Command::new("chown").arg(format!("{0}:{0}", self.cfg.services_owner)).arg(&self.cfg.services_file).status();
        }
        let url = format!("{}/{name}/", self.cfg.public_base_url.trim_end_matches('/'));
        let reach = Command::new("curl")
            .args(["-s", "-o", "/dev/null", "-w", "%{http_code}", "--max-time", "15", &url])
            .stdin(Stdio::null())
            .output()
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_default();
        let state = match reach.as_str() {
            "502" => "the route answers; no service is listening there yet".to_string(),
            "" | "000" => "the public URL did not answer (tunnel down?)".to_string(),
            c => format!("the public URL answered HTTP {c}"),
        };
        Ok(format!("public URL {url} -> 127.0.0.1:{backend} (the service must listen there); {state}"))
    }

    /// Commit a verified patch to the strategy's workspace.
    fn commit_patch(&mut self, rec: &JobRec, patch: &str) -> std::result::Result<Option<String>, String> {
        let Some((path, _)) = self.workspace(rec) else { return Ok(None) };
        let f = self.home.join("artifacts").join(&rec.job.id).join("patch.diff");
        if !f.exists() {
            write_atomic(&f, patch.as_bytes()).map_err(|e| e.to_string())?;
        }
        let fs = f.to_string_lossy().into_owned();
        git(&path, &["apply", "--whitespace=nowarn", &fs])?;
        git(&path, &["add", "-A"])?;
        git(&path, &["-c", "user.name=throng economy", "-c", "user.email=economy@throng.local", "commit", "-q", "-m", &format!("{}: {}", rec.job.id, rec.job.action.kind())])?;
        let sha = git(&path, &["rev-parse", "--short", "HEAD"])?.trim().to_string();
        self.chown(&path);
        Ok(Some(sha))
    }
}

/// A new workspace's check: throng's engine accepts a change only when
/// `checks.sh` passes, and `checks.sh` runs every `tests/*.sh`, so a change
/// is as verified as the tests that come with it.
const WORKSPACE_TOML: &str = "# throng's engine runs this check on every change; it must pass.\n[check.test]\nrun = \"sh ./checks.sh\"\ninputs = [\"**/*\"]\n";
const WORKSPACE_CHECKS: &str = "#!/bin/sh\n# Runs every tests/*.sh; a change is accepted only when all of them pass.\n# Add a test in tests/ for each behaviour you build.\nset -e\nfor t in tests/*.sh; do\n  [ -e \"$t\" ] || continue\n  echo \"== $t\"\n  sh \"$t\"\ndone\necho ok\n";

fn git(dir: &Path, args: &[&str]) -> std::result::Result<String, String> {
    // The workspace belongs to the worker's user; the executor runs as root.
    let o = Command::new("git").arg("-c").arg("safe.directory=*").arg("-C").arg(dir).args(args).stdin(Stdio::null()).output().map_err(|e| format!("git: {e}"))?;
    if !o.status.success() {
        return Err(format!("git {}: {}", args.first().unwrap_or(&""), String::from_utf8_lossy(&o.stderr).trim().chars().take(200).collect::<String>()));
    }
    Ok(String::from_utf8_lossy(&o.stdout).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::actions::stop;
    use crate::coordinator::Coordinator;
    use crate::node::{record_seed, take_action};
    use crate::policy::{test_config, Channel};
    use std::cell::RefCell;
    use std::rc::Rc;

    /// A router that remembers submissions and serves scripted job states.
    #[derive(Default)]
    struct FakeRouter {
        submitted: Vec<Value>,
        jobs: BTreeMap<String, Value>,
        cancelled: Vec<String>,
        down: bool,
    }

    #[derive(Clone, Default)]
    struct Shared(Rc<RefCell<FakeRouter>>);

    impl RouterApi for Shared {
        fn submit(&mut self, spec: &Value) -> std::result::Result<String, RouterErr> {
            let mut r = self.0.borrow_mut();
            if r.down {
                return Err(RouterErr::Unreachable("down".into()));
            }
            let id = format!("j{}", r.submitted.len());
            r.submitted.push(spec.clone());
            r.jobs.insert(id.clone(), json!({"id": id, "state": "planning"}));
            Ok(id)
        }
        fn job(&mut self, id: &str) -> std::result::Result<Option<Value>, RouterErr> {
            let r = self.0.borrow();
            if r.down {
                return Err(RouterErr::Unreachable("down".into()));
            }
            Ok(r.jobs.get(id).cloned())
        }
        fn cancel(&mut self, id: &str) -> std::result::Result<(), RouterErr> {
            self.0.borrow_mut().cancelled.push(id.into());
            Ok(())
        }
        fn list(&mut self) -> std::result::Result<Vec<Value>, RouterErr> {
            Ok(self.0.borrow().jobs.values().cloned().collect())
        }
    }

    #[derive(Clone, Default)]
    struct FakeTools(Rc<RefCell<Vec<Value>>>, Rc<RefCell<bool>>);
    impl Effectors for FakeTools {
        fn run(&mut self, _tool: &Path, input: &Value, _t: Duration) -> std::result::Result<String, String> {
            self.0.borrow_mut().push(input.clone());
            if *self.1.borrow() {
                Err("exit 1: provider said no".into())
            } else {
                Ok("{\"ok\":true,\"id\":\"msg_1\"}\n".into())
            }
        }
    }

    struct Env {
        _d: tempfile::TempDir,
        home: PathBuf,
        policy: Policy,
        cfg: ExecutorCfg,
        ledger: Ledger,
        log: ActionLog,
        contacts: Contacts,
        coord: FileCoordinator,
        router: Shared,
        tools: FakeTools,
    }

    fn env(seed: f64, effectors: &[&str]) -> Env {
        let d = tempfile::tempdir().unwrap();
        let home = d.path().to_path_buf();
        let mut pc = test_config();
        pc.seed_capital_usd = seed;
        let mut cfg = ExecutorCfg { router_url: "http://127.0.0.1:7788".into(), local_work: "research".into(), ..Default::default() };
        for e in effectors {
            cfg.effectors.insert(e.to_string(), PathBuf::from("/usr/libexec/throng/fake-tool"));
        }
        let mut ledger = Ledger::open(&home.join("ledger.jsonl")).unwrap();
        record_seed(&mut ledger, seed).unwrap();
        Env {
            log: ActionLog::open(&home.join("actions.jsonl")).unwrap(),
            contacts: Contacts::default(),
            coord: FileCoordinator::open(&home.join("jobs.jsonl")).unwrap(),
            policy: Policy::new(pc),
            cfg,
            ledger,
            home,
            router: Shared::default(),
            tools: FakeTools::default(),
            _d: d,
        }
    }

    impl Env {
        fn act(&mut self, a: Action) -> String {
            take_action(&self.home, &self.policy, &mut self.ledger, &mut self.log, &mut self.contacts, &mut self.coord, Some("s1"), a, "test", 0.5).unwrap().unwrap()
        }
        fn tick(&mut self) -> Vec<String> {
            let mut ex = Executor::with(&self.home, &self.cfg, &self.policy, Box::new(self.router.clone()), Box::new(self.tools.clone()));
            ex.run(&mut self.ledger, &mut self.log, &mut self.contacts, &mut self.coord).unwrap()
        }
        fn finish_router_job(&self, n: usize, report: &str) {
            let id = format!("j{n}");
            self.router.0.borrow_mut().jobs.insert(id.clone(), json!({"id": id, "state": "done", "report": report, "spent_usd": 0.0, "log": ["done"]}));
        }
        fn finish_for(&self, job: &str, report: &str) {
            let rj = self.rec(job).router_job.unwrap();
            self.router.0.borrow_mut().jobs.insert(rj.clone(), json!({"id": rj, "state": "done", "report": report, "spent_usd": 0.0}));
        }
        fn rec(&self, id: &str) -> JobRec {
            self.coord.get(id).unwrap().clone()
        }
        fn spendable(&self) -> f64 {
            crate::node::build_ctx(&self.home, &self.policy, &self.ledger, &self.log, &self.contacts, now()).reinvest_room(1.0)
        }
    }

    fn email(to: &str, body: &str) -> Action {
        Action::SendMessage { channel: Channel::Email, platform: "email".into(), to: vec![to.into()], body: body.into(), as_identity: "Tensorust LLC".into() }
    }
    const OK_BODY: &str = "We built an API for this. Tensorust LLC, 1 Test St, Testville. Reply STOP to opt out.";

    fn effect_block(a: &Action) -> String {
        format!("Checked.\n```effect\n{}\n```", serde_json::to_string(a).unwrap())
    }

    #[test]
    fn local_work_lifecycle_and_outcome_survive_reopen() {
        let mut e = env(0.0, &[]);
        let id = e.act(Action::LocalWork { description: "build and test the endpoint".into() });
        assert_eq!(e.rec(&id).state, JobState::Queued);
        let notes = e.tick();
        assert!(notes.iter().any(|n| n.contains("sent to the router as j0")), "{notes:?}");
        let spec = e.router.0.borrow().submitted[0].clone();
        assert_eq!(spec["kind"], "research");
        assert!(spec["goal"].as_str().unwrap().contains("build and test the endpoint"));
        assert!(spec["goal"].as_str().unwrap().contains("Standing constraints"));
        assert_eq!(spec["origin"], format!("economy:{id}"));
        assert_eq!(e.rec(&id).state, JobState::Running("j0".into()));
        // still running: nothing changes
        e.tick();
        assert_eq!(e.rec(&id).state, JobState::Running("j0".into()));
        e.finish_router_job(0, "# report\nbuilt it");
        e.tick();
        let r = FileCoordinator::open(&e.home.join("jobs.jsonl")).unwrap().get(&id).unwrap().clone();
        assert!(matches!(r.state, JobState::Done(ref s) if s.contains("router job j0 done")), "{:?}", r.state);
        assert!(r.artifacts.iter().any(|a| a.ends_with("report.md")));
        assert_eq!(std::fs::read_to_string(e.home.join("artifacts").join(&id).join("report.md")).unwrap(), "# report\nbuilt it");
        assert_eq!(r.outcome()["state"], "done");
    }

    #[test]
    fn router_failures_and_lost_jobs_come_back_as_failed_with_a_code() {
        let mut e = env(0.0, &[]);
        let a = e.act(Action::LocalWork { description: "a".into() });
        let b = e.act(Action::LocalWork { description: "b".into() });
        e.tick();
        e.router.0.borrow_mut().jobs.insert("j0".into(), json!({"id": "j0", "state": "failed", "error": "planning: model API 500"}));
        e.router.0.borrow_mut().jobs.remove("j1");
        e.tick();
        assert_eq!(e.rec(&a).code.as_deref(), Some("router_failed"));
        assert!(matches!(e.rec(&a).state, JobState::Failed(ref s) if s.contains("model API 500")));
        assert_eq!(e.rec(&b).code.as_deref(), Some("router_lost_job"));
    }

    #[test]
    fn router_down_keeps_jobs_queued() {
        let mut e = env(0.0, &[]);
        let a = e.act(Action::LocalWork { description: "a".into() });
        e.router.0.borrow_mut().down = true;
        let notes = e.tick();
        assert_eq!(e.rec(&a).state, JobState::Queued);
        assert!(notes.iter().any(|n| n.contains("stays queued")));
    }

    #[test]
    fn missing_capability_fails_at_once_with_a_machine_readable_reason() {
        let mut e = env(0.0, &[]);
        let ex = e.act(Action::ExposeService { name: "geo-api".into(), port: 443 });
        let li = e.act(Action::PublishListing { platform: "x402".into(), title: "geo API".into(), body: "Pay per call.".into(), price_usd: Some(0.005) });
        e.tick();
        assert_eq!(e.rec(&ex).code.as_deref(), Some("missing_capability:public_inbound_endpoint"));
        assert_eq!(e.rec(&li).code.as_deref(), Some("missing_capability:effector:publish_listing:x402"));
        assert!(e.router.0.borrow().submitted.is_empty(), "no router job for what the node cannot do");
        assert!(e.tools.0.borrow().is_empty());
        // an effector alone does not make a public endpoint
        let mut e = env(0.0, &["expose_service"]);
        let ex = e.act(Action::ExposeService { name: "geo-api".into(), port: 443 });
        e.tick();
        assert_eq!(e.rec(&ex).code.as_deref(), Some("missing_capability:public_inbound_endpoint"));
    }

    #[test]
    fn outward_effect_runs_through_the_gate_and_is_logged() {
        let mut e = env(0.0, &["send_message:email"]);
        let m = e.act(email("buyer@example.com", OK_BODY));
        e.tick();
        assert!(e.router.0.borrow().submitted[0]["goal"].as_str().unwrap().contains("```effect"));
        e.finish_router_job(0, &effect_block(&email("buyer@example.com", OK_BODY)));
        e.tick();
        assert!(matches!(e.rec(&m).state, JobState::Done(_)), "{:?}", e.rec(&m));
        assert_eq!(e.tools.0.borrow().len(), 1);
        let rec = e.log.records().last().unwrap();
        assert_eq!(rec.stage.as_deref(), Some("execute"));
        assert!(rec.verdict.is_allow());
        assert_eq!(rec.job.as_deref(), Some(m.as_str()));
        // the execution record does not count as a second message
        assert_eq!(e.log.messages_on_day(now()), 1);
        // the chain still verifies
        ActionLog::open(&e.home.join("actions.jsonl")).unwrap();
    }

    #[test]
    fn the_gate_blocks_what_the_policy_forbids_at_execution_time() {
        // recipient opted out after the job was queued
        let mut e = env(0.0, &["send_message:email"]);
        let m = e.act(email("buyer@example.com", OK_BODY));
        e.tick();
        e.contacts.opt_out("buyer@example.com");
        e.finish_router_job(0, &effect_block(&email("buyer@example.com", OK_BODY)));
        e.tick();
        assert_eq!(e.rec(&m).code.as_deref(), Some("forbidden_at_execution"));
        assert!(e.tools.0.borrow().is_empty(), "the tool never ran");
        let last = e.log.records().last().unwrap();
        assert!(last.verdict.is_forbid() && last.stage.as_deref() == Some("execute"));

        // the agent tries a different recipient
        let mut e = env(0.0, &["send_message:email"]);
        let m = e.act(email("a@example.com", OK_BODY));
        e.tick();
        e.finish_router_job(0, &effect_block(&email("someone-else@example.com", OK_BODY)));
        e.tick();
        assert_eq!(e.rec(&m).code.as_deref(), Some("effect_mismatch"));
        assert!(e.tools.0.borrow().is_empty());

        // the agent rewrites the body into a concession
        let mut e = env(0.0, &["send_message:email"]);
        let m = e.act(email("a@example.com", OK_BODY));
        e.tick();
        e.finish_router_job(0, &effect_block(&email("a@example.com", "50% off for you! Tensorust LLC, 1 Test St, Testville. Reply STOP to opt out.")));
        e.tick();
        assert_eq!(e.rec(&m).code.as_deref(), Some("forbidden_at_execution"));
        assert!(e.tools.0.borrow().is_empty());

        // the agent tries to pay an unlisted destination
        let mut e = env(100.0, &["move_money"]);
        let ok_dest = "wallet:base:0x5f2daba9ea8b95d86195412a24f3ab0168791696";
        let j = e.act(Action::MoveMoney { from: "stripe".into(), to: ok_dest.into(), usd: 5.0 });
        e.tick();
        e.finish_router_job(0, &effect_block(&Action::MoveMoney { from: "stripe".into(), to: "wallet:base:0xdead".into(), usd: 5.0 }));
        e.tick();
        assert_eq!(e.rec(&j).code.as_deref(), Some("effect_mismatch"));
        assert!(e.tools.0.borrow().is_empty());
    }

    #[test]
    fn spend_is_rechecked_against_the_balance_and_released_when_not_spent() {
        let mut e = env(10.0, &["spend:apify"]);
        let sp = |usd: f64| Action::Spend { platform: "apify".into(), usd, purpose: "compute".into(), strategy: Some("s1".into()) };
        let a = e.act(sp(6.0));
        assert!((e.spendable() - 4.0).abs() < 1e-6, "booked at queue time");
        let b = e.act(sp(4.0));
        assert!(e.spendable().abs() < 1e-6);
        e.tick(); // both go to the router to prepare
                  // job a executes fine within its own reservation (not counted twice)
        e.finish_for(&a, &effect_block(&sp(6.0)));
        // job b's agent tries to raise the amount
        e.finish_for(&b, &effect_block(&sp(9.0)));
        e.tick();
        assert!(matches!(e.rec(&a).state, JobState::Done(_)), "{:?}", e.rec(&a));
        assert_eq!(e.rec(&b).code.as_deref(), Some("effect_mismatch"));
        // b never spent: its $4 comes back; a's $6 stays spent
        assert!((e.spendable() - 4.0).abs() < 1e-6, "{}", e.spendable());
        assert_eq!(e.tools.0.borrow().len(), 1);

        // over the balance at execution time (earned money was refunded meanwhile)
        let mut e = env(0.0, &["spend:apify"]);
        e.ledger.append(NewEntry::usd(now(), "stripe:t", "ch1", Kind::Income, 5_000_000, true, "t").tagged(Some("s1".into()))).unwrap();
        let mut st = crate::node::State::default();
        st.strategies.push(crate::strategy::Strategy {
            id: "s1".into(),
            opportunity: "o".into(),
            title: "t".into(),
            tag: "s1".into(),
            phase: crate::strategy::Phase::Trial,
            budget_usd: 1.0,
            budget_days: 30,
            created_at: 0,
            started_at: None,
            deadline: None,
            realized_net: 0,
            spent: 0,
            plan: vec![],
            history: vec![],
        });
        st.epoch = 1;
        crate::util::write_json_atomic(&e.home.join("state.json"), &st).unwrap();
        let j = e.act(sp(5.0));
        e.tick();
        e.ledger.append(NewEntry::usd(now(), "stripe:t", "re1", Kind::Refund, -5_000_000, true, "t").tagged(Some("s1".into()))).unwrap();
        e.finish_router_job(0, &effect_block(&sp(5.0)));
        e.tick();
        assert_eq!(e.rec(&j).code.as_deref(), Some("forbidden_at_execution"), "{:?}", e.rec(&j));
        assert!(e.tools.0.borrow().is_empty());
        assert!(e.ledger.has("spend:node", &format!("{j}:released"), true));
    }

    #[test]
    fn message_cap_is_enforced_at_execution_time() {
        let mut e = env(0.0, &["send_message:email"]);
        let mut pc = test_config();
        pc.messages_per_day = 1;
        e.policy = Policy::new(pc);
        let m = e.act(email("a@example.com", OK_BODY));
        e.tick();
        // another message went out meanwhile (e.g. through `throng economy act`)
        e.log.append(None, email("b@example.com", OK_BODY), Verdict::Allow, "other", Value::Null, Some("job-other".into())).unwrap();
        e.finish_router_job(0, &effect_block(&email("a@example.com", OK_BODY)));
        e.tick();
        assert_eq!(e.rec(&m).code.as_deref(), Some("forbidden_at_execution"));
        assert!(matches!(e.rec(&m).state, JobState::Failed(ref s) if s.contains("daily message cap")));
    }

    #[test]
    fn stop_cancels_running_jobs_and_holds_queued_ones() {
        let mut e = env(0.0, &[]);
        let a = e.act(Action::LocalWork { description: "a".into() });
        e.tick();
        let b = e.act(Action::LocalWork { description: "b".into() });
        stop(&e.home, "test").unwrap();
        e.tick();
        assert_eq!(e.rec(&a).code.as_deref(), Some("stopped"));
        assert_eq!(e.router.0.borrow().cancelled, vec!["j0".to_string()]);
        assert_eq!(e.rec(&b).state, JobState::Queued);
        assert_eq!(e.router.0.borrow().submitted.len(), 1);
    }

    #[test]
    fn effector_failure_is_reported_and_logged() {
        let mut e = env(0.0, &["publish_listing:x402"]);
        e.cfg.prepare_outward = false;
        *e.tools.1.borrow_mut() = true;
        let j = e.act(Action::PublishListing { platform: "x402".into(), title: "geo API".into(), body: "Pay per call.".into(), price_usd: Some(0.005) });
        e.tick();
        assert_eq!(e.rec(&j).code.as_deref(), Some("effector_failed"));
        assert!(e.log.records().last().unwrap().why.contains("provider said no"));
    }

    #[test]
    fn objective_reaches_job_goals_and_proposals_reach_the_inbox() {
        let mut e = env(0.0, &[]);
        std::fs::write(e.home.join("goal.txt"), "Generate real net profit.").unwrap();
        e.cfg.objective_files = vec![e.home.join("goal.txt")];
        e.cfg.proposal_origins = vec!["objective".into()];
        e.act(Action::LocalWork { description: "x".into() });
        let report = "Findings.\n```opportunity\n{\"title\":\"OCR API\",\"description\":\"pdf ocr\",\"payment\":{\"rail\":\"x402\",\"payee\":\"0x2222222222222222222222222222222222222222\",\"resource\":\"https://ocr.example.com/v1\",\"price_usd\":0.02}}\n```";
        {
            let mut r = e.router.0.borrow_mut();
            r.jobs.insert("jobj".into(), json!({"id": "jobj", "state": "done", "origin": "objective", "report": report}));
            r.jobs.insert("jother".into(), json!({"id": "jother", "state": "done", "origin": "nightly", "report": report}));
        }
        e.tick();
        assert!(e.router.0.borrow().submitted[0]["goal"].as_str().unwrap().contains("The node's objective, verbatim"));
        assert!(e.router.0.borrow().submitted[0]["goal"].as_str().unwrap().contains("Generate real net profit."));
        let inbox = std::fs::read_to_string(e.home.join("inbox.jsonl")).unwrap();
        assert_eq!(inbox.lines().count(), 1, "only the configured origin, once");
        assert!(inbox.contains("router:jobj") && inbox.contains("OCR API"));
        e.tick();
        assert_eq!(std::fs::read_to_string(e.home.join("inbox.jsonl")).unwrap().lines().count(), 1, "harvested once");
    }

    #[test]
    fn expose_service_registers_a_gateway_route_when_there_is_a_public_endpoint() {
        let mut e = env(0.0, &[]);
        e.cfg.public_base_url = "https://skynet.example.ts.net".into();
        e.cfg.services_file = e.home.join("services.json");
        let j = e.act(Action::ExposeService { name: "geo-api".into(), port: 443 });
        let bad = e.act(Action::ExposeService { name: "Geo API".into(), port: 9000 });
        e.tick();
        assert!(e.router.0.borrow().submitted.is_empty(), "built in: no router job");
        let r = e.rec(&j);
        assert!(matches!(r.state, JobState::Done(ref s) if s.contains("https://skynet.example.ts.net/geo-api/")), "{r:?}");
        let f: Value = serde_json::from_slice(&std::fs::read(e.home.join("services.json")).unwrap()).unwrap();
        let p = f["services"]["geo-api"]["port"].as_u64().unwrap();
        assert!((20_000..30_000).contains(&p));
        assert_eq!(e.rec(&bad).code.as_deref(), Some("expose_refused"));
        assert!(e.log.records().iter().any(|x| x.stage.as_deref() == Some("execute") && x.job.as_deref() == Some(j.as_str())));
    }

    #[test]
    fn effect_blocks_parse() {
        assert!(parse_effect("no block").is_err());
        assert_eq!(parse_effect("skip\n```effect\nnull\n```").unwrap(), None);
        let a = parse_effect("x\n```effect\n{\"action\":\"create_account\",\"platform\":\"x402\"}\n```\n").unwrap().unwrap();
        assert_eq!(a, Action::CreateAccount { platform: "x402".into() });
        assert!(effect_matches(&a, &Action::CreateAccount { platform: "apify".into() }).is_err());
    }

    #[test]
    fn router_url_must_stay_local() {
        let d = tempfile::tempdir().unwrap();
        let t = d.path().join("tok");
        std::fs::write(&t, "secret\n").unwrap();
        assert!(HttpRouter::new("http://127.0.0.1:7788", &t).is_ok());
        assert!(HttpRouter::new("http://192.168.1.1:7788", &t).is_ok());
        assert!(HttpRouter::new("http://8.8.8.8:7788", &t).is_err());
        assert!(HttpRouter::new("https://127.0.0.1:7788", &t).is_err());
        assert!(HttpRouter::new("http://127.0.0.1:7788", &d.path().join("missing")).is_err());
    }

    #[test]
    fn http_router_speaks_the_control_api() {
        use std::net::TcpListener;
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let srv = std::thread::spawn(move || {
            let mut seen = vec![];
            for _ in 0..2 {
                let (mut s, _) = l.accept().unwrap();
                let mut buf = [0u8; 4096];
                let n = s.read(&mut buf).unwrap();
                let req = String::from_utf8_lossy(&buf[..n]).into_owned();
                let body = if req.starts_with("POST /api/jobs ") { "{\"id\":\"jabc\"}" } else { "{\"id\":\"jabc\",\"state\":\"done\",\"report\":\"r\"}" };
                let code = if req.starts_with("POST") { "201 Created" } else { "200 OK" };
                s.write_all(format!("HTTP/1.1 {code}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).unwrap();
                seen.push(req);
            }
            seen
        });
        let d = tempfile::tempdir().unwrap();
        let t = d.path().join("tok");
        std::fs::write(&t, "tok123").unwrap();
        let mut r = HttpRouter::new(&format!("http://127.0.0.1:{port}"), &t).unwrap();
        assert_eq!(r.submit(&json!({"kind": "research", "goal": "g"})).unwrap(), "jabc");
        assert_eq!(r.job("jabc").unwrap().unwrap()["state"], "done");
        let seen = srv.join().unwrap();
        assert!(seen[0].contains("Authorization: Bearer tok123") && seen[0].contains("\"goal\":\"g\""));
        assert!(seen[1].starts_with("GET /api/jobs/jabc "));
    }

    #[test]
    fn submit_records_a_reservation() {
        let mut e = env(0.0, &[]);
        e.contacts.replied("a@example.com");
        let id = e.act(email("a@example.com", OK_BODY));
        let r = e.rec(&id);
        assert_eq!(r.job.reserved["contacts_before"]["a@example.com"]["replied"], true);
        let _ = e.coord.state(&id);
    }
}
