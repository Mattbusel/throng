//! The coordinator side: joins, discovery of enrolled nodes on the powerline
//! segment, sessions pinned to the powerline interface, link measurement,
//! distributed jobs with signed and spot-checked results, and device calls.

use crate::alloc::{plan, NodeLoad};
use crate::kernels::{self, Kernel};
use crate::registry::{CoordState, EnrolledNode, NodeState};
use crate::{Beacon, NodeCaps, PlMsg, PlResult, PlTask, Probe};
use serde::Serialize;
use socket2::{Domain, Protocol, Socket, Type};
use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream, ToSocketAddrs, UdpSocket};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};
use throng_swarmnet::code::Invite;
use throng_swarmnet::proto::Enrollment;
use throng_swarmnet::secure::{self, LinkWriter, Preamble};
use throng_swarmnet::signed::Signed;
use throng_swarmnet::{b64, key32};

/// Connect from `src` (the powerline interface address) so the OS cannot route the link over another NIC.
pub fn bind_connect(src: IpAddr, dst: &str, timeout: Duration) -> std::io::Result<TcpStream> {
    let addr: SocketAddr = dst.to_socket_addrs()?.next().ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, dst.to_string()))?;
    let s = Socket::new(Domain::for_address(addr), Type::STREAM, Some(Protocol::TCP))?;
    s.bind(&SocketAddr::new(src, 0).into())?;
    s.connect_timeout(&addr.into(), timeout)?;
    Ok(s.into())
}

/// Accept joins on `listen` until `max` nodes joined or `wait` passed. Returns the names that joined.
pub fn serve_joins(st: &mut CoordState, l: &TcpListener, max: usize, wait: Duration) -> Result<Vec<String>, String> {
    l.set_nonblocking(true).ok();
    let end = Instant::now() + wait;
    let mut joined = Vec::new();
    while joined.len() < max && Instant::now() < end {
        let (mut s, from) = match l.accept() {
            Ok(x) => x,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(25));
                continue;
            }
            Err(e) => return Err(e.to_string()),
        };
        s.set_nonblocking(false).ok();
        let r = (|| -> Result<String, String> {
            if secure::read_preamble(&mut s).map_err(|e| e.to_string())? != Preamble::Direct {
                return Err("bad preamble".into());
            }
            let link = secure::accept(s, &st.id).map_err(|e| e.to_string())?;
            let (mut r, w) = (link.reader, link.writer);
            match r.recv::<PlMsg>().map_err(|e| e.to_string())? {
                PlMsg::Join { invite_secret, name, sign_pub } => match st.redeem(&invite_secret, &name, &link.remote, &sign_pub) {
                    Ok(record) => {
                        w.send(&PlMsg::Enrolled { record }).map_err(|e| e.to_string())?;
                        Ok(name)
                    }
                    Err(reason) => {
                        let _ = w.send(&PlMsg::Denied { reason: reason.clone() });
                        Err(reason)
                    }
                },
                _ => Err("expected join".into()),
            }
        })();
        match r {
            Ok(n) => {
                eprintln!("enrolled {n} from {from}");
                joined.push(n);
            }
            Err(e) => eprintln!("join from {from} refused: {e}"),
        }
    }
    Ok(joined)
}

/// Node side: redeem an invite, store the enrollment and the coordinator's pinned key.
pub fn join(st: &mut NodeState, invite: &str, name: &str, src: Option<IpAddr>) -> Result<Enrollment, String> {
    let inv = Invite::decode(invite)?;
    let ck = key32(&inv.k).ok_or("invite: bad coordinator key")?;
    let addr = inv.a.first().ok_or("invite has no address")?;
    let t = Duration::from_secs(10);
    let mut s = match src {
        Some(ip) => bind_connect(ip, addr, t),
        None => TcpStream::connect_timeout(&addr.to_socket_addrs().map_err(|e| e.to_string())?.next().ok_or("bad address")?, t),
    }
    .map_err(|e| format!("dial {addr}: {e}"))?;
    secure::write_preamble(&mut s, &Preamble::Direct).map_err(|e| e.to_string())?;
    let link = secure::connect(s, &st.id, Some(ck)).map_err(|e| e.to_string())?;
    link.writer.send(&PlMsg::Join { invite_secret: inv.s.clone(), name: name.into(), sign_pub: b64(&st.id.sign_pub()) }).map_err(|e| e.to_string())?;
    let mut r = link.reader;
    match r.recv::<PlMsg>().map_err(|e| e.to_string())? {
        PlMsg::Enrolled { record } => {
            st.store_enrollment(record).map_err(|e| e.to_string())?;
            std::fs::write(st.dir.join("coordinator.key"), &inv.k).map_err(|e| e.to_string())?;
            st.record()
        }
        PlMsg::Denied { reason } => Err(format!("denied: {reason}")),
        _ => Err("unexpected answer".into()),
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Found {
    pub name: String,
    pub addr: String,
    pub link: crate::LinkInfo,
    pub rtt_ms: u64,
}

/// Probe `targets` (the segment's broadcast address, or the simulator's nodes)
/// and keep answers from enrolled nodes only, verified against their keys.
pub fn discover(st: &CoordState, src: IpAddr, targets: &[SocketAddr], wait: Duration) -> Result<Vec<Found>, String> {
    let udp = UdpSocket::bind(SocketAddr::new(src, 0)).map_err(|e| e.to_string())?;
    udp.set_broadcast(true).ok();
    let nonce = crate::rid();
    let probe = Signed::seal(&st.id, &Probe { magic: crate::DISCOVERY_MAGIC.into(), nonce: nonce.clone(), ts: throng_swarmnet::now_ms() });
    let bytes = serde_json::to_vec(&probe).unwrap_or_default();
    let t0 = Instant::now();
    let send = || {
        for t in targets {
            let _ = udp.send_to(&bytes, t);
        }
    };
    send();
    let mut last_probe = Instant::now();
    udp.set_read_timeout(Some(Duration::from_millis(100))).ok();
    let mut found: Vec<Found> = Vec::new();
    let mut buf = vec![0u8; 8192];
    // UDP probes can be lost and a loaded host can answer late: probe again every
    // 250 ms (same nonce, answers are deduplicated by node) and stop as soon as
    // every enrolled node has answered.
    while t0.elapsed() < wait && found.len() < st.reg.nodes.len() {
        if last_probe.elapsed() >= Duration::from_millis(250) {
            send();
            last_probe = Instant::now();
        }
        let Ok((n, _from)) = udp.recv_from(&mut buf) else { continue };
        let Ok(s) = serde_json::from_slice::<Signed>(&buf[..n]) else { continue };
        let Some(signer) = s.signer_key() else { continue };
        let Some(node) = st.reg.nodes.iter().find(|n| key32(&n.sign_pub) == Some(signer)) else { continue };
        let Ok(b) = s.open::<Beacon>(Some(&signer)) else { continue };
        if b.nonce != nonce || b.noise_pub != node.noise_pub || found.iter().any(|f| f.name == node.name) {
            continue;
        }
        found.push(Found { name: node.name.clone(), addr: b.addr, link: b.link, rtt_ms: t0.elapsed().as_millis() as u64 });
    }
    Ok(found)
}

/// An open link to one node.
pub struct Session {
    pub name: String,
    pub caps: NodeCaps,
    pub node: EnrolledNode,
    w: LinkWriter,
    replies: Receiver<PlMsg>,
    /// Results from this node, forwarded to whoever runs a job.
    results: Receiver<Signed>,
}

pub fn connect(st: &CoordState, src: IpAddr, f: &Found) -> Result<Session, String> {
    let node = st.reg.nodes.iter().find(|n| n.name == f.name).cloned().ok_or("not enrolled")?;
    let pin = key32(&node.noise_pub).ok_or("bad node key")?;
    let mut s = bind_connect(src, &f.addr, Duration::from_secs(10)).map_err(|e| format!("dial {}: {e}", f.addr))?;
    secure::write_preamble(&mut s, &Preamble::Direct).map_err(|e| e.to_string())?;
    let link = secure::connect(s, &st.id, Some(pin)).map_err(|e| e.to_string())?;
    let record = node.record.clone().ok_or("no enrollment record stored for this node")?;
    link.writer.send(&PlMsg::Hello { enrollment: record }).map_err(|e| e.to_string())?;
    let mut r = link.reader;
    let caps = match r.recv::<PlMsg>().map_err(|e| e.to_string())? {
        PlMsg::Caps { caps } => caps,
        PlMsg::Denied { reason } => return Err(format!("{}: {reason}", f.name)),
        _ => return Err("expected caps".into()),
    };
    let (rtx, rrx): (Sender<PlMsg>, _) = channel();
    let (stx, srx): (Sender<Signed>, _) = channel();
    std::thread::spawn(move || loop {
        match r.recv::<PlMsg>() {
            Ok(PlMsg::Result { result }) => {
                if stx.send(result).is_err() {
                    break;
                }
            }
            Ok(m) => {
                if rtx.send(m).is_err() {
                    break;
                }
            }
            Err(_) => break,
        }
    });
    Ok(Session { name: f.name.clone(), caps, node, w: link.writer, replies: rrx, results: srx })
}

impl Session {
    pub fn request(&self, m: &PlMsg, timeout: Duration) -> Result<PlMsg, String> {
        self.w.send(m).map_err(|e| e.to_string())?;
        self.replies.recv_timeout(timeout).map_err(|_| format!("{}: no reply", self.name))
    }

    /// Round-trip `bytes` over the link: (round trip ms, goodput Mbit/s counting both directions).
    pub fn bench(&self, bytes: usize) -> Result<(f64, f64), String> {
        let payload = b64(&vec![0xA5u8; bytes]);
        let t = Instant::now();
        match self.request(&PlMsg::Bench { payload: payload.clone() }, Duration::from_secs(60))? {
            PlMsg::Bench { payload: p } if p == payload => {}
            _ => return Err("bench echo mismatch".into()),
        }
        let s = t.elapsed().as_secs_f64();
        Ok((s * 1000.0, (2 * payload.len()) as f64 * 8.0 / s / 1e6))
    }

    pub fn close(&self) {
        let _ = self.w.send(&PlMsg::Bye);
        self.w.shutdown();
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct ShardRecord {
    pub shard: usize,
    pub node: String,
    pub output: String,
    pub ms: u64,
    pub spot_checked: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct JobReport {
    pub job: String,
    pub n: u64,
    pub shards: usize,
    pub answer: String,
    pub plan: Vec<(String, usize)>,
    pub done_by: HashMap<String, usize>,
    pub spot_checks: usize,
    pub spot_check_failures: Vec<String>,
    pub reassigned: usize,
    pub wall_ms: u64,
    pub records: Vec<ShardRecord>,
}

/// Run `job` over the sessions. `links`: measured goodput per node (Mbit/s).
/// Every result must be signed by the node's enrolled key and answer the exact
/// task sent; `spot` of the shards (at least one) are recomputed locally.
pub fn run_job(st: &CoordState, sessions: &[Session], links: &HashMap<String, f64>, job: &str, n: u64, shards: usize, spot: f64) -> Result<JobReport, String> {
    let ks = kernels::split(job, n, shards as u64)?;
    if sessions.is_empty() {
        return Err("no nodes".into());
    }
    let loads: Vec<NodeLoad> = sessions
        .iter()
        .map(|s| NodeLoad {
            name: s.name.clone(),
            cores: s.caps.host.cores,
            slots_free: s.caps.host.slots.saturating_sub(s.caps.host.busy),
            load1: s.caps.host.load1,
            link_mbps: *links.get(&s.name).unwrap_or(&100.0),
        })
        .collect();
    let counts = plan(&loads, ks.len());
    // Queue per node, following the plan.
    let mut queues: Vec<VecDeque<usize>> = vec![VecDeque::new(); sessions.len()];
    let mut next = 0;
    for (i, c) in counts.iter().enumerate() {
        for _ in 0..*c {
            queues[i].push_back(next);
            next += 1;
        }
    }
    let spot_every = if spot <= 0.0 { usize::MAX } else { (1.0 / spot).round().max(1.0) as usize };
    let t0 = Instant::now();
    let mut outputs: Vec<Option<ShardRecord>> = vec![None; ks.len()];
    let mut inflight: HashMap<String, (usize, usize, String)> = HashMap::new(); // task_id -> (node idx, shard, task hash)
    let mut busy = vec![0u32; sessions.len()];
    let mut dead = vec![false; sessions.len()];
    let mut checked_node = vec![false; sessions.len()];
    let (mut checks, mut fails, mut reassigned) = (0usize, Vec::new(), 0usize);
    let job_id = crate::rid();
    let send = |i: usize, shard: usize, k: &Kernel, inflight: &mut HashMap<String, (usize, usize, String)>| -> Result<(), String> {
        let spec = PlTask {
            task_id: crate::rid(),
            job_id: job_id.clone(),
            kernel: k.clone(),
            to: sessions[i].node.noise_pub.clone(),
            issued_at: throng_swarmnet::now_s(),
            expires_at: throng_swarmnet::now_s() + 600,
        };
        let signed = Signed::seal(&st.id, &spec);
        inflight.insert(spec.task_id.clone(), (i, shard, signed.body_hash()));
        sessions[i].w.send(&PlMsg::Task { task: signed }).map_err(|e| e.to_string())
    };
    loop {
        // Fill free slots.
        for i in 0..sessions.len() {
            let cap = sessions[i].caps.host.slots.max(1);
            while !dead[i] && busy[i] < cap {
                let Some(shard) = queues[i].pop_front() else { break };
                if send(i, shard, &ks[shard], &mut inflight).is_err() {
                    dead[i] = true;
                    queues[i].push_front(shard);
                    break;
                }
                busy[i] += 1;
            }
        }
        if outputs.iter().all(Option::is_some) {
            break;
        }
        // Drain results from every live node.
        let mut progressed = false;
        for i in 0..sessions.len() {
            loop {
                let r = match sessions[i].results.recv_timeout(Duration::from_millis(5)) {
                    Ok(r) => r,
                    Err(RecvTimeoutError::Timeout) => break,
                    Err(RecvTimeoutError::Disconnected) => {
                        dead[i] = true;
                        break;
                    }
                };
                progressed = true;
                let sk = key32(&sessions[i].node.sign_pub).unwrap_or([0; 32]);
                let Ok(res) = r.open::<PlResult>(Some(&sk)) else { continue };
                if dead[i] {
                    // Late answers from a failed or caught node are never credited; its in-flight shards are requeued below.
                    continue;
                }
                let Some((ni, shard, hash)) = inflight.remove(&res.task_id) else { continue };
                busy[ni] = busy[ni].saturating_sub(1);
                if ni != i || res.task_hash != hash {
                    queues[best_alive(&dead, i)].push_back(shard);
                    reassigned += 1;
                    continue;
                }
                match res.output {
                    Ok(out) => {
                        // Every node's first answer is checked, then every `spot_every`-th shard.
                        let check = !checked_node[i] || shard % spot_every == 0;
                        if check {
                            checked_node[i] = true;
                            checks += 1;
                            if ks[shard].run() != out {
                                fails.push(format!("{} shard {shard}", sessions[i].name));
                                dead[i] = true;
                                queues[best_alive(&dead, i)].push_back(shard);
                                reassigned += 1;
                                // A node caught lying loses everything it was credited with.
                                for o in outputs.iter_mut() {
                                    if o.as_ref().is_some_and(|r| r.node == sessions[i].name) {
                                        let s = o.take().unwrap().shard;
                                        queues[best_alive(&dead, i)].push_back(s);
                                        reassigned += 1;
                                    }
                                }
                                continue;
                            }
                        }
                        outputs[shard] = Some(ShardRecord { shard, node: sessions[i].name.clone(), output: out, ms: res.duration_ms, spot_checked: check });
                    }
                    Err(_) => {
                        queues[best_alive(&dead, i)].push_back(shard);
                        reassigned += 1;
                    }
                }
            }
        }
        // A dead node's queued and in-flight shards move to live nodes.
        for i in 0..sessions.len() {
            if dead[i] {
                while let Some(s) = queues[i].pop_front() {
                    queues[best_alive(&dead, i)].push_back(s);
                    reassigned += 1;
                }
                let lost: Vec<String> = inflight.iter().filter(|(_, v)| v.0 == i).map(|(k, _)| k.clone()).collect();
                for k in lost {
                    let (_, s, _) = inflight.remove(&k).unwrap();
                    queues[best_alive(&dead, i)].push_back(s);
                    reassigned += 1;
                }
                busy[i] = 0;
            }
        }
        if dead.iter().all(|d| *d) {
            return Err("every node failed".into());
        }
        if !progressed && t0.elapsed() > Duration::from_secs(1800) {
            return Err("job timed out".into());
        }
    }
    let records: Vec<ShardRecord> = outputs.into_iter().map(Option::unwrap).collect();
    let outs: Vec<String> = records.iter().map(|r| r.output.clone()).collect();
    let mut done_by = HashMap::new();
    for r in &records {
        *done_by.entry(r.node.clone()).or_insert(0) += 1;
    }
    Ok(JobReport {
        job: job.into(),
        n,
        shards: ks.len(),
        answer: kernels::combine(job, &outs, n),
        plan: sessions.iter().map(|s| s.name.clone()).zip(counts).collect(),
        done_by,
        spot_checks: checks,
        spot_check_failures: fails,
        reassigned,
        wall_ms: t0.elapsed().as_millis() as u64,
        records,
    })
}

fn best_alive(dead: &[bool], not: usize) -> usize {
    (0..dead.len()).find(|&i| !dead[i] && i != not).or_else(|| (0..dead.len()).find(|&i| !dead[i])).unwrap_or(not)
}
