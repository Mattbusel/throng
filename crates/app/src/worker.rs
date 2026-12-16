//! `throng worker`: join a coordinator (usually `throng-router` on an
//! OpenWrt router) and run the tasks it assigns.
//!
//! The worker dials out (so it works behind NAT), authenticates with its
//! own key pair over Noise, and runs each task in a fresh clone: an agent
//! task is a verified `throng -p` session, a check task applies patches and
//! runs the engine's check. Results are signed with the worker's key. The
//! worker holds no API key: its sessions' model calls go to a loopback shim
//! that forwards them over the encrypted link to the coordinator, which
//! checks budgets and pays.
//!
//! `throng remote` uses the same link with the submit role to send jobs to
//! a coordinator from anywhere and read their results.

use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use throng_swarmnet::code::Invite;
use throng_swarmnet::minihttp;
use throng_swarmnet::proto::{CheckUnit, JobSpec, Msg, RepoRef, TaskKind, TaskResult, TaskSpec};
use throng_swarmnet::secure::{self, Preamble};
use throng_swarmnet::signed::Signed;
use throng_swarmnet::{b64, hash_hex, key32, Identity, LinkWriter};

pub struct WorkerArgs {
    pub join: Option<String>,
    pub name: Option<String>,
    pub slots: Option<u32>,
    pub state: Option<PathBuf>,
    pub discover: bool,
    pub relay: Option<String>,
    pub relay_key: Option<String>,
}

/// What a node remembers about its coordinator.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Joined {
    coordinator: String,
    addrs: Vec<String>,
    key: String,
    #[serde(default)]
    sign_pub: String,
    #[serde(default)]
    relay: Option<(String, String)>,
    enrollment: Option<Signed>,
    #[serde(default)]
    roles: Vec<String>,
}

fn state_dir(arg: &Option<PathBuf>) -> PathBuf {
    if let Some(p) = arg {
        return p.clone();
    }
    throng_harness::session::config::user_config_path().parent().map(|p| p.join("node")).unwrap_or_else(|| PathBuf::from(".throng-node"))
}

fn load_joined(dir: &Path, file: &str) -> Option<Joined> {
    std::fs::read(dir.join(file)).ok().and_then(|b| serde_json::from_slice(&b).ok())
}

fn save_joined(dir: &Path, file: &str, j: &Joined) -> std::io::Result<()> {
    throng_swarmnet::write_private(&dir.join(file), serde_json::to_string_pretty(j).unwrap_or_default().as_bytes())
}

fn hostname() -> String {
    std::env::var("HOSTNAME")
        .ok()
        .or_else(|| std::fs::read_to_string("/etc/hostname").ok())
        .or_else(|| std::env::var("COMPUTERNAME").ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "worker".into())
}

/// Dial the coordinator: its addresses, then mDNS, then the relay.
fn connect(id: &Identity, j: &Joined, discover: bool) -> anyhow::Result<throng_swarmnet::Link> {
    let key = key32(&j.key).ok_or_else(|| anyhow::anyhow!("bad coordinator key"))?;
    let mut errs = vec![];
    let mut addrs = j.addrs.clone();
    if discover {
        if let Ok(found) = throng_swarmnet::mdns::browse(throng_swarmnet::mdns::SERVICE, Duration::from_secs(2)) {
            for f in found.iter().filter(|f| f.txt_value("k") == Some(j.key.as_str())) {
                addrs.insert(0, f.socket());
            }
        }
    }
    for a in &addrs {
        match secure::dial(a, &Preamble::Direct, id, Some(key), Duration::from_secs(8)) {
            Ok(l) => return Ok(l),
            Err(e) => errs.push(format!("{a}: {e}")),
        }
    }
    if let Some((ra, _rk)) = &j.relay {
        // The relay only splices bytes; the Noise session is with the coordinator.
        match secure::dial(ra, &Preamble::Relay(key), id, Some(key), Duration::from_secs(15)) {
            Ok(l) => return Ok(l),
            Err(e) => errs.push(format!("relay {ra}: {e}")),
        }
    }
    anyhow::bail!("cannot reach {}: {}", j.coordinator, errs.join("; "))
}

/// Enroll with an invite (first run) and return the saved record.
fn enroll(id: &Identity, dir: &Path, file: &str, code: &str, name: &str, discover: bool, relay: Option<(String, String)>) -> anyhow::Result<Joined> {
    let inv = Invite::decode(code).map_err(|e| anyhow::anyhow!(e))?;
    let mut j = Joined { coordinator: inv.n.clone(), addrs: inv.a.clone(), key: inv.k.clone(), relay: relay.or(inv.r.clone()), ..Default::default() };
    let link = connect(id, &j, discover)?;
    let mut r = link.reader;
    r.set_timeout(Some(Duration::from_secs(20)))?;
    link.writer.send(&Msg::Join { invite: inv.s, name: name.into(), sign_pub: b64(&id.sign_pub()) })?;
    match r.recv::<Msg>()? {
        Msg::Enrolled { record } => {
            let e: throng_swarmnet::proto::Enrollment = record.open(None).map_err(|e| anyhow::anyhow!(e))?;
            j.sign_pub = e.coordinator_sign_pub.clone();
            j.roles = e.roles.clone();
            j.enrollment = Some(record);
            save_joined(dir, file, &j)?;
            eprintln!("throng: enrolled at {} as {} ({})", j.coordinator, e.name, e.roles.join(", "));
            Ok(j)
        }
        Msg::Denied { reason } => anyhow::bail!("join refused: {reason}"),
        m => anyhow::bail!("unexpected reply to join: {m:?}"),
    }
}

/// Open an authenticated link: Hello, then Welcome. Returns (link, coordinator signing key).
fn hello(id: &Identity, j: &Joined, discover: bool, name: &str, caps: throng_swarmnet::caps::Caps) -> anyhow::Result<(throng_swarmnet::Link, [u8; 32])> {
    let link = connect(id, j, discover)?;
    link.writer.send(&Msg::Hello { name: name.into(), sign_pub: b64(&id.sign_pub()), caps })?;
    let mut link = link;
    link.reader.set_timeout(Some(Duration::from_secs(20)))?;
    match link.reader.recv::<Msg>()? {
        Msg::Welcome { sign_pub, roles, coordinator } => {
            let k = key32(&sign_pub).ok_or_else(|| anyhow::anyhow!("bad coordinator signing key"))?;
            if !j.sign_pub.is_empty() && j.sign_pub != sign_pub {
                anyhow::bail!("coordinator signing key changed");
            }
            eprintln!("throng: linked to {coordinator} ({})", roles.join(", "));
            Ok((link, k))
        }
        Msg::Denied { reason } => anyhow::bail!("denied: {reason}"),
        m => anyhow::bail!("unexpected reply to hello: {m:?}"),
    }
}

struct Shared {
    id: Identity,
    name: String,
    writer: Mutex<Option<LinkWriter>>,
    pending: Mutex<HashMap<u64, mpsc::Sender<Msg>>>,
    tokens: Mutex<HashMap<String, String>>,
    children: Mutex<HashMap<String, Arc<Mutex<Option<Child>>>>>,
    busy: AtomicU32,
    next: AtomicU32,
    /// Tasks running here, or finished with a result not yet delivered: the
    /// coordinator resumes them after a reconnect.
    running: Mutex<HashSet<String>>,
    /// Results finished while the link was down, sent after reconnecting.
    outbox: Mutex<Vec<(String, Msg)>>,
    shim_port: u16,
    slots: u32,
    data: PathBuf,
    exe: PathBuf,
}

impl Shared {
    fn send(&self, m: &Msg) -> bool {
        self.writer.lock().unwrap().as_ref().map(|w| w.send(m).is_ok()).unwrap_or(false)
    }

    /// A task's result: sent now, or kept until the link is back.
    fn deliver(&self, task_id: &str, m: Msg) {
        if self.send(&m) {
            self.running.lock().unwrap().remove(task_id);
        } else {
            self.outbox.lock().unwrap().push((task_id.to_string(), m));
        }
    }

    /// Results kept while the link was down.
    fn flush(&self) {
        let kept: Vec<(String, Msg)> = std::mem::take(&mut *self.outbox.lock().unwrap());
        for (t, m) in kept {
            self.deliver(&t, m);
        }
    }

    fn caps(&self) -> throng_swarmnet::caps::Caps {
        let mut c = throng_swarmnet::caps::probe("worker", self.slots, self.busy.load(Ordering::Relaxed), env!("CARGO_PKG_VERSION"));
        let mut r: Vec<String> = self.running.lock().unwrap().iter().cloned().collect();
        r.sort();
        c.running = Some(r);
        c
    }
}

/// How long one task may run: the coordinator's `timeout_s` (at least a
/// minute); 0 means no limit.
pub fn task_timeout(timeout_s: u64) -> Duration {
    if timeout_s == 0 {
        Duration::from_secs(10 * 365 * 86_400)
    } else {
        Duration::from_secs(timeout_s.max(60))
    }
}

pub fn run(a: WorkerArgs) -> anyhow::Result<i32> {
    let dir = state_dir(&a.state);
    std::fs::create_dir_all(&dir)?;
    let id = Identity::load_or_create(&dir.join("identity.json"))?;
    let name = a.name.clone().unwrap_or_else(hostname);
    let relay = a.relay.clone().map(|r| (r, a.relay_key.clone().unwrap_or_default()));
    let mut j = match (&a.join, load_joined(&dir, "worker.json")) {
        (Some(code), _) => enroll(&id, &dir, "worker.json", code, &name, a.discover, relay.clone())?,
        (None, Some(j)) => j,
        (None, None) => anyhow::bail!("not enrolled: run `throng worker --join <invite>` (from `throng-router invite NAME` on the coordinator)"),
    };
    if relay.is_some() {
        j.relay = relay;
    }
    let slots = a.slots.unwrap_or_else(|| (std::thread::available_parallelism().map(|n| n.get() as u32).unwrap_or(2) / 4).clamp(1, 4));
    let data = throng_engine::default_data_dir().join("worker-tasks");
    std::fs::create_dir_all(&data)?;
    let shim = std::net::TcpListener::bind("127.0.0.1:0")?;
    let sh = Arc::new(Shared {
        id,
        name: name.clone(),
        writer: Mutex::new(None),
        pending: Mutex::new(HashMap::new()),
        tokens: Mutex::new(HashMap::new()),
        children: Mutex::new(HashMap::new()),
        busy: AtomicU32::new(0),
        next: AtomicU32::new(1),
        running: Mutex::new(HashSet::new()),
        outbox: Mutex::new(vec![]),
        shim_port: shim.local_addr()?.port(),
        slots,
        data,
        exe: std::env::current_exe()?,
    });
    {
        let sh = sh.clone();
        std::thread::spawn(move || shim_loop(sh, shim));
    }
    let mut seen: HashSet<String> = HashSet::new();
    let mut backoff = 2u64;
    loop {
        let caps = sh.caps();
        let (link, coord_sign) = match hello(&sh.id, &j, a.discover, &name, caps) {
            Ok(x) => x,
            Err(e) => {
                let msg = format!("{e:#}");
                eprintln!("throng: {msg}");
                if msg.contains("denied") {
                    return Ok(4);
                }
                std::thread::sleep(Duration::from_secs(backoff));
                backoff = (backoff * 2).min(60);
                continue;
            }
        };
        if j.sign_pub.is_empty() {
            j.sign_pub = b64(&coord_sign);
            let _ = save_joined(&dir, "worker.json", &j);
        }
        backoff = 2;
        *sh.writer.lock().unwrap() = Some(link.writer.clone());
        // the coordinator resumed what we still run (from the hello); now the results kept meanwhile
        sh.flush();
        let mut reader = link.reader;
        reader.set_timeout(Some(Duration::from_secs(45)))?;
        let alive = Arc::new(std::sync::atomic::AtomicBool::new(true));
        {
            let (sh, alive) = (sh.clone(), alive.clone());
            std::thread::spawn(move || {
                while alive.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_secs(15));
                    let caps = sh.caps();
                    if !sh.send(&Msg::Caps { caps }) {
                        break;
                    }
                }
            });
        }
        let end = loop {
            let m = match reader.recv::<Msg>() {
                Ok(m) => m,
                Err(e) => break format!("link: {e}"),
            };
            match m {
                Msg::Ping { seq, ts } => {
                    sh.send(&Msg::Pong { seq, ts });
                }
                Msg::Task { task } => {
                    let spec: TaskSpec = match task.open(Some(&coord_sign)) {
                        Ok(s) => s,
                        Err(e) => {
                            eprintln!("throng: refused a task: {e}");
                            continue;
                        }
                    };
                    let refuse = |why: &str| {
                        let r = TaskResult {
                            task_id: spec.task_id.clone(),
                            job_id: spec.job_id.clone(),
                            task_hash: task.body_hash(),
                            node: sh.name.clone(),
                            ok: false,
                            error: Some(why.into()),
                            diff_hash: hash_hex(b""),
                            ..Default::default()
                        };
                        sh.send(&Msg::Result { result: Signed::seal(&sh.id, &r) });
                    };
                    if spec.to != b64(&sh.id.noise_pub()) {
                        refuse("task addressed to another node");
                        continue;
                    }
                    // No absolute expiry check: routers often boot with a
                    // wrong clock. Replay is stopped by the Noise transport,
                    // the recipient key in the task and this per-node set.
                    if !seen.insert(spec.task_id.clone()) {
                        refuse("task replayed");
                        continue;
                    }
                    if sh.busy.load(Ordering::Relaxed) >= sh.slots {
                        refuse("no free slot");
                        continue;
                    }
                    sh.busy.fetch_add(1, Ordering::Relaxed);
                    sh.running.lock().unwrap().insert(spec.task_id.clone());
                    let sh2 = sh.clone();
                    let hash = task.body_hash();
                    std::thread::spawn(move || {
                        let r = run_task(&sh2, &spec, &hash);
                        sh2.busy.fetch_sub(1, Ordering::Relaxed);
                        eprintln!("throng: task {} done: ok {} verified {:?} {}", r.task_id, r.ok, r.verified, r.summary.lines().last().unwrap_or(""));
                        sh2.deliver(&r.task_id, Msg::Result { result: Signed::seal(&sh2.id, &r) });
                    });
                }
                Msg::Cancel { task_id } => {
                    if let Some(c) = sh.children.lock().unwrap().get(&task_id) {
                        if let Some(ch) = c.lock().unwrap().as_mut() {
                            let _ = ch.kill();
                        }
                    }
                }
                Msg::ModelResp { id, status, content_type, body } => {
                    if let Some(tx) = sh.pending.lock().unwrap().remove(&id) {
                        let _ = tx.send(Msg::ModelResp { id, status, content_type, body });
                    }
                }
                Msg::Denied { reason } => {
                    eprintln!("throng: coordinator denied this node: {reason}");
                    return Ok(4);
                }
                Msg::Error { reason } => eprintln!("throng: coordinator: {reason}"),
                _ => {}
            }
        };
        alive.store(false, Ordering::Relaxed);
        *sh.writer.lock().unwrap() = None;
        // model calls in flight on the dead link are sent again after reconnecting
        sh.pending.lock().unwrap().clear();
        eprintln!("throng: {end}; reconnecting");
        std::thread::sleep(Duration::from_secs(2));
    }
}

/// The loopback model endpoint agent sessions on this worker talk to.
fn shim_loop(sh: Arc<Shared>, l: std::net::TcpListener) {
    for s in l.incoming() {
        let Ok(mut s) = s else { continue };
        let sh = sh.clone();
        std::thread::spawn(move || {
            let _ = s.set_read_timeout(Some(Duration::from_secs(60)));
            let Ok(req) = minihttp::read_request(&mut s, 32 << 20) else { return };
            let tok = req.header("x-api-key").or_else(|| req.header("x-goog-api-key")).map(String::from).or_else(|| req.bearer().map(String::from)).unwrap_or_default();
            let task_id = sh.tokens.lock().unwrap().get(&tok).cloned();
            let Some(task_id) = task_id else {
                let _ = minihttp::write_response(&mut s, 401, "application/json", br#"{"type":"error","error":{"type":"authentication_error","message":"unknown task token"}}"#);
                return;
            };
            let (api, path) = if req.path.starts_with("/v1beta/") {
                // Gemini puts the model and the streaming flag in the path.
                ("gemini", req.path.clone())
            } else if req.path.starts_with("/v1/messages") {
                ("anthropic", req.path.split('?').next().unwrap_or("").to_string())
            } else {
                ("openai", req.path.split('?').next().unwrap_or("").to_string())
            };
            let id = sh.next.fetch_add(1, Ordering::Relaxed) as u64;
            let (tx, rx) = mpsc::channel();
            sh.pending.lock().unwrap().insert(id, tx);
            let m = Msg::ModelReq {
                id,
                task_id,
                api: api.into(),
                path,
                body: String::from_utf8_lossy(&req.body).into_owned(),
                version: req.header("anthropic-version").map(String::from),
                beta: req.header("anthropic-beta").map(String::from),
            };
            // No time limit: a slow shared model can take long. A call cut by a
            // dropped link is sent again once the link is back, for as long as
            // its task runs.
            let mut rx = rx;
            loop {
                if !sh.tokens.lock().unwrap().contains_key(&tok) {
                    sh.pending.lock().unwrap().remove(&id);
                    let _ = minihttp::write_response(&mut s, 503, "application/json", br#"{"type":"error","error":{"type":"api_error","message":"task ended"}}"#);
                    return;
                }
                if !sh.send(&m) {
                    std::thread::sleep(Duration::from_secs(2));
                    continue;
                }
                match rx.recv() {
                    Ok(Msg::ModelResp { status, content_type, body, .. }) => {
                        let _ = minihttp::write_response(&mut s, status, &content_type, body.as_bytes());
                        return;
                    }
                    _ => {
                        // the link dropped: wait for it with a fresh channel
                        let (tx, rx2) = mpsc::channel();
                        sh.pending.lock().unwrap().insert(id, tx);
                        rx = rx2;
                    }
                }
            }
        });
    }
}

fn git(dir: &Path, args: &[&str]) -> anyhow::Result<String> {
    let o = Command::new("git").arg("-C").arg(dir).args(args).stdin(Stdio::null()).output()?;
    if !o.status.success() {
        anyhow::bail!("git {}: {}", args.join(" "), String::from_utf8_lossy(&o.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&o.stdout).into_owned())
}

fn checkout(dir: &Path, repo: &RepoRef) -> anyhow::Result<(PathBuf, String)> {
    let r = dir.join("repo");
    let o = Command::new("git").args(["clone", "--quiet", "--", &repo.url]).arg(&r).stdin(Stdio::null()).output()?;
    if !o.status.success() {
        anyhow::bail!("clone {}: {}", repo.url, String::from_utf8_lossy(&o.stderr).trim());
    }
    if !repo.rev.is_empty() {
        git(&r, &["checkout", "--quiet", &repo.rev])?;
    }
    let _ = git(&r, &["config", "user.email", "worker@throng.local"]);
    let _ = git(&r, &["config", "user.name", "throng worker"]);
    let base = git(&r, &["rev-parse", "HEAD"])?.trim().to_string();
    Ok((r, base))
}

/// Everything changed against base, new files included.
fn diff_against(repo: &Path, base: &str) -> anyhow::Result<String> {
    git(repo, &["add", "-A", "--", ".", ":(exclude).throng"])?;
    git(repo, &["diff", "--cached", "--no-color", "--no-ext-diff", base])
}

fn run_child(sh: &Shared, task_id: &str, mut cmd: Command, timeout: Duration) -> anyhow::Result<(i32, String, String)> {
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn()?;
    let out = child.stdout.take();
    let err = child.stderr.take();
    let slot = Arc::new(Mutex::new(Some(child)));
    sh.children.lock().unwrap().insert(task_id.to_string(), slot.clone());
    let to = std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(o) = out {
            for l in std::io::BufReader::new(o).lines().map_while(Result::ok) {
                s.push_str(&l);
                s.push('\n');
            }
        }
        s
    });
    let te = std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(e) = err {
            for l in std::io::BufReader::new(e).lines().map_while(Result::ok) {
                s.push_str(&l);
                s.push('\n');
                if s.len() > 64 * 1024 {
                    s.drain(..32 * 1024);
                }
            }
        }
        s
    });
    let start = Instant::now();
    let code = loop {
        let st = slot.lock().unwrap().as_mut().map(|c| c.try_wait());
        match st {
            Some(Ok(Some(s))) => break s.code().unwrap_or(-1),
            Some(Ok(None)) => {}
            _ => break -1,
        }
        if start.elapsed() > timeout {
            if let Some(c) = slot.lock().unwrap().as_mut() {
                let _ = c.kill();
            }
        }
        std::thread::sleep(Duration::from_millis(200));
    };
    sh.children.lock().unwrap().remove(task_id);
    Ok((code, to.join().unwrap_or_default(), te.join().unwrap_or_default()))
}

fn run_task(sh: &Shared, spec: &TaskSpec, hash: &str) -> TaskResult {
    let start = Instant::now();
    let mut r = TaskResult { task_id: spec.task_id.clone(), job_id: spec.job_id.clone(), task_hash: hash.into(), node: sh.name.clone(), ..Default::default() };
    let dir = sh.data.join(&spec.task_id);
    let res = (|| -> anyhow::Result<()> {
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir)?;
        let (repo, mut base) = checkout(&dir, &spec.repo)?;
        r.base = base.clone();
        let timeout = task_timeout(spec.timeout_s);
        match &spec.kind {
            TaskKind::Agent { prompt, model, budget_usd, base_patches } => {
                // Build on the job's accepted subtasks: each is committed, so
                // the session's diff holds only its own change. One that no
                // longer applies is left out.
                for (i, p) in base_patches.iter().enumerate() {
                    let f = dir.join(format!("base{i}.diff"));
                    std::fs::write(&f, p)?;
                    let ok = git(&repo, &["apply", "--3way", "--whitespace=nowarn", f.to_str().unwrap_or("")]).is_ok()
                        && git(&repo, &["add", "-A"]).is_ok()
                        && git(&repo, &["-c", "commit.gpgsign=false", "commit", "--quiet", "--no-verify", "--allow-empty", "-m", "throng: accepted part"]).is_ok();
                    if !ok {
                        let _ = git(&repo, &["reset", "--hard", "--quiet"]);
                        let _ = git(&repo, &["clean", "-fdq"]);
                        eprintln!("throng: task {}: accepted part {} does not apply; working without it", spec.task_id, i + 1);
                    }
                }
                if !base_patches.is_empty() {
                    base = git(&repo, &["rev-parse", "HEAD"])?.trim().to_string();
                }
                let token = format!("tt-{}", throng_swarmnet::random_id());
                sh.tokens.lock().unwrap().insert(token.clone(), spec.task_id.clone());
                // A private config: model calls go to the loopback shim.
                let cfg = dir.join("config.toml");
                // Every role uses the task's model: the coordinator's gateway
                // refuses models that are not on its ladder. No step cap: a
                // session works until its change passes or it gives up (the
                // coordinator's liveness view shows a session that only burns
                // tokens).
                let roles = format!("[models]\nlead = \"{model}\"\nworker = \"{model}\"\nplanner = \"{model}\"\nreviewer = \"{model}\"\nrouting = \"fixed\"\n\n[session]\nmax_steps = 1000000\nworker_steps = 1000000\nfix_rounds = 1000\n\n");
                std::fs::write(&cfg, roles + &format!("[providers.anthropic]\nbase_url = \"http://127.0.0.1:{}\"\napi_key_env = \"THRONG_TASK_TOKEN\"\n\n[providers.openai]\nbase_url = \"http://127.0.0.1:{}/v1\"\napi_key_env = \"THRONG_TASK_TOKEN\"\n\n[providers.gemini]\nbase_url = \"http://127.0.0.1:{}/v1beta\"\napi_key_env = \"THRONG_TASK_TOKEN\"\n", sh.shim_port, sh.shim_port, sh.shim_port))?;
                let mut cmd = Command::new(&sh.exe);
                cmd.arg("-p").arg(prompt).arg("--json").arg("--mode").arg("verified").arg("--model").arg(model).arg("--budget").arg(format!("{budget_usd:.4}")).arg("--yes").arg("--repo").arg(&repo);
                for k in ["ANTHROPIC_API_KEY", "OPENAI_API_KEY", "GEMINI_API_KEY", "OPENROUTER_API_KEY", "CLAUDE_CODE_OAUTH_TOKEN", "ANTHROPIC_AUTH_TOKEN"] {
                    cmd.env_remove(k);
                }
                cmd.env_remove("GOOGLE_API_KEY");
                cmd.env("THRONG_CONFIG", &cfg).env("THRONG_TASK_TOKEN", &token).env("THRONG_NO_SETUP", "1");
                // A model call waits as long as the shared model needs and a
                // transient failure (a busy or waking model server, a dropped
                // link) is retried for as long as the task runs: only a real
                // refusal or a bad request ends the session.
                cmd.env("THRONG_MODEL_TIMEOUT_S", "0").env("THRONG_MODEL_RETRIES", "0");
                // Only the task's provider gets a (task) key, so model
                // detection cannot wander to another provider.
                match model.split('/').next().unwrap_or("") {
                    "gemini" => cmd.env("GEMINI_API_KEY", &token),
                    "openai" => cmd.env("OPENAI_API_KEY", &token),
                    _ => cmd.env("ANTHROPIC_API_KEY", &token),
                };
                let ran = run_child(sh, &spec.task_id, cmd, timeout);
                sh.tokens.lock().unwrap().remove(&token);
                let (code, out, err) = ran?;
                let last = out.lines().rev().find_map(|l| serde_json::from_str::<serde_json::Value>(l).ok().filter(|v| v["type"] == "result"));
                let Some(v) = last else {
                    anyhow::bail!("session gave no result (exit {code}): {}", err.lines().rev().take(3).collect::<Vec<_>>().join(" | "));
                };
                if let Some(e) = v["error"].as_str() {
                    anyhow::bail!("session error: {e}");
                }
                let o = &v["outcome"];
                r.verified = o["verified"].as_bool();
                r.note = o["verify_note"].as_str().unwrap_or("").to_string();
                r.summary = o["check"]["summary"].as_str().unwrap_or("").to_string();
                r.units = o["check"]["units"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|u| CheckUnit {
                        unit: u["unit"].as_str().unwrap_or("").into(),
                        ok: u["ok"].as_bool().unwrap_or(false),
                        passed: u["passed"].as_u64().unwrap_or(0) as u32,
                        failed: u["failed"].as_u64().unwrap_or(0) as u32,
                    })
                    .collect();
                r.cost_usd = o["cost_usd"].as_f64().unwrap_or(0.0);
                if let Some(s) = o["stopped"].as_str() {
                    if r.note.is_empty() {
                        r.note = format!("stopped: {s}");
                    }
                }
                // In verified mode the edits are applied to the clone only
                // when the engine's check passed.
                r.diff = diff_against(&repo, &base)?;
                r.ok = code == 0 || code == 3;
                if !r.ok {
                    r.error = Some(if r.note.is_empty() { format!("session exit {code}") } else { r.note.clone() });
                }
                if r.verified == Some(true) && r.diff.trim().is_empty() {
                    r.verified = None;
                }
            }
            TaskKind::Check { patches } => {
                for (i, p) in patches.iter().enumerate() {
                    let f = dir.join(format!("p{i}.diff"));
                    std::fs::write(&f, p)?;
                    if let Err(e) = git(&repo, &["apply", "--3way", "--whitespace=nowarn", f.to_str().unwrap_or("")]) {
                        r.ok = true;
                        r.verified = Some(false);
                        r.note = format!("patch {} does not apply: {e}", i + 1);
                        return Ok(());
                    }
                }
                let mut cmd = Command::new(&sh.exe);
                cmd.arg("check").arg("--repo").arg(&repo);
                let (code, out, err) = run_child(sh, &spec.task_id, cmd, timeout)?;
                for l in out.lines() {
                    let f: Vec<&str> = l.split_whitespace().collect();
                    if f.len() >= 8 && (f[1] == "ok" || f[1] == "FAIL") && f[2] == "exit" {
                        r.units.push(CheckUnit { unit: f[0].into(), ok: f[1] == "ok", passed: f[4].parse().unwrap_or(0), failed: f[6].parse().unwrap_or(0) });
                    }
                }
                r.summary = out.lines().last().unwrap_or("").to_string();
                if code != 0 && code != 2 {
                    anyhow::bail!("check exit {code}: {}", err.lines().rev().take(3).collect::<Vec<_>>().join(" | "));
                }
                r.ok = true;
                r.verified = Some(code == 0);
                r.note = if code == 0 { "engine check passed on all patches together".into() } else { format!("engine check failed: {}", r.summary) };
                r.diff = diff_against(&repo, &base)?;
            }
        }
        Ok(())
    })();
    if let Err(e) = res {
        r.ok = false;
        r.error = Some(format!("{e:#}"));
    }
    r.diff_hash = hash_hex(r.diff.as_bytes());
    r.duration_ms = start.elapsed().as_millis() as u64;
    let _ = std::fs::remove_dir_all(&dir);
    r
}

// ---- throng remote ----

pub struct RemoteArgs {
    pub join: Option<String>,
    pub state: Option<PathBuf>,
    pub cmd: Vec<String>,
}

pub fn remote(a: RemoteArgs) -> anyhow::Result<i32> {
    let dir = state_dir(&a.state);
    std::fs::create_dir_all(&dir)?;
    let id = Identity::load_or_create(&dir.join("identity.json"))?;
    let name = format!("{}-remote", hostname());
    let j = match (&a.join, load_joined(&dir, "remote.json")) {
        (Some(code), _) => enroll(&id, &dir, "remote.json", code, &name, false, None)?,
        (None, Some(j)) => j,
        (None, None) => anyhow::bail!("not enrolled: throng remote --join <invite with the submit role>"),
    };
    if a.cmd.is_empty() {
        return Ok(0);
    }
    let caps = throng_swarmnet::caps::probe("client", 0, 0, env!("CARGO_PKG_VERSION"));
    let (link, _) = hello(&id, &j, false, &name, caps)?;
    let mut reader = link.reader;
    reader.set_timeout(Some(Duration::from_secs(60)))?;
    let flag = |n: &str| a.cmd.iter().position(|x| x == n).and_then(|i| a.cmd.get(i + 1).cloned());
    let msg = match a.cmd[0].as_str() {
        "submit" => {
            let goal = flag("--goal").ok_or_else(|| anyhow::anyhow!("submit --goal TEXT [--repo URL] [--rev R] [--kind code|research] [--budget USD] [--needs a,b] [--research]"))?;
            let spec = JobSpec {
                kind: flag("--kind").unwrap_or_else(|| "code".into()),
                repo: flag("--repo").map(|u| RepoRef { url: u, rev: flag("--rev").unwrap_or_default() }),
                goal,
                budget_usd: flag("--budget").and_then(|b| b.parse().ok()),
                max_subtasks: flag("--max-subtasks").and_then(|b| b.parse().ok()),
                needs: flag("--needs").map(|n| n.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect()).unwrap_or_default(),
                research: a.cmd.iter().any(|x| x == "--research"),
                origin: None,
                priority: 0,
            };
            Msg::Submit { job: spec }
        }
        w @ ("status" | "jobs" | "nodes" | "net" | "log") => Msg::Query { what: w.into(), id: None },
        w @ ("job" | "patch" | "report" | "cancel" | "revoke") => Msg::Query { what: w.into(), id: a.cmd.get(1).cloned() },
        other => anyhow::bail!("unknown remote command {other} (submit, status, jobs, job ID, patch ID, report ID, cancel ID)"),
    };
    link.writer.send(&msg)?;
    loop {
        match reader.recv::<Msg>()? {
            Msg::Submitted { job_id } => {
                println!("{job_id}");
                return Ok(0);
            }
            Msg::Answer { data } => {
                if a.cmd[0] == "patch" {
                    println!("{}", data["patch"].as_str().unwrap_or(""));
                } else {
                    println!("{}", serde_json::to_string_pretty(&data)?);
                }
                return Ok(if data.get("error").is_some() { 2 } else { 0 });
            }
            Msg::Error { reason } | Msg::Denied { reason } => {
                eprintln!("throng: {reason}");
                return Ok(2);
            }
            Msg::Ping { seq, ts } => {
                let _ = link.writer.send(&Msg::Pong { seq, ts });
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_time_limit_comes_from_the_coordinator_and_zero_means_none() {
        assert!(task_timeout(0) > Duration::from_secs(365 * 86_400));
        assert_eq!(task_timeout(10), Duration::from_secs(60));
        assert_eq!(task_timeout(100_000_000), Duration::from_secs(100_000_000), "no 6-hour cap");
    }
}
