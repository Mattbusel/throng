//! A powerline node: the agent on a machine plugged into the household wiring.
//!
//! It listens only on its powerline-side address, answers discovery probes
//! only when they are signed by its own coordinator, accepts links only from
//! the coordinator's pinned Noise key, runs signed tasks addressed to it, and
//! fronts its device hubs behind its allow list.

use crate::devices::{default_allow, AllowRule, DeviceLayer, HubConfig};
use crate::registry::NodeState;
use crate::{Beacon, NodeCaps, PlMsg, PlResult, PlTask, Probe};
use serde::{Deserialize, Serialize};
use std::net::{IpAddr, SocketAddr, TcpListener, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use throng_swarmnet::b64;
use throng_swarmnet::proto::Enrollment;
use throng_swarmnet::secure::{self, Preamble};
use throng_swarmnet::signed::Signed;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NodeConfig {
    pub name: String,
    /// Wired interface plugged into the powerline adapter (e.g. "eth0", "Ethernet").
    #[serde(default)]
    pub iface: Option<String>,
    /// Or an explicit address to bind (simulator: 127.0.0.1).
    #[serde(default)]
    pub bind_ip: Option<String>,
    #[serde(default = "node_port")]
    pub port: u16,
    #[serde(default = "disc_port")]
    pub discovery_port: u16,
    /// Address the coordinator should dial, if not bind_ip:port (simulator: the channel's address).
    #[serde(default)]
    pub advertise: Option<String>,
    #[serde(default)]
    pub hubs: Vec<HubConfig>,
    #[serde(default = "default_allow")]
    pub allow: Vec<AllowRule>,
    /// Running on a simulated powerline channel.
    #[serde(default)]
    pub sim: bool,
    /// Tasks run at once (default: cores).
    #[serde(default)]
    pub slots: Option<u32>,
    /// Simulator only (ignored unless `sim`): "wrong_answers" makes this node lie,
    /// to exercise the coordinator's spot checks.
    #[serde(default)]
    pub sim_fault: Option<String>,
}

fn node_port() -> u16 {
    crate::NODE_PORT
}
fn disc_port() -> u16 {
    crate::DISCOVERY_PORT
}

impl NodeConfig {
    /// The address to bind: the powerline interface (wired only) or bind_ip.
    pub fn bind(&self) -> Result<IpAddr, String> {
        if let Some(ip) = &self.bind_ip {
            return ip.parse().map_err(|e| format!("bind_ip: {e}"));
        }
        let name = self.iface.as_deref().ok_or("set iface (the wired NIC on the powerline adapter) or bind_ip")?;
        crate::iface::powerline_bind(name).map(|(_, ip)| ip)
    }
}

pub struct Node {
    /// Interface facts per local address, looked up once (on Windows the lookup takes seconds).
    links: std::sync::Mutex<std::collections::HashMap<IpAddr, crate::LinkInfo>>,
    pub cfg: NodeConfig,
    pub rec: Enrollment,
    pub id: throng_swarmnet::Identity,
    pub coord_noise: [u8; 32],
    pub enrollment: Signed,
}

impl Node {
    pub fn load(cfg: NodeConfig, st: &NodeState) -> Result<Node, String> {
        let rec = st.record()?;
        let k = std::fs::read_to_string(st.dir.join("coordinator.key")).map_err(|_| "coordinator.key missing: join again")?;
        let coord_noise = throng_swarmnet::key32(k.trim()).ok_or("bad coordinator.key")?;
        let id = throng_swarmnet::Identity::load_or_create(&st.dir.join("identity.json")).map_err(|e| e.to_string())?;
        Ok(Node { links: Default::default(), cfg, rec, id, coord_noise, enrollment: st.enrollment.clone().unwrap() })
    }

    fn link_info(&self, ip: IpAddr) -> crate::LinkInfo {
        let mut m = self.links.lock().unwrap();
        m.entry(ip).or_insert_with(|| crate::iface::link_info(&ip, self.cfg.sim)).clone()
    }

    fn coord_sign(&self) -> [u8; 32] {
        throng_swarmnet::key32(&self.rec.coordinator_sign_pub).unwrap_or([0; 32])
    }

    fn devices(&self) -> DeviceLayer {
        DeviceLayer { hubs: self.cfg.hubs.clone(), allow: self.cfg.allow.clone() }
    }

    fn caps(&self, local: IpAddr, busy: u32) -> NodeCaps {
        let slots = self.cfg.slots.unwrap_or_else(|| std::thread::available_parallelism().map(|n| n.get() as u32).unwrap_or(1));
        let (devs, tools, _) = self.devices().list();
        NodeCaps {
            name: self.cfg.name.clone(),
            host: throng_swarmnet::caps::probe("powerline", slots, busy, env!("CARGO_PKG_VERSION")),
            link: self.link_info(local),
            kernels: crate::kernels::NAMES.iter().map(|s| s.to_string()).collect(),
            hubs: self.cfg.hubs.iter().map(|h| format!("{}:{}", h.kind, h.name)).collect(),
            devices: devs.len() + tools.len(),
        }
    }

    /// Serve until `stop` is set: discovery responder + link listener.
    pub fn serve(self: Arc<Self>, stop: Arc<AtomicBool>) -> Result<(), String> {
        let ip = self.cfg.bind()?;
        let listener = TcpListener::bind(SocketAddr::new(ip, self.cfg.port)).map_err(|e| format!("bind {ip}:{}: {e}", self.cfg.port))?;
        listener.set_nonblocking(true).map_err(|e| e.to_string())?;
        let udp = UdpSocket::bind(SocketAddr::new(if self.cfg.sim { ip } else { IpAddr::from([0, 0, 0, 0]) }, self.cfg.discovery_port))
            .map_err(|e| format!("discovery port {}: {e}", self.cfg.discovery_port))?;
        udp.set_read_timeout(Some(Duration::from_millis(200))).ok();
        let advertise = self.cfg.advertise.clone().unwrap_or_else(|| format!("{ip}:{}", self.cfg.port));
        self.link_info(ip); // classify the interface before answering anyone
        let me = self.clone();
        let st = stop.clone();
        let disc = std::thread::spawn(move || me.discovery(udp, ip, advertise, st));
        let busy = Arc::new(AtomicU32::new(0));
        while !stop.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((s, _)) => {
                    let me = self.clone();
                    let busy = busy.clone();
                    std::thread::spawn(move || {
                        if let Err(e) = me.link(s, busy) {
                            eprintln!("[{}] link: {e}", me.cfg.name);
                        }
                    });
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(25)),
                Err(e) => return Err(e.to_string()),
            }
        }
        disc.join().ok();
        Ok(())
    }

    fn discovery(&self, udp: UdpSocket, ip: IpAddr, advertise: String, stop: Arc<AtomicBool>) {
        let mut buf = vec![0u8; 8192];
        let ck = self.coord_sign();
        while !stop.load(Ordering::Relaxed) {
            let Ok((n, from)) = udp.recv_from(&mut buf) else { continue };
            let Ok(s) = serde_json::from_slice::<Signed>(&buf[..n]) else { continue };
            // Unsigned or foreign probes get no answer: the node stays invisible to them.
            let Ok(p) = s.open::<Probe>(Some(&ck)) else { continue };
            if p.magic != crate::DISCOVERY_MAGIC || throng_swarmnet::now_ms().abs_diff(p.ts) > 60_000 {
                continue;
            }
            let b = Beacon { nonce: p.nonce, name: self.cfg.name.clone(), noise_pub: b64(&self.id.noise_pub()), addr: advertise.clone(), link: self.link_info(ip) };
            let _ = udp.send_to(&serde_json::to_vec(&Signed::seal(&self.id, &b)).unwrap_or_default(), from);
        }
    }

    fn link(self: &Arc<Self>, mut s: std::net::TcpStream, busy: Arc<AtomicU32>) -> Result<(), String> {
        s.set_nonblocking(false).ok();
        let local = s.local_addr().map_err(|e| e.to_string())?.ip();
        if secure::read_preamble(&mut s).map_err(|e| e.to_string())? != Preamble::Direct {
            return Err("unexpected preamble".into());
        }
        let link = secure::accept(s, &self.id).map_err(|e| e.to_string())?;
        if !throng_swarmnet::ct_eq(&link.remote, &self.coord_noise) {
            return Err("link from a key that is not my coordinator: refused".into());
        }
        let (mut r, w) = (link.reader, link.writer);
        // First message: the coordinator shows the enrollment it issued us.
        match r.recv::<PlMsg>().map_err(|e| e.to_string())? {
            PlMsg::Hello { enrollment } if enrollment.body_hash() == self.enrollment.body_hash() => {}
            _ => {
                let _ = w.send(&PlMsg::Denied { reason: "hello must carry this node's enrollment".into() });
                return Err("bad hello".into());
            }
        }
        w.send(&PlMsg::Caps { caps: self.caps(local, busy.load(Ordering::Relaxed)) }).map_err(|e| e.to_string())?;
        let me_noise = b64(&self.id.noise_pub());
        loop {
            let m = match r.recv::<PlMsg>() {
                Ok(m) => m,
                Err(_) => return Ok(()),
            };
            let reply = match m {
                PlMsg::Caps { .. } => Some(PlMsg::Caps { caps: self.caps(local, busy.load(Ordering::Relaxed)) }),
                // Echo: the coordinator times the round trip over the powerline channel.
                PlMsg::Bench { payload } => Some(PlMsg::Bench { payload }),
                PlMsg::Task { task } => {
                    let me = self.clone();
                    let w2 = w.clone();
                    let busy = busy.clone();
                    let expect = me_noise.clone();
                    std::thread::spawn(move || {
                        busy.fetch_add(1, Ordering::Relaxed);
                        let res = me.run_task(&task, &expect);
                        busy.fetch_sub(1, Ordering::Relaxed);
                        let _ = w2.send(&PlMsg::Result { result: Signed::seal(&me.id, &res) });
                    });
                    None
                }
                PlMsg::Devices => {
                    let (devices, tools, _errs) = self.devices().list();
                    Some(PlMsg::DeviceList { devices, tools })
                }
                PlMsg::DeviceCall { id, action, .. } => Some(match self.devices().act(&id, &action) {
                    Ok(v) => PlMsg::DeviceResult { ok: true, detail: v },
                    Err(e) => PlMsg::DeviceResult { ok: false, detail: serde_json::json!(e) },
                }),
                PlMsg::ToolCall { hub, tool, args } => Some(match self.devices().tool(&hub, &tool, args) {
                    Ok(v) => PlMsg::DeviceResult { ok: true, detail: v },
                    Err(e) => PlMsg::DeviceResult { ok: false, detail: serde_json::json!(e) },
                }),
                PlMsg::Bye => return Ok(()),
                other => Some(PlMsg::Error { reason: format!("unexpected message {:?}", std::mem::discriminant(&other)) }),
            };
            if let Some(m) = reply {
                w.send(&m).map_err(|e| e.to_string())?;
            }
        }
    }

    fn run_task(&self, task: &Signed, me: &str) -> PlResult {
        let t = Instant::now();
        let hash = task.body_hash();
        let out = (|| -> Result<(String, String), String> {
            let spec: PlTask = task.open(Some(&self.coord_sign()))?;
            if spec.to != me {
                return Err("task addressed to another node".into());
            }
            if spec.expires_at < throng_swarmnet::now_s() {
                return Err("task expired".into());
            }
            let mut out = spec.kernel.run();
            if self.cfg.sim && self.cfg.sim_fault.as_deref() == Some("wrong_answers") {
                out.push('7');
            }
            Ok((spec.task_id.clone(), out))
        })();
        match out {
            Ok((task_id, o)) => PlResult { task_id, task_hash: hash, node: self.cfg.name.clone(), output: Ok(o), duration_ms: t.elapsed().as_millis() as u64 },
            Err(e) => PlResult { task_id: String::new(), task_hash: hash, node: self.cfg.name.clone(), output: Err(e), duration_ms: t.elapsed().as_millis() as u64 },
        }
    }
}
