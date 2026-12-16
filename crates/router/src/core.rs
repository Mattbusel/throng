//! Shared coordinator state and the swarm links: accepting members,
//! relaying, and keeping outbound links to peer coordinators.

use crate::config::Config;
use crate::jobs::Jobs;
use crate::netmon::Net;
use crate::nodes::{Limits, NodeDb, NodeRec};
use std::collections::{HashMap, VecDeque};
use std::io;
use std::net::{IpAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use throng_swarmnet::caps::Caps;
use throng_swarmnet::proto::{role, Msg};
use throng_swarmnet::secure::{self, Preamble};
use throng_swarmnet::{b64, now_s, Identity, LinkReader, LinkWriter};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

pub struct Live {
    pub name: String,
    pub roles: Vec<String>,
    pub sign_pub: [u8; 32],
    pub writer: LinkWriter,
    pub caps: Caps,
    pub addr: String,
    pub connected_at: u64,
    pub ping_seq: u32,
    pub link_id: u64,
    /// (seq, sent, rtt ms when answered), last 20 pings.
    pub pings: VecDeque<(u32, Instant, Option<f64>)>,
}

impl Live {
    pub fn has(&self, r: &str) -> bool {
        self.roles.iter().any(|x| x == r)
    }
    /// Median RTT of answered pings, ms.
    pub fn rtt_ms(&self) -> Option<f64> {
        let mut v: Vec<f64> = self.pings.iter().filter_map(|p| p.2).collect();
        if v.is_empty() {
            return None;
        }
        v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        Some(v[v.len() / 2])
    }
    /// Share of pings older than 10 s that were never answered.
    pub fn loss(&self) -> f64 {
        let old: Vec<_> = self.pings.iter().filter(|p| p.1.elapsed() > Duration::from_secs(10)).collect();
        if old.is_empty() {
            return 0.0;
        }
        old.iter().filter(|p| p.2.is_none()).count() as f64 / old.len() as f64
    }
}

/// An outbound link to a peer coordinator.
pub struct Upstream {
    pub writer: LinkWriter,
    pub sign_pub: [u8; 32],
    pub lend: bool,
}

/// Model request forwarded upstream: where its answer goes.
pub struct ModelRoute {
    pub writer: LinkWriter,
    pub id: u64,
}

#[derive(Default, serde::Serialize, serde::Deserialize, Clone)]
pub struct Spend {
    pub day: u64,
    pub today_usd: f64,
    pub total_usd: f64,
    pub calls: u64,
    pub by_node: HashMap<String, f64>,
}

impl Spend {
    pub fn roll(&mut self) {
        let d = now_s() / 86400;
        if d != self.day {
            self.day = d;
            self.today_usd = 0.0;
            self.by_node.clear();
        }
    }
}

pub struct Core {
    pub cfg: Config,
    pub id: Identity,
    pub nodes: Mutex<NodeDb>,
    pub live: Mutex<HashMap<String, Live>>,
    pub jobs: Mutex<Jobs>,
    pub spend: Mutex<Spend>,
    pub net: Mutex<Net>,
    pub limits: Mutex<Limits>,
    pub relay_pending: Mutex<HashMap<String, (TcpStream, Instant)>>,
    pub upstream: Mutex<HashMap<String, Upstream>>,
    pub model_routes: Mutex<HashMap<u64, ModelRoute>>,
    pub counter: AtomicU32,
    /// Worker model calls the gateway is running now.
    pub gateway_calls: AtomicU32,
    pub wake: (Mutex<bool>, Condvar),
    pub started: Instant,
    pub stop: AtomicBool,
    pub log: Mutex<VecDeque<String>>,
    /// Bound (swarm, api) addresses.
    pub bound: Mutex<Option<(std::net::SocketAddr, std::net::SocketAddr)>>,
}

impl Core {
    pub fn new(cfg: Config, id: Identity) -> Arc<Core> {
        crate::llm::set_model_timeout(cfg.model_timeout_s);
        let nodes = NodeDb::open(&cfg.state_dir);
        let spend = std::fs::read(cfg.state_dir.join("spend.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        let jobs = Jobs::load(&cfg.state_dir);
        Arc::new(Core {
            cfg,
            id,
            nodes: Mutex::new(nodes),
            live: Mutex::new(HashMap::new()),
            jobs: Mutex::new(jobs),
            spend: Mutex::new(spend),
            net: Mutex::new(Net::default()),
            limits: Mutex::new(Limits::default()),
            relay_pending: Mutex::new(HashMap::new()),
            upstream: Mutex::new(HashMap::new()),
            model_routes: Mutex::new(HashMap::new()),
            counter: AtomicU32::new(1),
            gateway_calls: AtomicU32::new(0),
            wake: (Mutex::new(false), Condvar::new()),
            started: Instant::now(),
            stop: AtomicBool::new(false),
            log: Mutex::new(VecDeque::new()),
            bound: Mutex::new(None),
        })
    }

    pub fn next_id(&self) -> u64 {
        ((now_s() & 0xffff_ffff) << 20) | (self.counter.fetch_add(1, Ordering::Relaxed) as u64 & 0xfffff)
    }

    pub fn noise_b64(&self) -> String {
        b64(&self.id.noise_pub())
    }
    pub fn sign_b64(&self) -> String {
        b64(&self.id.sign_pub())
    }

    pub fn note(&self, s: impl Into<String>) {
        let s = s.into();
        eprintln!("throng-router: {s}");
        if let Ok(mut l) = self.log.lock() {
            l.push_back(format!("{} {s}", now_s()));
            while l.len() > 300 {
                l.pop_front();
            }
        }
    }

    /// Wake the dispatcher.
    pub fn poke(&self) {
        let (m, c) = &self.wake;
        if let Ok(mut g) = m.lock() {
            *g = true;
            c.notify_all();
        }
    }

    pub fn save_spend(&self) {
        if let Ok(s) = self.spend.lock() {
            let _ = throng_swarmnet::write_private(&self.cfg.state_dir.join("spend.json"), serde_json::to_string(&*s).unwrap_or_default().as_bytes());
        }
    }

    /// Drop the live link of any revoked node.
    pub fn enforce_revocations(&self) {
        let revoked: Vec<String> = {
            let mut db = self.nodes.lock().unwrap();
            db.reload_if_changed();
            self.live.lock().unwrap().keys().filter(|k| db.active(k).is_none()).cloned().collect()
        };
        for k in revoked {
            if let Some(l) = self.live.lock().unwrap().remove(&k) {
                self.note(format!("dropping revoked node {}", l.name));
                let _ = l.writer.send(&Msg::Denied { reason: "revoked".into() });
                l.writer.shutdown();
            }
        }
    }
}

/// Accept swarm connections until stop.
pub fn listen(core: Arc<Core>, l: TcpListener) -> io::Result<()> {
    core.note(format!("swarm listener on {} (Noise XX, key {})", l.local_addr()?, core.noise_b64()));
    for s in l.incoming() {
        if core.stop.load(Ordering::Relaxed) {
            break;
        }
        let Ok(s) = s else { continue };
        let ip = s.peer_addr().map(|a| a.ip()).unwrap_or(IpAddr::from([0, 0, 0, 0]));
        let over = core.live.lock().unwrap().len() >= core.cfg.max_links;
        if over || !core.limits.lock().unwrap().handshake(ip, core.cfg.handshakes_per_minute) {
            drop(s);
            continue;
        }
        let c = core.clone();
        let _ = std::thread::Builder::new().name("link".into()).stack_size(256 * 1024).spawn(move || {
            if let Err(e) = serve_tcp(&c, s) {
                if e.kind() != io::ErrorKind::UnexpectedEof {
                    c.note(format!("link from {ip}: {e}"));
                }
            }
        });
    }
    Ok(())
}

fn serve_tcp(core: &Arc<Core>, mut s: TcpStream) -> io::Result<()> {
    match secure::read_preamble(&mut s)? {
        Preamble::Direct => serve_noise(core, s),
        Preamble::Relay(target) => relay_request(core, s, target),
        Preamble::Accept(session) => relay_accept(core, s, &session),
    }
}

/// Handshake as responder, authenticate, then run the link.
pub fn serve_noise(core: &Arc<Core>, s: TcpStream) -> io::Result<()> {
    let addr = s.peer_addr().map(|a| a.to_string()).unwrap_or_default();
    let link = secure::accept(s, &core.id)?;
    let key = b64(&link.remote);
    let mut reader = link.reader;
    let writer = link.writer;
    reader.max_message = 16 << 20;
    reader.set_timeout(Some(Duration::from_secs(20)))?;
    // Joining or hello, at most two messages before the node is known.
    let mut rec: Option<NodeRec> = None;
    let link_id = core.next_id();
    for _ in 0..2 {
        match reader.recv::<Msg>()? {
            Msg::Join { invite, name: _, sign_pub } => {
                let r = core.nodes.lock().unwrap().redeem(&invite, &key, &sign_pub, &core.id, &core.cfg.name);
                match r {
                    Ok(r) => {
                        core.note(format!("enrolled {} ({}) roles {}", r.name, &key[..12], r.roles.join(",")));
                        writer.send(&Msg::Enrolled { record: r.enrollment.clone() })?;
                    }
                    Err(e) => {
                        core.note(format!("join refused from {addr}: {e}"));
                        let _ = writer.send(&Msg::Denied { reason: e });
                        return Ok(());
                    }
                }
            }
            Msg::Hello { name: _, sign_pub, caps } => {
                let r = {
                    let mut db = core.nodes.lock().unwrap();
                    db.reload_if_changed();
                    db.active(&key).cloned()
                };
                let Some(r) = r.filter(|r| r.sign_pub == sign_pub) else {
                    core.note(format!("refused unknown or revoked key {} from {addr}", &key[..12]));
                    let _ = writer.send(&Msg::Denied { reason: "not enrolled".into() });
                    return Ok(());
                };
                writer.send(&Msg::Welcome { coordinator: core.cfg.name.clone(), sign_pub: core.sign_b64(), roles: r.roles.clone() })?;
                rec = Some(r);
                let live = Live {
                    name: rec.as_ref().unwrap().name.clone(),
                    roles: rec.as_ref().unwrap().roles.clone(),
                    sign_pub: throng_swarmnet::key32(&sign_pub).unwrap_or([0; 32]),
                    writer: writer.clone(),
                    caps,
                    addr: addr.clone(),
                    connected_at: now_s(),
                    ping_seq: 0,
                    link_id,
                    pings: VecDeque::new(),
                };
                if let Some(old) = core.live.lock().unwrap().insert(key.clone(), live) {
                    old.writer.shutdown();
                }
                break;
            }
            _ => {
                let _ = writer.send(&Msg::Denied { reason: "expected join or hello".into() });
                return Ok(());
            }
        }
    }
    let Some(rec) = rec else { return Ok(()) };
    core.note(format!("{} connected from {addr}", rec.name));
    let running = core.live.lock().unwrap().get(&key).and_then(|l| l.caps.running.clone());
    crate::jobs::reattach(core, &key, running.as_deref());
    core.poke();
    reader.set_timeout(Some(Duration::from_secs(45)))?;
    let r = run_member_link(core, &key, &rec, &mut reader, &writer);
    // Only remove our own entry (a reconnect may have replaced it).
    let removed = {
        let mut live = core.live.lock().unwrap();
        live.get(&key).map(|l| l.link_id == link_id).unwrap_or(false) && live.remove(&key).is_some()
    };
    if removed {
        crate::jobs::on_disconnect(core, &key);
    }
    core.note(format!("{} disconnected", rec.name));
    r
}

fn run_member_link(core: &Arc<Core>, key: &str, rec: &NodeRec, reader: &mut LinkReader, writer: &LinkWriter) -> io::Result<()> {
    loop {
        let m: Msg = reader.recv()?;
        if core.nodes.lock().unwrap().active(key).is_none() {
            let _ = writer.send(&Msg::Denied { reason: "revoked".into() });
            return Ok(());
        }
        match m {
            Msg::Ping { seq, ts } => writer.send(&Msg::Pong { seq, ts })?,
            Msg::Pong { seq, .. } => {
                if let Some(l) = core.live.lock().unwrap().get_mut(key) {
                    if let Some(p) = l.pings.iter_mut().find(|p| p.0 == seq) {
                        p.2 = Some(p.1.elapsed().as_secs_f64() * 1000.0);
                    }
                }
            }
            Msg::Caps { caps } => {
                let running = caps.running.clone();
                if let Some(l) = core.live.lock().unwrap().get_mut(key) {
                    l.caps = caps;
                }
                crate::jobs::reattach(core, key, running.as_deref());
                core.poke();
            }
            Msg::Result { result } => {
                if rec.has(role::RUN) || rec.has(role::FEDERATE) {
                    crate::jobs::on_result(core, key, result);
                } else {
                    writer.send(&Msg::Error { reason: "role run or federate required".into() })?;
                }
            }
            Msg::Progress { task_id, note } => crate::jobs::on_progress(core, key, &task_id, &note),
            Msg::ModelReq { id, task_id, api, path, body, version, beta } => {
                let c = core.clone();
                let w = writer.clone();
                let k = key.to_string();
                let _ = std::thread::Builder::new().stack_size(256 * 1024).spawn(move || crate::gateway::serve(&c, &k, w, id, task_id, api, path, body, version, beta));
            }
            Msg::Submit { job } => {
                if !rec.has(role::SUBMIT) {
                    core.note(format!("{}: submit refused (no submit role)", rec.name));
                    writer.send(&Msg::Error { reason: "role submit required".into() })?;
                    continue;
                }
                if !core.limits.lock().unwrap().submit(key, core.cfg.node_submits_per_hour) {
                    writer.send(&Msg::Error { reason: "submit rate limit".into() })?;
                    continue;
                }
                match crate::jobs::submit(core, job, &rec.name) {
                    Ok(id) => writer.send(&Msg::Submitted { job_id: id })?,
                    Err(e) => writer.send(&Msg::Error { reason: e })?,
                }
            }
            Msg::Query { what, id } => {
                if !(rec.has(role::SUBMIT) || rec.has(role::ADMIN)) {
                    writer.send(&Msg::Error { reason: "role submit or admin required".into() })?;
                    continue;
                }
                let data = crate::api::query(core, &what, id.as_deref(), rec.has(role::ADMIN), &rec.name);
                writer.send(&Msg::Answer { data })?;
            }
            Msg::Error { reason } => core.note(format!("{}: {reason}", rec.name)),
            _ => {}
        }
    }
}

/// Ping every live link; drop links that stopped answering.
pub fn pinger(core: Arc<Core>) {
    while !core.stop.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_secs(5));
        core.enforce_revocations();
        let mut live = core.live.lock().unwrap();
        for l in live.values_mut() {
            l.ping_seq = l.ping_seq.wrapping_add(1);
            let seq = l.ping_seq;
            l.pings.push_back((seq, Instant::now(), None));
            while l.pings.len() > 20 {
                l.pings.pop_front();
            }
            let _ = l.writer.send(&Msg::Ping { seq, ts: throng_swarmnet::now_ms() });
        }
        // Expire relay sessions nobody answered.
        core.relay_pending.lock().unwrap().retain(|_, (_, t)| t.elapsed() < Duration::from_secs(15));
    }
}

fn relay_request(core: &Arc<Core>, s: TcpStream, target: [u8; 32]) -> io::Result<()> {
    let key = b64(&target);
    let w = {
        let live = core.live.lock().unwrap();
        live.get(&key).filter(|l| l.has(role::RELAY)).map(|l| (l.writer.clone(), l.name.clone()))
    };
    let Some((w, name)) = w else {
        return Err(io::Error::new(io::ErrorKind::NotFound, "relay target not connected"));
    };
    let session = throng_swarmnet::random_id();
    {
        let mut p = core.relay_pending.lock().unwrap();
        if p.len() >= 32 {
            return Err(io::Error::new(io::ErrorKind::Other, "too many pending relay sessions"));
        }
        p.insert(session.clone(), (s, Instant::now()));
    }
    core.note(format!("relay session {} to {name}", &session[..8]));
    w.send(&Msg::RelayOpen { session })
}

fn relay_accept(core: &Arc<Core>, s: TcpStream, session: &str) -> io::Result<()> {
    let Some((a, _)) = core.relay_pending.lock().unwrap().remove(session) else {
        return Err(io::Error::new(io::ErrorKind::NotFound, "unknown relay session"));
    };
    a.set_read_timeout(None)?;
    s.set_read_timeout(None)?;
    splice(a, s);
    Ok(())
}

/// Copy bytes both ways until either side closes. The relay sees only
/// Noise ciphertext.
fn splice(a: TcpStream, b: TcpStream) {
    let (mut a2, mut b2) = match (a.try_clone(), b.try_clone()) {
        (Ok(x), Ok(y)) => (x, y),
        _ => return,
    };
    let t = std::thread::Builder::new().stack_size(64 * 1024).spawn(move || {
        let mut a = a;
        let mut b = b;
        let _ = io::copy(&mut a, &mut b);
        let _ = b.shutdown(std::net::Shutdown::Write);
    });
    let _ = io::copy(&mut b2, &mut a2);
    let _ = a2.shutdown(std::net::Shutdown::Write);
    if let Ok(t) = t {
        let _ = t.join();
    }
}

/// Keep an outbound link to a peer coordinator: enroll once with its
/// invite, then lend capacity and/or answer relay requests through it.
pub fn peer_loop(core: Arc<Core>, peer: crate::config::Peer) {
    let mut backoff = 2u64;
    while !core.stop.load(Ordering::Relaxed) {
        match peer_once(&core, &peer) {
            Ok(()) => backoff = 2,
            Err(e) => core.note(format!("peer {}: {e}", peer.name)),
        }
        core.upstream.lock().unwrap().remove(&peer.name);
        std::thread::sleep(Duration::from_secs(backoff));
        backoff = (backoff * 2).min(60);
    }
}

fn peer_once(core: &Arc<Core>, peer: &crate::config::Peer) -> io::Result<()> {
    let bad = |m: String| io::Error::new(io::ErrorKind::Other, m);
    let key = throng_swarmnet::key32(&peer.key).ok_or_else(|| bad("bad peer key".into()))?;
    let link = secure::dial(&peer.addr, &Preamble::Direct, &core.id, Some(key), Duration::from_secs(10))?;
    let mut reader = link.reader;
    let writer = link.writer;
    reader.set_timeout(Some(Duration::from_secs(45)))?;
    let enrolled = core.cfg.state_dir.join("peers").join(format!("{}.json", peer.name));
    if !enrolled.exists() {
        let inv = throng_swarmnet::code::Invite::decode(&peer.invite).map_err(bad)?;
        writer.send(&Msg::Join { invite: inv.s, name: core.cfg.name.clone(), sign_pub: core.sign_b64() })?;
        match reader.recv::<Msg>()? {
            Msg::Enrolled { record } => {
                throng_swarmnet::write_private(&enrolled, serde_json::to_string_pretty(&record).unwrap_or_default().as_bytes())?;
                core.note(format!("enrolled at peer {}", peer.name));
            }
            Msg::Denied { reason } => return Err(bad(format!("join denied: {reason}"))),
            _ => return Err(bad("unexpected reply to join".into())),
        }
    }
    writer.send(&Msg::Hello { name: core.cfg.name.clone(), sign_pub: core.sign_b64(), caps: lend_caps(core, peer.lend) })?;
    let sign_pub = match reader.recv::<Msg>()? {
        Msg::Welcome { sign_pub, roles, .. } => {
            core.note(format!("linked to peer {} as {}", peer.name, roles.join(",")));
            throng_swarmnet::key32(&sign_pub).ok_or_else(|| bad("bad peer signing key".into()))?
        }
        Msg::Denied { reason } => return Err(bad(format!("denied: {reason}"))),
        _ => return Err(bad("unexpected reply to hello".into())),
    };
    core.upstream.lock().unwrap().insert(peer.name.clone(), Upstream { writer: writer.clone(), sign_pub, lend: peer.lend });
    let w2 = writer.clone();
    let c2 = core.clone();
    let lend = peer.lend;
    let alive = Arc::new(AtomicBool::new(true));
    let a2 = alive.clone();
    let _ = std::thread::Builder::new().stack_size(64 * 1024).spawn(move || {
        while a2.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_secs(10));
            if w2.send(&Msg::Caps { caps: lend_caps(&c2, lend) }).is_err() {
                break;
            }
        }
    });
    let r = (|| -> io::Result<()> {
        loop {
            match reader.recv::<Msg>()? {
                Msg::Ping { seq, ts } => writer.send(&Msg::Pong { seq, ts })?,
                Msg::Task { task } if peer.lend => crate::jobs::on_upstream_task(core, &peer.name, task),
                Msg::Task { .. } => writer.send(&Msg::Error { reason: "not lending".into() })?,
                Msg::Cancel { task_id } => crate::jobs::cancel_upstream(core, &peer.name, &task_id),
                Msg::ModelResp { id, status, content_type, body } => {
                    if let Some(r) = core.model_routes.lock().unwrap().remove(&id) {
                        let _ = r.writer.send(&Msg::ModelResp { id: r.id, status, content_type, body });
                    }
                }
                Msg::RelayOpen { session } if peer.relay => {
                    let c = core.clone();
                    let addr = peer.addr.clone();
                    let _ = std::thread::Builder::new().stack_size(256 * 1024).spawn(move || {
                        let r = (|| -> io::Result<()> {
                            use std::net::ToSocketAddrs;
                            let a = addr.to_socket_addrs()?.next().ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "relay address"))?;
                            let mut s = TcpStream::connect_timeout(&a, Duration::from_secs(10))?;
                            secure::write_preamble(&mut s, &Preamble::Accept(session))?;
                            serve_noise(&c, s)
                        })();
                        if let Err(e) = r {
                            c.note(format!("relayed link: {e}"));
                        }
                    });
                }
                Msg::Denied { reason } => return Err(bad(format!("denied: {reason}"))),
                Msg::Error { reason } => core.note(format!("peer {}: {reason}", peer.name)),
                _ => {}
            }
        }
    })();
    alive.store(false, Ordering::Relaxed);
    crate::jobs::upstream_lost(core, &peer.name);
    r
}

/// What this coordinator offers a peer: its local workers' free slots.
pub fn lend_caps(core: &Core, lend: bool) -> Caps {
    let mut c = throng_swarmnet::caps::probe("peer", 0, 0, VERSION);
    if lend {
        let live = core.live.lock().unwrap();
        let busy = core.jobs.lock().unwrap().busy_by_node();
        let mut tools: Vec<String> = vec![];
        for (k, l) in live.iter().filter(|(_, l)| l.has(role::RUN) && l.caps.kind == "worker") {
            c.slots += l.caps.slots;
            c.busy += busy.get(k).copied().unwrap_or(0);
            c.cores += l.caps.cores;
            for t in &l.caps.toolchains {
                if !tools.contains(t) {
                    tools.push(t.clone());
                }
            }
        }
        c.toolchains = tools;
    }
    c
}
