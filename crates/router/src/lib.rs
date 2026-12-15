//! throng-router: the swarm coordinator that runs on an OpenWrt router.
//!
//! It plans jobs with a model (HTTPS, the owner's key, held only here),
//! keeps a persistent job queue and a cron scheduler, discovers and ranks
//! workers (capacity, toolchains, RTT, loss, Wi-Fi signal), dispatches
//! signed tasks over Noise links, meters every model call its workers make
//! through it, and accepts a result only with the engine's passing verdict,
//! cross-checked on a second worker. It federates with other coordinators
//! across networks and can relay for coordinators behind NAT.

pub mod api;
pub mod config;
pub mod core;
pub mod cron;
pub mod gateway;
pub mod jobs;
pub mod llm;
pub mod netmon;
pub mod nodes;
pub mod research;
pub mod retry;
pub mod services;
pub mod x402;

use crate::config::Config;
use crate::core::Core;
use std::net::{SocketAddr, TcpListener};
use std::sync::Arc;
use throng_swarmnet::code::Invite;
use throng_swarmnet::{b64, Identity};

/// Create the state directory, the node identity and the API token.
pub fn init_state(cfg: &Config) -> std::io::Result<Identity> {
    std::fs::create_dir_all(&cfg.state_dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&cfg.state_dir, std::fs::Permissions::from_mode(0o700));
    }
    let id = Identity::load_or_create(&cfg.identity_path())?;
    if !cfg.token_path().exists() {
        throng_swarmnet::write_private(&cfg.token_path(), throng_swarmnet::random_id().as_bytes())?;
    }
    Ok(id)
}

/// Make an invite code for a new node.
pub fn invite_code(cfg: &Config, id: &Identity, db: &mut nodes::NodeDb, name: &str, roles: Vec<String>, ttl_s: u64, listen: Option<SocketAddr>) -> Result<String, String> {
    let secret = db.create_invite(name, roles, ttl_s)?;
    let mut a = cfg.advertise.clone();
    if a.is_empty() {
        a.push(listen.map(|l| l.to_string()).unwrap_or_else(|| cfg.listen.clone()));
    }
    Ok(Invite { n: cfg.name.clone(), a, k: b64(&id.noise_pub()), s: secret, r: None }.encode())
}

pub fn make_invite(core: &Core, name: &str, roles: Vec<String>, ttl_s: u64) -> Result<String, String> {
    let listen = *core.bound.lock().unwrap();
    let mut db = core.nodes.lock().unwrap();
    invite_code(&core.cfg, &core.id, &mut db, name, roles, ttl_s, listen.map(|b| b.0))
}

fn spawn(name: &str, stack: usize, f: impl FnOnce() + Send + 'static) {
    let _ = std::thread::Builder::new().name(name.into()).stack_size(stack).spawn(f);
}

/// Start every service; returns once the listeners are bound.
pub fn start(cfg: Config) -> std::io::Result<Arc<Core>> {
    let id = init_state(&cfg)?;
    let swarm = TcpListener::bind(&cfg.listen)?;
    let api = TcpListener::bind(&cfg.api_listen)?;
    let svc = if cfg.service_listen.trim().is_empty() { None } else { Some(TcpListener::bind(cfg.service_listen.trim())?) };
    let core = Core::new(cfg, id);
    if let Some(l) = svc {
        let c = core.clone();
        spawn("services", 128 * 1024, move || services::serve(c, l));
    }
    *core.bound.lock().unwrap() = Some((swarm.local_addr()?, api.local_addr()?));
    let c = core.clone();
    spawn("listen", 128 * 1024, move || {
        let _ = core::listen(c, swarm);
    });
    let c = core.clone();
    spawn("api", 128 * 1024, move || {
        let _ = api::serve(c, api);
    });
    let c = core.clone();
    spawn("ping", 128 * 1024, move || core::pinger(c));
    let c = core.clone();
    spawn("dispatch", 256 * 1024, move || jobs::dispatcher(c));
    let c = core.clone();
    spawn("netmon", 128 * 1024, move || netmon::monitor(c));
    for p in core.cfg.peers.clone() {
        let c = core.clone();
        spawn("peer", 256 * 1024, move || core::peer_loop(c, p));
    }
    if core.cfg.mdns {
        let c = core.clone();
        let port = core.bound.lock().unwrap().map(|b| b.0.port()).unwrap_or(throng_swarmnet::DEFAULT_PORT);
        spawn("mdns", 128 * 1024, move || {
            let a = throng_swarmnet::mdns::Announce {
                service: throng_swarmnet::mdns::SERVICE.into(),
                instance: c.cfg.name.clone(),
                host: c.cfg.name.clone(),
                port,
                txt: vec![format!("k={}", c.noise_b64()), format!("v={}", core::VERSION)],
            };
            let ifaces: Vec<std::net::Ipv4Addr> = c.cfg.mdns_ifaces.iter().filter_map(|s| s.parse().ok()).collect();
            let c2 = c.clone();
            if let Err(e) = throng_swarmnet::mdns::respond(&a, &ifaces, &move || c2.stop.load(std::sync::atomic::Ordering::Relaxed)) {
                c.note(format!("mDNS responder: {e}"));
            }
        });
    }
    Ok(core)
}
