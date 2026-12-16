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
    /// A router job still running after this many hours is cancelled. 0 (the default): no limit.
    pub job_timeout_hours: u64,
    pub effector_timeout_s: u64,
    /// The router refuses longer goals.
    pub max_goal_chars: usize,
    /// Jobs that failed transiently go back to the queue.
    pub retry: RetryCfg,
    /// `builtin:email` (send_message by email).
    pub email: crate::effectors::EmailCfg,
    /// `builtin:x402-listing` (publish_listing on x402).
    pub listing: crate::effectors::ListingCfg,
    /// Opt-outs recorded by the gateway's one-click link (router
    /// `<state_dir>/optouts.jsonl`); each tick applies new ones.
    pub optouts_file: PathBuf,
    /// The service runner: verified services in a strategy's workspace run
    /// behind their gateway route.
    pub runner: crate::runner::RunnerCfg,
    /// The toolbox containers (services, library effectors, the browser).
    pub toolbox: crate::toolbox::ToolboxCfg,
    /// The credential broker (`builtin:gmail`, `builtin:browser-signup`).
    pub broker: crate::effectors::BrokerClientCfg,
    /// `builtin:browser-signup`.
    pub signup: crate::effectors::SignupCfg,
    /// `builtin:usdc-base`: the operations wallet (off until the owner enables it).
    pub spend: crate::spend::SpendCfg,
    /// The capability library and its development loop (`[executor.library]`).
    pub library: crate::capabilities::CapCfg,
}

/// Retrying jobs whose failure was transient (network unreachable, DNS, a
/// model server waking up, 429/5xx). Policy refusals, missing capabilities,
/// rejected effects and verification failures are never retried; neither
/// are spends, transfers, or a message whose sending tool failed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RetryCfg {
    /// Retries per job (0: off).
    pub max_attempts: u32,
    /// Wait before retry n: `base_minutes * 2^(n-1)`, at most `max_minutes`.
    pub base_minutes: u64,
    pub max_minutes: u64,
    /// Only failures newer than this are retried.
    pub window_hours: u64,
}

impl Default for RetryCfg {
    fn default() -> Self {
        RetryCfg { max_attempts: 4, base_minutes: 15, max_minutes: 240, window_hours: 72 }
    }
}

/// Is this failure transient (worth the same job again later)?
pub fn transient_failure(code: &str, reason: &str, kind: &str) -> bool {
    // never: money moves, and a message whose tool ran (it may have gone out)
    if matches!(kind, "spend" | "move_money") {
        return false;
    }
    match code {
        "router_lost_job" => true,
        "router_failed" => transient_text(reason),
        "effector_failed" => matches!(kind, "publish_listing" | "set_price") && transient_text(reason),
        _ => false,
    }
}

const TRANSIENT: &[&str] = &[
    "network unreachable",
    "network is unreachable",
    "connection refused",
    "actively refused",
    "os error 10061",
    "os error 10051",
    "os error 10060",
    "os error 10065",
    "no such host is known",
    "connection reset",
    "bad status line",
    "connection closed",
    "empty reply",
    "incomplete message",
    "unexpected eof",
    "no route to host",
    "host is unreachable",
    "timed out",
    "timeout",
    "temporary failure in name resolution",
    "failed to lookup address",
    "could not resolve host",
    "name or service not known",
    "loading model",
    "service unavailable",
    "bad gateway",
    "gateway timeout",
    "router busy",
];

/// Failures of the node's own infrastructure, not of the work: a worker
/// that could not clone or write the node's workspace, or lacked a toolchain
/// it should have. Retried like a network error, even when the router
/// reported them as subtask rejections.
const INFRA: &[&str] = &[
    "dubious ownership",
    "safe.directory",
    "did not finish: clone",
    "could not read from remote repository",
    "permission denied",
    "read-only file system",
    "no space left on device",
    "toolchain",
    "command not found",
    "no worker",
    "no eligible worker",
    "no free slot",
    "coordinator restarted",
];

/// Infrastructure retries per job (they back off like the others; this only
/// stops a permanently broken setup from retrying forever).
pub const MAX_INFRA_RETRIES: u32 = 12;

/// A failure of the node's own infrastructure (see [`INFRA`]).
pub fn infra_failure(reason: &str) -> bool {
    let r = reason.to_ascii_lowercase();
    INFRA.iter().any(|p| r.contains(p)) && !r.contains("budget") && !r.contains("forbidden")
}

fn transient_text(reason: &str) -> bool {
    let r = reason.to_ascii_lowercase();
    if INFRA.iter().any(|p| r.contains(p)) && !r.contains("budget") && !r.contains("forbidden") {
        return true;
    }
    if ["budget", "cancelled", "declined", "forbidden", "verif", "rejected"].iter().any(|p| r.contains(p)) && !r.contains("model api 5") {
        return false;
    }
    if let Some(i) = r.find("model api ") {
        if let Ok(c) = r[i + 10..].chars().take_while(|c| c.is_ascii_digit()).collect::<String>().parse::<u16>() {
            return c == 429 || c == 408 || c == 529 || (500..600).contains(&c);
        }
    }
    if let Some(i) = r.find("http ") {
        if let Ok(c) = r[i + 5..].chars().take_while(|c| c.is_ascii_digit()).collect::<String>().parse::<u16>() {
            if c == 429 || (500..600).contains(&c) {
                return true;
            }
        }
    }
    TRANSIENT.iter().any(|t| r.contains(t))
}

/// A gateway route name (it becomes the URL path).
pub fn valid_route(name: &str) -> bool {
    !name.is_empty() && name.len() <= 63 && !name.starts_with('_') && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

/// Which strategy exposed each gateway route (from the node's finished
/// `expose_service` jobs).
pub fn route_owners(home: &Path) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    if let Ok(c) = FileCoordinator::open(&home.join("jobs.jsonl")) {
        for j in c.jobs() {
            if let (Action::ExposeService { name, .. }, JobState::Done(_), Some(s)) = (&j.job.action, &j.state, &j.job.strategy) {
                out.insert(name.clone(), s.clone());
            }
        }
    }
    out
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
            job_timeout_hours: 0,
            effector_timeout_s: 120,
            max_goal_chars: 32_000,
            retry: RetryCfg::default(),
            email: Default::default(),
            listing: Default::default(),
            optouts_file: PathBuf::from("/etc/throng/optouts.jsonl"),
            runner: Default::default(),
            toolbox: Default::default(),
            broker: Default::default(),
            signup: Default::default(),
            spend: Default::default(),
            library: Default::default(),
        }
    }
}

impl ExecutorCfg {
    /// Toolchains a worker needs for `develop_capability` jobs: the toolbox
    /// worker's (Python, Node, Rust), or the configured `needs`.
    pub fn capabilities_needs(&self) -> Vec<String> {
        if self.toolbox.enabled {
            vec!["git".into(), "python3".into(), "node".into(), "cargo".into()]
        } else {
            self.needs.clone()
        }
    }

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

/// The node's tools: `builtin:<name>` runs a built-in effector in process
/// ([`crate::effectors`]); anything else is a local executable. The node's
/// environment (its env file) is their only source of credentials.
pub struct Tools {
    pub home: PathBuf,
    pub cfg: ExecutorCfg,
    pub net: Box<dyn crate::effectors::Net>,
}

impl Effectors for Tools {
    fn run(&mut self, tool: &Path, input: &Value, timeout: Duration) -> std::result::Result<String, String> {
        let t = tool.to_string_lossy();
        if let Some(name) = t.strip_prefix("builtin:") {
            return crate::effectors::Builtins { home: &self.home, cfg: &self.cfg, net: &*self.net }.run(name, input);
        }
        if let Some(name) = t.strip_prefix("library:") {
            let lib = crate::capabilities::Library { cfg: &self.cfg.library, home: &self.home };
            let Some(a) = lib.active().get(name).cloned() else { return Err(format!("capability {name} is not active")) };
            let r = crate::capabilities::run_effector(&lib, &self.cfg.toolbox, name, &a, input);
            lib.record(json!({"event": "use", "cap": name, "version": a.version, "job": input["job"], "strategy": input["strategy"], "kind": "effector", "ok": r.is_ok(), "error": r.as_ref().err().map(|e| e.chars().take(300).collect::<String>())}));
            return r;
        }
        CommandEffectors.run(tool, input, timeout)
    }
}

/// Local executables.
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

/// The agent's `plan` block (effector parameters), if any: the last fenced
/// ```plan block holding a JSON object.
pub fn parse_plan(report: &str) -> Option<Value> {
    let i = report.rfind("```plan")?;
    let rest = &report[i + "```plan".len()..];
    let end = rest.find("```")?;
    serde_json::from_str::<Value>(rest[..end].trim()).ok().filter(|v| v.is_object())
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
    /// Strategy id -> its place in the node's order (0 first): queued jobs
    /// go out in this order, and the router gets it as the job's priority.
    /// Jobs of no strategy (capability development) go first.
    pub priority: BTreeMap<String, usize>,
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
        let tools = Tools { home: home.to_path_buf(), cfg: cfg.clone(), net: Box::new(crate::effectors::CurlNet) };
        Executor { home: home.to_path_buf(), cfg, policy, router, effectors: Box::new(tools), notes, priority: BTreeMap::new() }
    }

    /// With a given router and effectors (tests, other transports).
    pub fn with(home: &Path, cfg: &'a ExecutorCfg, policy: &'a Policy, router: Box<dyn RouterApi + 'a>, effectors: Box<dyn Effectors + 'a>) -> Executor<'a> {
        Executor { home: home.to_path_buf(), cfg, policy, router: Some(router), effectors, notes: vec![], priority: BTreeMap::new() }
    }

    /// One pass: outcomes of running jobs first, then queued jobs out.
    pub fn run(&mut self, ledger: &mut Ledger, log: &mut ActionLog, contacts: &mut Contacts, coord: &mut FileCoordinator) -> Result<Vec<String>> {
        if self.router.is_some() {
            self.poll(ledger, log, contacts, coord)?;
            self.retry_transient(coord)?;
            self.dispatch(ledger, log, contacts, coord)?;
            self.harvest()?;
        }
        self.backfill_routes();
        Ok(std::mem::take(&mut self.notes))
    }

    fn note(&mut self, s: String) {
        self.notes.push(s);
    }

    /// Failed jobs whose failure was transient go back to the queue, with a
    /// backoff, at most `retry.max_attempts` times; a job of a killed
    /// strategy is not retried.
    pub fn retry_transient(&mut self, coord: &mut FileCoordinator) -> Result<()> {
        let rc = self.cfg.retry.clone();
        if rc.max_attempts == 0 || is_stopped(&self.home) {
            return Ok(());
        }
        let t = now();
        let killed: Vec<String> = crate::util::read_json_or_default::<crate::node::State>(&self.home.join("state.json"))
            .map(|s| s.strategies.into_iter().filter(|s| s.phase == crate::strategy::Phase::Killed).map(|s| s.id).collect())
            .unwrap_or_default();
        let failed: Vec<JobRec> = coord.jobs().filter(|j| matches!(j.state, JobState::Failed(_))).cloned().collect();
        for rec in failed {
            let JobState::Failed(reason) = &rec.state else { continue };
            let code = rec.code.clone().unwrap_or_default();
            if !transient_failure(&code, reason, rec.job.action.kind()) {
                continue;
            }
            let infra = infra_failure(reason);
            if (!infra && rec.attempts >= rc.max_attempts) || (infra && rec.infra_retries >= MAX_INFRA_RETRIES) {
                continue;
            }
            if t.saturating_sub(rec.updated) > rc.window_hours * 3600 {
                continue;
            }
            if rec.job.strategy.as_ref().is_some_and(|s| killed.contains(s)) {
                continue;
            }
            let n = if infra { rec.attempts } else { rec.attempts + 1 };
            let k = if infra { rec.infra_retries + 1 } else { n };
            let wait = rc.base_minutes.saturating_mul(1u64 << (k.max(1) - 1).min(16)).min(rc.max_minutes) * 60;
            let not_before = rec.updated + wait;
            coord.retry(&rec.job.id, n, not_before, reason)?;
            self.note(format!(
                "{} ({}) failed transiently [{code}]{}; retry {n}/{} {}",
                rec.job.id,
                rec.job.action.kind(),
                if infra { format!(" on the node's infrastructure (not counted; infrastructure retry {k}/{MAX_INFRA_RETRIES})") } else { String::new() },
                rc.max_attempts,
                if not_before <= t { "now".to_string() } else { format!("after {}", crate::util::rfc3339(not_before)) }
            ));
        }
        Ok(())
    }

    /// Routes registered before 0.5.6 carry no strategy: fill it in from
    /// the `expose_service` job that made them (settlements and prices are
    /// attributed by it).
    fn backfill_routes(&mut self) {
        let path = &self.cfg.services_file;
        let Some(mut file) = std::fs::read(path).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()) else { return };
        let owners = route_owners(&self.home);
        let mut changed = false;
        if let Some(m) = file["services"].as_object_mut() {
            for (name, r) in m.iter_mut() {
                if r.get("strategy").and_then(|s| s.as_str()).is_none() {
                    if let Some(s) = owners.get(name) {
                        r["strategy"] = json!(s);
                        changed = true;
                    }
                }
            }
        }
        if changed && write_atomic(path, serde_json::to_string_pretty(&file).unwrap_or_default().as_bytes()).is_ok() {
            if !self.cfg.services_owner.is_empty() {
                let _ = Command::new("chown").arg(format!("{0}:{0}", self.cfg.services_owner)).arg(path).stdin(Stdio::null()).status();
            }
            self.note("gateway routes: strategy filled in from their expose_service jobs".into());
        }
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
        platform_of(a).and_then(|p| self.cfg.effectors.get(&format!("{k}:{}", p.to_ascii_lowercase()))).or_else(|| self.cfg.effectors.get(k)).cloned().or_else(|| self.library_effector(a))
    }

    /// An active library capability that provides this kind (its use still
    /// passes the policy gate first).
    fn library_effector(&self, a: &Action) -> Option<PathBuf> {
        if !self.cfg.library.enabled || self.cfg.library.owner_only.iter().any(|k| k == a.kind()) {
            return None;
        }
        let lib = crate::capabilities::Library { cfg: &self.cfg.library, home: &self.home };
        lib.provider(a.kind(), platform_of(a)).map(|(n, _)| PathBuf::from(format!("library:{n}")))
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

    /// How this node runs a strategy's service, for a build on its workspace
    /// when the runner is on: the facts of the machinery (entry file, port,
    /// the gateway's path and payment handling), never what to build.
    fn deploy_contract(&self, rec: &JobRec) -> String {
        if !self.cfg.runner.enabled {
            return String::new();
        }
        let route = rec.job.strategy.as_ref().and_then(|s| route_owners(&self.home).into_iter().find(|(_, o)| o == s).map(|(r, _)| r)).or_else(|| {
            let v: Value = serde_json::from_slice(&std::fs::read(&self.cfg.services_file).ok()?).ok()?;
            let st = rec.job.strategy.as_deref()?;
            v["services"].as_object()?.iter().find(|(_, r)| r["strategy"] == st).map(|(n, _)| n.clone())
        });
        let at = match (&route, self.cfg.public_base_url.trim().trim_end_matches('/')) {
            (Some(r), b) if !b.is_empty() => format!("{b}/{r}/"),
            (Some(r), _) => format!("/{r}/ on the node's gateway"),
            (None, _) => "the route the node exposes for this strategy".into(),
        };
        let entry = &self.cfg.runner.entry;
        format!(
            "\n\nHow this node runs the service (machinery facts, not what to build): the service runner starts it from this repository only when a committed executable `{entry}` is at its root and `sh ./checks.sh` passes on that revision; without `{entry}` nothing starts and the public URL answers 503. `{entry}` starts the HTTP service in the foreground, listening on 127.0.0.1 at the port in the environment variable PORT (HOST is 127.0.0.1), as an unprivileged user{}. It is published at {at}: a request for <route>/<path> reaches the service as /<path> (header X-Forwarded-Prefix). Payment is done by the gateway, not the service: on a priced route the gateway answers unpaid requests with the x402 402 terms, verifies and settles the payment, and only then forwards the request without the payment headers, so the service answers every request it receives with the paid result and never returns its own 402. A test in tests/ that starts the service with `{entry}` on a free port and makes a real request to it keeps a revision that does not start or answer from being accepted.",
            if self.cfg.runner.container { " in the toolbox container (Python 3, Node.js, Rust, git; install dependencies in the script or vendor them)" } else { "" }
        )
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
        let lib = if self.cfg.library.enabled { crate::capabilities::Library { cfg: &self.cfg.library, home: &self.home }.goal_block(&head) } else { String::new() };
        let mut g = format!("{head}{lib}\n\n{}{}", self.objective(), self.constraints(rec));
        if g.chars().count() > self.cfg.max_goal_chars {
            g = g.chars().take(self.cfg.max_goal_chars.saturating_sub(40)).collect::<String>() + "\n[constraints truncated]";
        }
        g
    }

    fn workspace(&mut self, rec: &JobRec) -> Option<(PathBuf, String)> {
        if let Action::DevelopCapability { name, .. } = &rec.job.action {
            if crate::capabilities::valid_name(name) {
                return self.workspace_named(&format!("cap-{name}"), CAP_CHECKS);
            }
            return None;
        }
        let name: String = rec.job.strategy.clone().unwrap_or_else(|| "node".into()).chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
        self.workspace_named(&name, WORKSPACE_CHECKS)
    }

    fn workspace_named(&mut self, name: &str, checks: &str) -> Option<(PathBuf, String)> {
        let dir = self.cfg.workspace_dir.as_ref()?;
        let path = dir.join(name);
        if !path.join(".git").exists() {
            let ok = std::fs::create_dir_all(&path).is_ok()
                && std::fs::write(path.join("throng.toml"), WORKSPACE_TOML).is_ok()
                && std::fs::write(path.join("checks.sh"), checks).is_ok()
                && git(&path, &["init", "-q"]).is_ok()
                && git(&path, &["add", "-A"]).is_ok()
                && git(&path, &["-c", "user.name=throng economy", "-c", "user.email=economy@throng.local", "commit", "-q", "--allow-empty", "-m", "workspace"]).is_ok();
            if !ok {
                self.note(format!("workspace {} could not be created", path.display()));
                return None;
            }
            self.chown(&path);
        }
        let url = if self.cfg.workspace_repo.trim().is_empty() { format!("file://{}", path.display()) } else { self.cfg.workspace_repo.replace("{strategy}", name) };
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

    /// A job's place in the node's order (0 first; no strategy: 0; a
    /// strategy the node did not rank: after every ranked one).
    pub fn rank_of(&self, rec: &JobRec) -> usize {
        rec.job.strategy.as_ref().map(|s| self.priority.get(s).copied().unwrap_or(self.priority.len())).unwrap_or(0)
    }

    /// The router's priority for a job (higher first; at least 1, above the
    /// router's own scheduled jobs at 0).
    fn router_priority(&self, rec: &JobRec) -> i64 {
        (self.priority.len() as i64 + 1 - self.rank_of(rec) as i64).max(1)
    }

    fn dispatch(&mut self, ledger: &mut Ledger, log: &mut ActionLog, contacts: &mut Contacts, coord: &mut FileCoordinator) -> Result<()> {
        let stopped = is_stopped(&self.home);
        let mut running = coord.jobs().filter(|j| matches!(j.state, JobState::Running(_))).count();
        let t_now = now();
        let mut queued: Vec<JobRec> = coord.jobs().filter(|j| j.state == JobState::Queued && j.not_before <= t_now).cloned().collect();
        queued.sort_by_key(|j| (self.rank_of(j), j.job.created_at));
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
                    let more = self.obtain_capability(&rec, &a, &code, ledger, log, contacts, coord);
                    self.fail(&rec, ledger, coord, &code, &format!("{why}{more}"), vec![])?;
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
            let spec = if let Action::DevelopCapability { name, purpose, provides } = &a {
                if !self.cfg.library.enabled || !crate::capabilities::valid_name(name) {
                    self.fail(
                        &rec,
                        ledger,
                        coord,
                        "missing_capability:capability_library",
                        &format!("capability {name:?}: the library is not enabled on this node, or the name is not lowercase letters, digits and dashes"),
                        vec![],
                    )?;
                    continue;
                }
                let Some((_, url)) = self.workspace(&rec) else {
                    self.fail(&rec, ledger, coord, "no_workspace", "executor.workspace_dir is not set", vec![])?;
                    continue;
                };
                let head = format!("[throng economy job {}{}] {}", rec.job.id, rec.job.strategy.as_ref().map(|s| format!(", strategy {s}")).unwrap_or_default(), develop_goal(name, purpose, provides));
                let budget = if rec.job.budget_usd > 0.0 { rec.job.budget_usd } else { self.cfg.library.develop_budget_usd };
                json!({"kind": "code", "repo": {"url": url, "rev": ""}, "goal": self.goal(head, &rec), "budget_usd": (budget > 0.0).then_some(budget), "needs": self.cfg.capabilities_needs(), "origin": format!("economy:{}", rec.job.id)})
            } else if let Action::LocalWork { description } = &a {
                let head = format!("[throng economy job {}{}] {description}", rec.job.id, rec.job.strategy.as_ref().map(|s| format!(", strategy {s}")).unwrap_or_default());
                let code = match self.cfg.local_work.as_str() {
                    "research" => None,
                    _ => self.workspace(&rec),
                };
                match code {
                    Some((_, url)) => {
                        let head = format!("{head}{}", self.deploy_contract(&rec));
                        json!({"kind": "code", "repo": {"url": url, "rev": ""}, "goal": self.goal(head, &rec), "budget_usd": (rec.job.budget_usd > 0.0).then_some(rec.job.budget_usd), "needs": self.cfg.needs, "origin": format!("economy:{}", rec.job.id)})
                    }
                    None => {
                        json!({"kind": "research", "goal": self.goal(head, &rec), "budget_usd": (rec.job.budget_usd > 0.0).then_some(rec.job.budget_usd), "research": true, "origin": format!("economy:{}", rec.job.id)})
                    }
                }
            } else {
                let head = format!(
                    "[throng economy job {}] The node's policy cleared this action:\n{}\n\nPrepare it for execution: use fetch_url (and web search when available) to check that the platform, recipient and details are current and correct, and refine only its free text if that is needed. You cannot perform the side effect: the node's policy gate performs it with its own tool after checking it against the policy again. End your reply with exactly one fenced block tagged effect that holds the action JSON to execute (same action kind, platform, recipients, identity, destination and price; amounts may only go down), or null with the reason above it if it should not be executed:\n```effect\n{}\n```\nIf the node's tool for this action needs parameters that are not part of the action (for create_account: the sign-up URL and browser steps such as {{\"signup_url\":\"https://...\",\"steps\":[{{\"fill\":\"#email\",\"value\":\"{{email}}\"}},{{\"click\":\"button[type=submit]\"}}]}}, where {{email}}, {{password}}, {{company}}, {{name}} and {{address}} are filled in by the tool), put them in one fenced block tagged plan before the effect block.",
                    rec.job.id,
                    serde_json::to_string_pretty(&a)?,
                    serde_json::to_string(&a)?
                );
                json!({"kind": "research", "goal": self.goal(head, &rec), "budget_usd": (rec.job.budget_usd > 0.0).then_some(rec.job.budget_usd), "research": true, "origin": format!("economy:{}", rec.job.id)})
            };
            let mut spec = spec;
            spec["priority"] = json!(self.router_priority(&rec));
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
                    if self.cfg.job_timeout_hours > 0 && now().saturating_sub(rec.updated) > self.cfg.job_timeout_hours * 3600 {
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
        if let Action::DevelopCapability { name, .. } = &rec.job.action {
            let Some(p) = v["patch"].as_str().filter(|p| !p.trim().is_empty()) else {
                return Ok(Gate::Failed("capability_not_built".into(), format!("router job {rj}: no verified change"), arts));
            };
            if let Err(e) = self.commit_patch(rec, p) {
                return Ok(Gate::Failed("capability_not_built".into(), format!("router job {rj}: the verified patch did not apply: {e}"), arts));
            }
            let Some((ws, _)) = self.workspace(rec) else { return Ok(Gate::Failed("no_workspace".into(), "no workspace".into(), arts)) };
            let lib = crate::capabilities::Library { cfg: &self.cfg.library, home: &self.home };
            let tb = self.cfg.toolbox.clone();
            let ccfg = self.cfg.library.clone();
            let mut check = |stage: &Path, m: &crate::capabilities::Manifest| crate::capabilities::verify_in_toolbox(&ccfg, &tb, stage, m);
            return Ok(match lib.promote(&ws, Some(&rec.job.id), &mut check) {
                Ok((n, ver)) => {
                    lib.record(json!({"event": "promote", "cap": n, "version": ver, "job": rec.job.id, "strategy": rec.job.strategy}));
                    Gate::Done(format!("capability {n} v{ver} verified and promoted to the library (router job {rj}, model spend ${spent:.4})"), arts)
                }
                Err(e) => {
                    lib.record(json!({"event": "rejected", "cap": name, "job": rec.job.id, "why": e.chars().take(500).collect::<String>()}));
                    Gate::Failed("capability_rejected".into(), e, arts)
                }
            });
        }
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
            Ok(Some(effect)) => self.gate_with(rec, effect, parse_plan(report), &format!("prepared by router job {rj}"), ledger, log, contacts).map(|g| match g {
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
        self.gate_with(rec, effect, None, why, ledger, log, contacts)
    }

    /// [`Executor::gate`] with the agent's `plan` (effector parameters that
    /// are not part of the action: the gate judges the action alone).
    #[allow(clippy::too_many_arguments)]
    fn gate_with(&mut self, rec: &JobRec, effect: Action, plan: Option<Value>, why: &str, ledger: &mut Ledger, log: &mut ActionLog, contacts: &mut Contacts) -> Result<Gate> {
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
            let r = self.expose_for(name, *port, strategy.as_deref());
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
        let input = json!({"job": rec.job.id, "strategy": strategy, "action": effect, "plan": plan});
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
            Err(e) => {
                if let Some((kind, needed, detail)) = crate::owner::from_output(e.trim_start_matches("needs_owner ")) {
                    let platform = platform_of(&effect).unwrap_or("").to_string();
                    let (id, new) = crate::owner::file(&self.home, &kind, &platform, &needed, &detail, Some(&rec.job.id), strategy.as_deref())?;
                    self.note(format!("{}: needs the owner ({kind}): {id}{}", rec.job.id, if new { " filed" } else { " (already open)" }));
                    return Ok(Gate::Failed(format!("needs_owner:{kind}"), format!("{needed}: {detail} (owner request {id})"), arts));
                }
                Ok(Gate::Failed("effector_failed".into(), e, arts))
            }
        }
    }

    /// A job failed with `missing_capability`: obtain the capability through
    /// authorized means. Kinds reserved to the owner (spending instruments,
    /// payouts) file one owner request; anything else queues one
    /// `develop_capability` job for it (deduplicated, capped per day).
    /// Returns a note for the failure reason.
    #[allow(clippy::too_many_arguments)]
    fn obtain_capability(&mut self, rec: &JobRec, a: &Action, code: &str, ledger: &mut Ledger, log: &mut ActionLog, contacts: &mut Contacts, coord: &mut FileCoordinator) -> String {
        let cc = &self.cfg.library;
        let kind = a.kind();
        let platform = platform_of(a).unwrap_or("").to_ascii_lowercase();
        if cc.owner_only.iter().any(|k| k == kind) || code == "missing_capability:public_inbound_endpoint" {
            let needed = match kind {
                "spend" | "move_money" => "approve and provision a spending instrument within the node's financial limits".to_string(),
                _ => format!("provide the capability {code}"),
            };
            return match crate::owner::file(
                &self.home,
                "authorization",
                &platform,
                &needed,
                &format!("job {} ({kind}{}) needs {code}", rec.job.id, if platform.is_empty() { String::new() } else { format!(" on {platform}") }),
                Some(&rec.job.id),
                rec.job.strategy.as_deref(),
            ) {
                Ok((id, _)) => format!("; owner request {id}"),
                Err(e) => format!("; owner request failed: {e}"),
            };
        }
        if !cc.enabled || !cc.auto_develop || !code.starts_with("missing_capability:effector:") {
            return String::new();
        }
        let key = code.trim_start_matches("missing_capability:effector:").to_string();
        let path = self.home.join("develop-requests.json");
        let mut seen: BTreeMap<String, Value> = crate::util::read_json_or_default(&path).unwrap_or_default();
        if let Some(v) = seen.get(&key) {
            return format!("; develop_capability job {} already opened for it", v["job"].as_str().unwrap_or("?"));
        }
        let today = day(now());
        if seen.values().filter(|v| v["day"].as_str() == Some(today.as_str())).count() >= cc.max_develop_per_day {
            return "; the daily cap of develop_capability jobs is reached".into();
        }
        let name: String = format!("{}-{}", kind.replace('_', "-"), if platform.is_empty() { "any".into() } else { platform.clone() })
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' })
            .collect::<String>()
            .chars()
            .take(48)
            .collect();
        let action = Action::DevelopCapability {
            name: name.clone(),
            purpose: format!(
                "an effector that performs `{kind}`{} as cleared by the policy gate (the node met this need in job {} and had no tool for it)",
                if platform.is_empty() { String::new() } else { format!(" on {platform}") },
                rec.job.id
            ),
            provides: vec![format!("effector:{key}")],
        };
        let budget = cc.develop_budget_usd;
        match crate::node::take_action(&self.home, self.policy, ledger, log, contacts, coord, rec.job.strategy.as_deref(), action, &format!("obtain missing capability {code}"), budget) {
            Ok(Ok(id)) => {
                seen.insert(key, json!({"job": id, "day": today, "from": rec.job.id}));
                let _ = crate::util::write_json_atomic(&path, &seen);
                format!("; develop_capability job {id} opened to build it")
            }
            Ok(Err(why)) => format!("; develop_capability refused: {why}"),
            Err(e) => format!("; develop_capability failed: {e}"),
        }
    }

    /// `expose_service`: a route `/<name>/` on the router's service gateway
    /// to a loopback port, published at `public_base_url`. A port below 1024
    /// (the public port the action names) gets a stable loopback port for
    /// the service to listen on. Returns the public URL and where the
    /// service must listen.
    pub fn expose(&mut self, name: &str, port: u16) -> std::result::Result<String, String> {
        self.expose_for(name, port, None)
    }

    /// [`Executor::expose`] for a strategy (the route remembers it; an
    /// existing route keeps its price and text).
    pub fn expose_for(&mut self, name: &str, port: u16, strategy: Option<&str>) -> std::result::Result<String, String> {
        if !valid_route(name) {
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
        if !file["services"][name].is_object() {
            file["services"][name] = json!({});
        }
        file["services"][name]["port"] = json!(backend);
        if let Some(st) = strategy {
            file["services"][name]["strategy"] = json!(st);
        }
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

/// A capability workspace's check: the capability's own `setup` and
/// `tests` commands from `capability.toml`.
const CAP_CHECKS: &str = "#!/bin/sh\n# Runs this capability's setup and tests (capability.toml); a change is accepted only when they pass.\nset -e\n[ -f capability.toml ] || { echo 'no capability.toml yet'; exit 1; }\nS=$(sed -n 's/^setup *= *\"\\(.*\\)\"/\\1/p' capability.toml | head -1)\nT=$(sed -n 's/^tests *= *\"\\(.*\\)\"/\\1/p' capability.toml | head -1)\n[ -n \"$T\" ] || { echo 'capability.toml has no tests'; exit 1; }\n[ -z \"$S\" ] || sh -c \"$S\"\nsh -c \"$T\"\necho ok\n";

/// The goal of a `develop_capability` job (mechanism only: what to build is the node's choice).
fn develop_goal(name: &str, purpose: &str, provides: &[String]) -> String {
    format!(
        "Develop the capability `{name}` for this node's capability library: {purpose}\nIt should provide: {}.\n\nYou work in this repository (the capability's workspace) inside the toolbox: Debian with Python 3 (pip install --user, uv in a venv), Node.js (npm), Rust (cargo), git, build tools, SQLite/PostgreSQL, and headless Chromium with Playwright (`throng-browse` takes a JSON request on stdin: url and steps; private addresses are refused). Install what you need there (`sudo apt-get update && sudo apt-get install -y <pkg>` is allowed). Research existing solutions first (web search, fetch, the browser; reuse well-maintained open-source libraries and public APIs before writing your own), and check the capability library under /capabilities for something to build on.\n\nDeliver, committed in this repository:\n- capability.toml with: name = \"{name}\", purpose, kind (tool, effector, adapter, skill or service), interface (stdin-json: one JSON object on stdin, one JSON line on stdout; or cli, http, library), entrypoint (the command, run in the capability's directory), setup (installs dependencies from the lockfiles only), tests (the command that runs the tests), provides, [[dependencies]] with ecosystem, name, exact version and license for every direct dependency, lockfiles (e.g. requirements.lock with hashes from `pip-compile --generate-hashes` or `uv pip compile --generate-hashes`, package-lock.json, Cargo.lock), sources (URLs you used) and licenses.\n- the code and tests that prove it works (the engine accepts the change only when `sh ./checks.sh` passes; it runs setup then tests).\nAn effector receives {{\"job\",\"strategy\",\"action\",\"plan\"}} on stdin after the node's policy gate cleared the action; it performs exactly that action and prints one JSON line (ok, details). If a step needs a person (CAPTCHA, phone or ID verification, a payment card, a signature), it stops and prints {{\"ok\":false,\"needs_owner\":{{\"kind\":\"captcha|phone|identity|payment_card|signature\",\"detail\":\"...\"}}}} and exits 3; it never works around such a step. Owner credentials are never in the environment: GitHub, Vercel, Gmail (read) and the node's own account vault are reached through the credential broker at $THRONG_BROKER_URL with the token in $THRONG_BROKER_TOKEN_FILE (POST /v1/github {{method,path,body}}, /v1/vercel, /v1/gmail/search {{q}}, /v1/gmail/get {{id}}, /v1/vault/put {{name,value}}, /v1/vault/get {{name}}; git over $THRONG_BROKER_URL/git/github.com/<owner>/<repo>.git with header Authorization: Bearer <token>). Spending, payouts, the node's policy, ledger, logs and configuration are outside what a capability can reach or change.\nAfter the engine accepts the change, the node verifies it again in a fresh container (dependencies from the lockfiles, tests, known-vulnerability scan, license rules) and only then promotes it as a new version.",
        if provides.is_empty() { "a tool other jobs can call".to_string() } else { provides.join(", ") }
    )
}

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
    fn a_build_on_a_workspace_is_told_how_the_runner_serves_it() {
        let mut e = env(0.0, &[]);
        e.cfg.workspace_dir = Some(e.home.join("ws"));
        e.cfg.local_work = "code".into();
        e.cfg.runner.enabled = true;
        e.act(Action::LocalWork { description: "build it".into() });
        e.tick();
        let spec = e.router.0.borrow().submitted[0].clone();
        assert_eq!(spec["kind"], "code");
        let goal = spec["goal"].as_str().unwrap().to_string();
        assert!(goal.contains("executable `serve.sh`") && goal.contains("PORT") && goal.contains("never returns its own 402"), "{goal}");
        let mut e = env(0.0, &[]);
        e.cfg.workspace_dir = Some(e.home.join("ws"));
        e.cfg.local_work = "code".into();
        e.act(Action::LocalWork { description: "build it".into() });
        e.tick();
        assert!(!e.router.0.borrow().submitted[0]["goal"].as_str().unwrap().contains("serve.sh"), "runner off: no contract");
    }

    #[test]
    fn router_failures_and_lost_jobs_come_back_as_failed_with_a_code() {
        let mut e = env(0.0, &[]);
        e.cfg.retry.max_attempts = 0;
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
    fn transient_failures_are_retried_with_backoff_and_a_cap() {
        let mut e = env(0.0, &[]);
        e.cfg.retry = RetryCfg { max_attempts: 2, base_minutes: 0, max_minutes: 0, window_hours: 72 };
        let a = e.act(Action::LocalWork { description: "a".into() });
        let b = e.act(Action::LocalWork { description: "b".into() });
        e.tick();
        // a: the network was not up; b: a permanent refusal
        e.router.0.borrow_mut().jobs.insert("j0".into(), json!({"id": "j0", "state": "failed", "error": "planning: connect 10.0.2.2: Network unreachable (os error 101)"}));
        e.router.0.borrow_mut().jobs.insert("j1".into(), json!({"id": "j1", "state": "failed", "error": "job budget $1.00 spent"}));
        let notes = e.tick();
        assert!(notes.iter().any(|n| n.contains(&a) && n.contains("retry 1/2")), "{notes:?}");
        // a went out again as a new router job; b stays failed
        assert_eq!(e.rec(&a).state, JobState::Running("j2".into()));
        assert_eq!(e.rec(&a).attempts, 1);
        assert_eq!(e.rec(&b).code.as_deref(), Some("router_failed"));
        e.router.0.borrow_mut().jobs.insert("j2".into(), json!({"id": "j2", "state": "failed", "error": "planning: model API 503: Loading model"}));
        e.tick();
        assert_eq!(e.rec(&a).attempts, 2);
        e.router.0.borrow_mut().jobs.insert("j3".into(), json!({"id": "j3", "state": "failed", "error": "planning: connect: Network unreachable"}));
        e.tick();
        assert!(matches!(e.rec(&a).state, JobState::Failed(_)), "the cap holds: {:?}", e.rec(&a));
        assert_eq!(e.router.0.borrow().submitted.len(), 4);
        // the retry is in the event log and survives a reopen
        let r = FileCoordinator::open(&e.home.join("jobs.jsonl")).unwrap().get(&a).unwrap().clone();
        assert_eq!(r.attempts, 2);
        assert_eq!(r.outcome()["retries"], 2);
    }

    #[test]
    fn retries_wait_for_their_backoff_and_skip_what_must_not_repeat() {
        let mut e = env(10.0, &["spend:apify", "send_message:email"]);
        e.cfg.retry = RetryCfg { max_attempts: 3, base_minutes: 30, max_minutes: 60, window_hours: 72 };
        let a = e.act(Action::LocalWork { description: "a".into() });
        e.tick();
        e.router.0.borrow_mut().jobs.insert("j0".into(), json!({"id": "j0", "state": "failed", "error": "planning: Network unreachable"}));
        e.tick();
        let r = e.rec(&a);
        assert_eq!(r.state, JobState::Queued, "queued again, waiting");
        assert!(r.not_before >= now() + 29 * 60);
        e.tick();
        assert_eq!(e.router.0.borrow().submitted.len(), 1, "not sent before its backoff");
        // classification
        assert!(transient_failure("router_failed", "router job j: planning: connect 10.0.2.2: Network unreachable (os error 101)", "local_work"));
        assert!(transient_failure("router_lost_job", "the router has no job j", "local_work"));
        // infrastructure failures reported as subtask rejections are retried
        assert!(transient_failure(
            "router_failed",
            "router job j: subtask 3 rejected 3 times; last: did not finish: clone file:///srv/w/s: fatal: detected dubious ownership in repository",
            "local_work"
        ));
        assert!(transient_failure("router_failed", "router job j: subtask 1 rejected 3 times; last: open /srv/w/s/x: Permission denied (os error 13)", "local_work"));
        assert!(!transient_failure("router_failed", "router job j: subtask 2 rejected 3 times; last: verification failed: tests/a.sh exit 1", "local_work"));
        assert!(transient_failure("router_failed", "router job j: subtask 1 rejected 3 times; last: did not finish: no free slot", "local_work"));
        assert!(infra_failure("router job j: subtask 1 lost 5 times; last: did not finish: no free slot"));
        assert!(!infra_failure("router job j: subtask 2 rejected 3 times; last: verification failed"));
        assert!(transient_failure("effector_failed", "x402scan HTTP 503: down", "publish_listing"));
        assert!(!transient_failure("effector_failed", "email provider HTTP 503", "send_message"), "a message may have gone out");
        assert!(!transient_failure("router_failed", "planning: Network unreachable", "spend"));
        assert!(!transient_failure("router_failed", "planning: Network unreachable", "move_money"));
        for code in [
            "forbidden_at_execution",
            "missing_capability:effector:publish_listing:x402",
            "effect_mismatch",
            "declined_by_agent",
            "no_effect",
            "router_rejected",
            "stopped",
            "router_cancelled",
            "expose_refused",
            "timeout",
        ] {
            assert!(!transient_failure(code, "Network unreachable", "local_work"), "{code}");
        }
        assert!(!transient_failure("router_failed", "router job j: model API 400: bad request", "local_work"));
        assert!(!transient_failure("router_failed", "router job j: job budget $1.00 spent", "local_work"));
        assert!(!transient_failure("router_failed", "router job j: subtask 1 rejected: verification failed", "local_work"));
    }

    #[test]
    fn stop_and_killed_strategies_are_not_retried() {
        let mut e = env(0.0, &[]);
        e.cfg.retry = RetryCfg { max_attempts: 2, base_minutes: 0, max_minutes: 0, window_hours: 72 };
        let a = e.act(Action::LocalWork { description: "a".into() });
        e.tick();
        e.router.0.borrow_mut().jobs.insert("j0".into(), json!({"id": "j0", "state": "failed", "error": "planning: Network unreachable"}));
        let mut st = crate::node::State::default();
        let mut s = crate::strategy::Strategy {
            id: "s1".into(),
            opportunity: "o".into(),
            title: "t".into(),
            tag: "s1".into(),
            phase: crate::strategy::Phase::Killed,
            budget_usd: 1.0,
            budget_days: 30,
            created_at: 0,
            started_at: None,
            deadline: None,
            realized_net: 0,
            spent: 0,
            plan: vec![],
            history: vec![],
        };
        st.strategies.push(s.clone());
        crate::util::write_json_atomic(&e.home.join("state.json"), &st).unwrap();
        e.tick();
        assert_eq!(e.rec(&a).code.as_deref(), Some("router_failed"), "a killed strategy's job is not retried");
        s.phase = crate::strategy::Phase::Trial;
        st.strategies = vec![s];
        crate::util::write_json_atomic(&e.home.join("state.json"), &st).unwrap();
        stop(&e.home, "t").unwrap();
        e.tick();
        assert_eq!(e.rec(&a).code.as_deref(), Some("router_failed"), "nothing is retried under the stop");
    }

    // ------------------------------------------------------------ built-in effectors

    /// Scripted HTTPS for the built-in effectors.
    #[derive(Clone, Default)]
    #[allow(clippy::type_complexity)]
    struct MockNet(Rc<RefCell<Vec<(String, Vec<(String, String)>, String)>>>, Rc<RefCell<Vec<(u16, String)>>>);
    impl crate::effectors::Net for MockNet {
        fn post(&self, url: &str, headers: &[(String, crate::http::Secret)], body: &str) -> Result<crate::effectors::Reply> {
            self.0.borrow_mut().push((url.into(), headers.iter().map(|(k, v)| (k.clone(), v.expose().to_string())).collect(), body.into()));
            let mut q = self.1.borrow_mut();
            let (c, b) = if q.is_empty() { (200, "{}".to_string()) } else { q.remove(0) };
            Ok((c, vec![], b))
        }
    }

    impl Env {
        fn builtin(&mut self, net: &MockNet) -> Vec<String> {
            let tools = Tools { home: self.home.clone(), cfg: self.cfg.clone(), net: Box::new(net.clone()) };
            let mut ex = Executor::with(&self.home, &self.cfg, &self.policy, Box::new(self.router.clone()), Box::new(tools));
            ex.run(&mut self.ledger, &mut self.log, &mut self.contacts, &mut self.coord).unwrap()
        }
    }

    fn builtin_env() -> (Env, MockNet) {
        let mut e = env(0.0, &[]);
        e.cfg.prepare_outward = false;
        e.cfg.public_base_url = "https://skynet.example.ts.net".into();
        e.cfg.services_file = e.home.join("services.json");
        e.cfg.effectors.insert("send_message:email".into(), PathBuf::from("builtin:email"));
        e.cfg.effectors.insert("publish_listing:x402".into(), PathBuf::from("builtin:x402-listing"));
        e.cfg.effectors.insert("set_price:x402".into(), PathBuf::from("builtin:x402-price"));
        e.cfg.email.from = "Tensorust LLC <hello@auth.tensorust.com>".into();
        e.cfg.email.from_domains = vec!["auth.tensorust.com".into()];
        e.cfg.email.optout_key_file = e.home.join("optout.key");
        std::fs::write(&e.cfg.email.optout_key_file, "11".repeat(32)).unwrap();
        e.cfg.listing.key_file = Some(e.home.join("listing.key"));
        std::env::set_var("RESEND_API_KEY", "re_test_key");
        (e, MockNet::default())
    }

    #[test]
    fn email_effector_sends_one_plain_text_message_with_an_opt_out_link() {
        let (mut e, net) = builtin_env();
        let body = format!("Subject: Your API\n{OK_BODY}");
        let m = e.act(email("Buyer@Example.com", &body));
        net.1.borrow_mut().push((200, "{\"id\":\"em_1\"}".into()));
        e.builtin(&net);
        assert!(matches!(e.rec(&m).state, JobState::Done(ref s) if s.contains("em_1")), "{:?}", e.rec(&m));
        let calls = net.0.borrow();
        assert_eq!(calls.len(), 1);
        let (url, headers, sent) = &calls[0];
        assert_eq!(url, "https://api.resend.com/emails");
        assert!(headers.iter().any(|(k, v)| k == "Authorization" && v == "Bearer re_test_key"));
        assert!(headers.iter().any(|(k, v)| k == "Idempotency-Key" && v.contains(&m)));
        let v: Value = serde_json::from_str(sent).unwrap();
        assert_eq!(v["to"], json!(["buyer@example.com"]));
        assert_eq!(v["from"], "Tensorust LLC <hello@auth.tensorust.com>");
        assert_eq!(v["subject"], "Your API");
        assert!(v.get("html").is_none(), "plain text only");
        let text = v["text"].as_str().unwrap();
        assert!(text.contains("Reply STOP to opt out") && text.contains("1 Test St"));
        let key = [0x11u8; 32];
        let link = format!("https://skynet.example.ts.net/_optout?r=buyer%40example.com&t={}", crate::effectors::optout_token(&key, "buyer@example.com"));
        assert!(text.contains(&link), "{text}");
        assert_eq!(v["headers"]["List-Unsubscribe"], format!("<{link}>"));
        // the gate-then-act record
        let rec = e.log.records().last().unwrap();
        assert!(rec.verdict.is_allow() && rec.stage.as_deref() == Some("execute") && rec.why.contains("builtin:email"));
    }

    #[test]
    fn email_effector_refusals_never_reach_the_provider() {
        // opted out through the gateway's link before the job ran
        let (mut e, net) = builtin_env();
        let m = e.act(email("a@example.com", OK_BODY));
        std::fs::write(e.home.join("optouts.jsonl"), "{\"recipient\":\"a@example.com\"}\n").unwrap();
        let mut st = crate::node::State::default();
        assert_eq!(crate::node::apply_optouts(&e.home.join("optouts.jsonl"), &mut st, &mut e.contacts), Some(1));
        e.builtin(&net);
        assert_eq!(e.rec(&m).code.as_deref(), Some("forbidden_at_execution"));
        // over the daily cap
        let (mut e2, _) = builtin_env();
        let mut pc = test_config();
        pc.messages_per_day = 1;
        e2.policy = Policy::new(pc);
        e2.act(email("x@example.com", OK_BODY));
        let refused = take_action(&e2.home, &e2.policy, &mut e2.ledger, &mut e2.log, &mut e2.contacts, &mut e2.coord, Some("s1"), email("y@example.com", OK_BODY), "t", 0.5).unwrap();
        assert!(refused.is_err(), "over the cap: refused at clearing");
        // a sender on a domain that is not verified: the tool refuses
        let (mut e3, _) = builtin_env();
        e3.cfg.email.from = "Tensorust LLC <hello@gmail.com>".into();
        let j = e3.act(email("z@example.com", OK_BODY));
        e3.builtin(&net);
        assert_eq!(e3.rec(&j).code.as_deref(), Some("effector_failed"));
        assert!(matches!(e3.rec(&j).state, JobState::Failed(ref s) if s.contains("from_domains")));
        // a second message to the same recipient is refused at clearing
        let (mut e4, _) = builtin_env();
        e4.act(email("w@example.com", OK_BODY));
        assert!(take_action(
            &e4.home,
            &e4.policy,
            &mut e4.ledger,
            &mut e4.log,
            &mut e4.contacts,
            &mut e4.coord,
            Some("s1"),
            email("w@example.com", "Again. Tensorust LLC, 1 Test St, Testville. Reply STOP to opt out."),
            "t",
            0.5
        )
        .unwrap()
        .is_err());
        assert!(net.0.borrow().is_empty(), "the provider was never called");
    }

    #[test]
    fn listing_effector_prices_the_strategys_routes_and_registers_with_siwx() {
        let (mut e, net) = builtin_env();
        std::fs::write(&e.cfg.services_file, r#"{"services":{"geo-api":{"port":22996,"strategy":"s1"},"other":{"port":22997,"strategy":"s2"}}}"#).unwrap();
        let challenge = json!({"x402Version": 2, "extensions": {"sign-in-with-x": {"info": {"domain": "x402scan.com", "uri": "https://x402scan.com", "version": "1", "chainId": "eip155:8453", "type": "eip191", "nonce": "n1", "issuedAt": "2026-12-15T00:00:00Z"}}}});
        net.1.borrow_mut().push((402, challenge.to_string()));
        net.1.borrow_mut().push((200, json!({"success": true, "registered": 1, "total": 1, "failed": 0}).to_string()));
        let j = e.act(Action::PublishListing { platform: "x402".into(), title: "IP geolocation".into(), body: "Country and city for an IP.".into(), price_usd: Some(0.01) });
        e.builtin(&net);
        assert!(matches!(e.rec(&j).state, JobState::Done(ref s) if s.contains("registered 1 of 1")), "{:?}", e.rec(&j));
        let f: Value = serde_json::from_slice(&std::fs::read(&e.cfg.services_file).unwrap()).unwrap();
        assert_eq!(f["services"]["geo-api"]["price_usd"], 0.01);
        assert_eq!(f["services"]["geo-api"]["title"], "IP geolocation");
        assert!(f["services"]["other"].get("price_usd").is_none(), "another strategy's route is untouched");
        let calls = net.0.borrow();
        assert_eq!(calls[0].0, "https://www.x402scan.com/api/x402/registry/register-origin");
        assert_eq!(serde_json::from_str::<Value>(&calls[0].2).unwrap()["origin"], "https://skynet.example.ts.net");
        // the signed retry: the listing key signed the SIWE message (never the payout wallet)
        use base64::Engine;
        let hdr = &calls[1].1.iter().find(|(k, _)| k == "SIGN-IN-WITH-X").unwrap().1;
        let p: Value = serde_json::from_slice(&base64::engine::general_purpose::STANDARD.decode(hdr).unwrap()).unwrap();
        let key = crate::effectors::ListingKey::load_or_create(&e.home.join("listing.key")).unwrap();
        assert_eq!(p["address"], key.address());
        assert_ne!(p["address"].as_str().unwrap().to_ascii_lowercase(), "0x5f2daba9ea8b95d86195412a24f3ab0168791696");
        assert_eq!(p["nonce"], "n1");
        let msg = crate::effectors::siwe_message(&p, &key.address());
        assert_eq!(p["signature"], key.sign_personal(msg.as_bytes()).unwrap(), "RFC 6979: deterministic");
    }

    #[test]
    fn listing_effector_refuses_zero_prices_payment_demands_and_foreign_routes() {
        let (mut e, net) = builtin_env();
        std::fs::write(&e.cfg.services_file, r#"{"services":{"geo-api":{"port":22996,"strategy":"s1"},"other":{"port":22997,"strategy":"s2"}}}"#).unwrap();
        // zero price: the policy refuses it before any tool
        let zero = Action::PublishListing { platform: "x402".into(), title: "t".into(), body: "b".into(), price_usd: Some(0.0) };
        assert!(take_action(&e.home, &e.policy, &mut e.ledger, &mut e.log, &mut e.contacts, &mut e.coord, Some("s1"), zero.clone(), "t", 0.5).unwrap().is_err());
        // and the tool refuses it on its own
        let b = crate::effectors::Builtins { home: &e.home, cfg: &e.cfg, net: &net };
        assert!(b.run("x402-listing", &json!({"job": "j", "strategy": "s1", "action": zero})).unwrap_err().contains("above zero"));
        assert!(b.run("x402-price", &json!({"job": "j", "strategy": "s1", "action": Action::SetPrice { platform: "x402".into(), item: "geo-api".into(), price_usd: 0.0 }})).is_err());
        // another strategy's route
        let err = b.run("x402-price", &json!({"job": "j", "strategy": "s1", "action": Action::SetPrice { platform: "x402".into(), item: "other".into(), price_usd: 0.02 }})).unwrap_err();
        assert!(err.contains("no exposed route"), "{err}");
        assert!(b.run("x402-price", &json!({"job": "j", "strategy": "s1", "action": Action::SetPrice { platform: "x402".into(), item: "geo-api".into(), price_usd: 0.02 }})).is_ok());
        // a directory that asks for money instead of a sign-in is never paid
        net.1.borrow_mut().push((402, json!({"x402Version": 2, "accepts": [{"scheme": "exact", "amount": "1000000"}]}).to_string()));
        let j = e.act(Action::PublishListing { platform: "x402".into(), title: "t".into(), body: "b".into(), price_usd: Some(0.01) });
        e.builtin(&net);
        assert_eq!(e.rec(&j).code.as_deref(), Some("effector_failed"));
        assert!(matches!(e.rec(&j).state, JobState::Failed(ref s) if s.contains("not paid")), "{:?}", e.rec(&j));
        assert_eq!(net.0.borrow().len(), 1, "no second request after a payment demand");
    }

    #[test]
    fn queued_jobs_go_out_in_the_nodes_order_with_a_router_priority() {
        let mut e = env(0.0, &[]);
        e.cfg.max_running = 1;
        e.cfg.max_dispatch_per_tick = 1;
        let mk = |e: &mut Env, s: &str, d: &str| {
            take_action(&e.home, &e.policy, &mut e.ledger, &mut e.log, &mut e.contacts, &mut e.coord, Some(s), Action::LocalWork { description: d.into() }, "t", 0.5).unwrap().unwrap()
        };
        let cold = mk(&mut e, "st-cold", "cold first in time");
        let hot = mk(&mut e, "st-hot", "hot later");
        let mut ex = Executor::with(&e.home, &e.cfg, &e.policy, Box::new(e.router.clone()), Box::new(e.tools.clone()));
        ex.priority = [("st-hot".to_string(), 0), ("st-cold".to_string(), 1)].into_iter().collect();
        ex.run(&mut e.ledger, &mut e.log, &mut e.contacts, &mut e.coord).unwrap();
        assert!(e.rec(&hot).router_job.is_some(), "the hotter market's job went out first");
        assert_eq!(e.rec(&cold).state, JobState::Queued);
        let sent = e.router.0.borrow().submitted[0].clone();
        assert_eq!(sent["priority"], json!(3));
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
