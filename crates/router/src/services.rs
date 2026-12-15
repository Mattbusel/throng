//! The service gateway: one HTTP listener that a public tunnel (Tailscale
//! Funnel, Cloudflare Tunnel) points at, and that forwards
//! `/<service>/<rest>` to a service listening on this router's loopback.
//!
//! * Off unless `service_listen` is set (UCI `service_port`); it binds
//!   loopback by default, so only the tunnel client on the router reaches it.
//! * Routes come from `services_file` (`<state_dir>/services.json`,
//!   `{"services":{"<name>":{"port":9001}}}`), written by the Economic
//!   Node's executor when its policy clears an `expose_service`, read on
//!   every request; nothing else can add a route.
//! * Backends are `127.0.0.1:<port>` only, ports 1024-65535, never the
//!   swarm port, the control API or the gateway itself. Nothing else on the
//!   router (LuCI, SSH, ubus, the control API) is reachable through it.
//! * `GET /_health` answers `ok` (the tunnel's health check).

use crate::core::Core;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::io::Write;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;
use throng_swarmnet::minihttp::{read_request, read_response, write_response};

#[derive(Clone, Debug, Default, Deserialize)]
pub struct Route {
    pub port: u16,
}

#[derive(Clone, Debug, Default, Deserialize)]
struct File {
    #[serde(default)]
    services: BTreeMap<String, Route>,
}

/// The routes as the file says now (a small file, read per request, so a
/// change applies at once and a removed route stops at once).
pub fn routes(path: &std::path::Path) -> BTreeMap<String, Route> {
    let mut map = std::fs::read(path).ok().and_then(|b| serde_json::from_slice::<File>(&b).ok()).map(|f| f.services).unwrap_or_default();
    map.retain(|k, r| valid_name(k) && r.port >= 1024);
    map
}

/// A service name as it appears in a URL path.
pub fn valid_name(n: &str) -> bool {
    !n.is_empty() && n.len() <= 63 && !n.starts_with('_') && n.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

fn hop(h: &str) -> bool {
    matches!(h.to_ascii_lowercase().as_str(), "connection" | "keep-alive" | "proxy-connection" | "transfer-encoding" | "upgrade" | "te" | "trailer" | "content-length" | "host")
}

pub fn serve(core: Arc<Core>, l: TcpListener) {
    core.note(format!("service gateway on http://{} (routes in {})", l.local_addr().map(|a| a.to_string()).unwrap_or_default(), core.cfg.services_file().display()));
    let open = Arc::new(AtomicU32::new(0));
    for s in l.incoming() {
        let Ok(mut s) = s else { continue };
        if open.load(Ordering::Relaxed) >= 32 {
            let _ = write_response(&mut s, 503, "text/plain", b"busy");
            continue;
        }
        let (c, o) = (core.clone(), open.clone());
        o.fetch_add(1, Ordering::Relaxed);
        let _ = std::thread::Builder::new().stack_size(256 * 1024).spawn(move || {
            let _ = s.set_read_timeout(Some(Duration::from_secs(30)));
            let _ = s.set_write_timeout(Some(Duration::from_secs(30)));
            handle(&c, &mut s);
            o.fetch_sub(1, Ordering::Relaxed);
        });
    }
}

fn handle(core: &Core, s: &mut TcpStream) {
    let Ok(req) = read_request(&mut *s, 4 << 20) else {
        let _ = write_response(s, 400, "text/plain", b"bad request");
        return;
    };
    let path = req.path.clone();
    if path == "/_health" {
        let _ = write_response(s, 200, "text/plain", b"ok");
        return;
    }
    let trimmed = path.trim_start_matches('/');
    let (name, rest) = match trimmed.find(['/', '?']) {
        Some(i) => (&trimmed[..i], &trimmed[i..]),
        None => (trimmed, ""),
    };
    let rest = if rest.is_empty() {
        "/".to_string()
    } else if rest.starts_with('?') {
        format!("/{rest}")
    } else {
        rest.to_string()
    };
    let route = routes(&core.cfg.services_file()).get(name).cloned();
    let Some(route) = route.filter(|_| valid_name(name)) else {
        let _ = write_response(s, 404, "text/plain", b"no such service");
        return;
    };
    let reserved: Vec<u16> = core.bound.lock().unwrap().map(|(a, b)| vec![a.port(), b.port()]).unwrap_or_default();
    if reserved.contains(&route.port) || core.cfg.service_listen.ends_with(&format!(":{}", route.port)) {
        let _ = write_response(s, 403, "text/plain", b"reserved port");
        return;
    }
    let addr = SocketAddr::from(([127, 0, 0, 1], route.port));
    let mut b = match TcpStream::connect_timeout(&addr, Duration::from_secs(5)) {
        Ok(b) => b,
        Err(_) => {
            let _ = write_response(s, 502, "text/plain", b"service not running");
            return;
        }
    };
    let _ = b.set_read_timeout(Some(Duration::from_secs(120)));
    let mut head = format!("{} {rest} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\nX-Forwarded-Prefix: /{name}\r\n", req.method, route.port);
    for (k, v) in &req.headers {
        if !hop(k) && !v.contains(['\r', '\n']) {
            head.push_str(&format!("{k}: {v}\r\n"));
        }
    }
    if let Some(h) = req.header("host") {
        if !h.contains(['\r', '\n']) {
            head.push_str(&format!("X-Forwarded-Host: {h}\r\n"));
        }
    }
    head.push_str(&format!("Content-Length: {}\r\n\r\n", req.body.len()));
    if b.write_all(head.as_bytes()).and_then(|_| b.write_all(&req.body)).is_err() {
        let _ = write_response(s, 502, "text/plain", b"service write failed");
        return;
    }
    let resp = match read_response(&mut b, 32 << 20) {
        Ok(r) => r,
        Err(_) => {
            let _ = write_response(s, 502, "text/plain", b"bad answer from the service");
            return;
        }
    };
    let mut out = format!("HTTP/1.1 {} {}\r\n", resp.status, throng_swarmnet::minihttp::reason(resp.status));
    for (k, v) in &resp.headers {
        if !hop(k) && !v.contains(['\r', '\n']) {
            out.push_str(&format!("{k}: {v}\r\n"));
        }
    }
    out.push_str(&format!("Content-Length: {}\r\nConnection: close\r\n\r\n", resp.body.len()));
    let _ = s.write_all(out.as_bytes()).and_then(|_| s.write_all(&resp.body)).and_then(|_| s.flush());
}
