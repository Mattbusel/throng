//! A simulated powerline home for development without hardware.
//!
//! * [`Channel`]: a TCP relay that behaves like a HomePlug AV2 link: one-way
//!   latency, goodput derived from the adapter PHY rate, impulse-noise bursts
//!   that stall the channel (as retransmissions do), and an `unplug` switch.
//! * Simulated adapters: the same [`FabricView`] `plcstat -t` would give.
//! * Simulated Home Assistant (REST + MCP server) and ESPHome (web_server REST).
//!
//! Every node in the simulator runs the real node agent and every link is a
//! real Noise session; only the wire is simulated.

use crate::fabric::{FabricView, PlcAdapter};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use throng_swarmnet::minihttp;

#[derive(Clone, Debug)]
pub struct ChannelSpec {
    /// Adapter PHY rate, Mbit/s (HomePlug AV2 kits report roughly 100-1,000 on house wiring).
    pub phy_mbps: f64,
    /// Share of the PHY rate TCP gets (HomePlug MAC/PHY overhead): about 0.4-0.6.
    pub efficiency: f64,
    pub one_way_ms: f64,
    /// Probability that a chunk hits an impulse-noise burst.
    pub noise_p: f64,
    pub noise_stall_ms: f64,
}

impl ChannelSpec {
    pub fn goodput_mbps(&self) -> f64 {
        self.phy_mbps * self.efficiency
    }
}

/// A simulated powerline link in front of one TCP endpoint.
pub struct Channel {
    pub addr: SocketAddr,
    pub spec: ChannelSpec,
    pub unplugged: Arc<AtomicBool>,
    pub bytes: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
    conns: Arc<Mutex<Vec<TcpStream>>>,
}

impl Channel {
    pub fn start(target: SocketAddr, spec: ChannelSpec, seed: u64) -> std::io::Result<Channel> {
        let l = TcpListener::bind("127.0.0.1:0")?;
        l.set_nonblocking(true)?;
        let addr = l.local_addr()?;
        let (unplugged, stop, bytes) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)), Arc::new(AtomicU64::new(0)));
        let conns: Arc<Mutex<Vec<TcpStream>>> = Arc::default();
        let (u, st, by, cs, sp) = (unplugged.clone(), stop.clone(), bytes.clone(), conns.clone(), spec.clone());
        std::thread::spawn(move || {
            let mut n = 0u64;
            while !st.load(Ordering::Relaxed) {
                match l.accept() {
                    Ok((a, _)) => {
                        if u.load(Ordering::Relaxed) {
                            continue;
                        }
                        a.set_nonblocking(false).ok();
                        let Ok(b) = TcpStream::connect(target) else { continue };
                        a.set_nodelay(true).ok();
                        b.set_nodelay(true).ok();
                        if let (Ok(a2), Ok(b2)) = (a.try_clone(), b.try_clone()) {
                            cs.lock().unwrap().extend([a.try_clone().unwrap(), b.try_clone().unwrap()]);
                            n += 1;
                            pump(a, b2, sp.clone(), u.clone(), by.clone(), seed ^ (n << 1));
                            pump(b, a2, sp.clone(), u.clone(), by.clone(), seed ^ (n << 1 | 1));
                        }
                    }
                    Err(_) => std::thread::sleep(Duration::from_millis(10)),
                }
            }
        });
        Ok(Channel { addr, spec, unplugged, bytes, stop, conns })
    }

    /// Pull the adapter out of the wall: every connection drops, new ones are refused.
    pub fn unplug(&self) {
        self.unplugged.store(true, Ordering::Relaxed);
        for c in self.conns.lock().unwrap().drain(..) {
            let _ = c.shutdown(Shutdown::Both);
        }
    }
}

impl Drop for Channel {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.unplug();
    }
}

fn pump(mut from: TcpStream, mut to: TcpStream, spec: ChannelSpec, unplugged: Arc<AtomicBool>, bytes: Arc<AtomicU64>, seed: u64) {
    std::thread::spawn(move || {
        let mut rng = seed | 1;
        let mut buf = vec![0u8; 64 * 1024];
        let bps = spec.goodput_mbps() * 1e6 / 8.0;
        // The wire is a queue: a chunk leaves no earlier than the previous one finished.
        let mut wire_free = Instant::now();
        loop {
            let n = match from.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            if unplugged.load(Ordering::Relaxed) {
                break;
            }
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            let noisy = (rng % 1_000_000) as f64 / 1e6 < spec.noise_p;
            let tx = Duration::from_secs_f64(n as f64 / bps + if noisy { spec.noise_stall_ms / 1000.0 } else { 0.0 });
            let now = Instant::now();
            // Keep the schedule even when a sleep overshoots (OS timers are ~1 ms coarse);
            // only an idle wire (well behind real time) restarts it from now.
            let start = if now > wire_free + Duration::from_millis(20) { now } else { wire_free };
            wire_free = start + tx;
            let deliver = wire_free + Duration::from_secs_f64(spec.one_way_ms / 1000.0);
            let now = Instant::now();
            // Sleep only when the debt is worth a timer tick; small debts are paid by the next sleep.
            if deliver > now + Duration::from_millis(2) || (deliver > now && tx.is_zero()) {
                std::thread::sleep(deliver - now);
            } else if deliver > now && spec.one_way_ms > 0.0 && n < 2048 {
                // Small messages (requests, pings) still see the one-way latency.
                std::thread::sleep(deliver - now);
            }
            if to.write_all(&buf[..n]).is_err() {
                break;
            }
            bytes.fetch_add(n as u64, Ordering::Relaxed);
        }
        let _ = to.shutdown(Shutdown::Both);
        let _ = from.shutdown(Shutdown::Both);
    });
}

/// What `plcstat -t` would print for the simulated segment, parsed.
pub fn fabric(nodes: &[(String, &ChannelSpec)]) -> FabricView {
    let mut adapters = vec![PlcAdapter {
        place: "LOC".into(),
        role: "CCO".into(),
        tei: 1,
        mac: "02:b0:52:00:00:01".into(),
        bda: "02:00:00:00:00:01".into(),
        tx_mbps: None,
        rx_mbps: None,
        chipset: "SIM-QCA7500".into(),
        firmware: "simulated".into(),
    }];
    for (i, (name, s)) in nodes.iter().enumerate() {
        let i = i as u32 + 2;
        adapters.push(PlcAdapter {
            place: "REM".into(),
            role: "STA".into(),
            tei: i,
            mac: format!("02:b0:52:00:00:{i:02x}"),
            bda: format!("02:00:00:00:00:{i:02x}"),
            tx_mbps: Some(s.phy_mbps as u32),
            rx_mbps: Some((s.phy_mbps * 0.93) as u32),
            chipset: "SIM-QCA7500".into(),
            firmware: format!("simulated ({name})"),
        });
    }
    FabricView { source: "simulated".into(), adapters }
}

/// A tiny HTTP server: `handler(method, path, bearer, body) -> (status, content type, body)`.
pub struct HttpSim {
    pub url: String,
    stop: Arc<AtomicBool>,
}

impl Drop for HttpSim {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

type Handler = dyn Fn(&str, &str, Option<&str>, &[u8]) -> (u16, String, Vec<u8>) + Send + Sync;

pub fn http_sim(handler: Arc<Handler>) -> std::io::Result<HttpSim> {
    let l = TcpListener::bind("127.0.0.1:0")?;
    l.set_nonblocking(true)?;
    let url = format!("http://{}", l.local_addr()?);
    let stop = Arc::new(AtomicBool::new(false));
    let st = stop.clone();
    std::thread::spawn(move || {
        while !st.load(Ordering::Relaxed) {
            match l.accept() {
                Ok((mut s, _)) => {
                    s.set_nonblocking(false).ok();
                    let h = handler.clone();
                    std::thread::spawn(move || {
                        let Ok(req) = minihttp::read_request(s.try_clone().unwrap(), 1 << 20) else { return };
                        let (code, ct, body) = h(&req.method, &req.path, req.bearer(), &req.body);
                        let _ = minihttp::write_response(&mut s, code, &ct, &body);
                    });
                }
                Err(_) => std::thread::sleep(Duration::from_millis(10)),
            }
        }
    });
    Ok(HttpSim { url, stop })
}

fn j(code: u16, v: Value) -> (u16, String, Vec<u8>) {
    (code, "application/json".into(), serde_json::to_vec(&v).unwrap())
}

/// Simulated Home Assistant: REST (/api/states, /api/services/..) and the MCP server (/api/mcp).
/// Entity states of the simulated Home Assistant.
pub type HaStates = Arc<Mutex<BTreeMap<String, Value>>>;

pub fn home_assistant(token: &str) -> std::io::Result<(HttpSim, HaStates)> {
    let states: HaStates = Arc::new(Mutex::new(BTreeMap::new()));
    {
        let mut s = states.lock().unwrap();
        for (id, name, st) in [
            ("light.kitchen", "Kitchen light", "off"),
            ("light.porch", "Porch light", "on"),
            ("sensor.living_room_temperature", "Living room temperature", "21.6"),
            ("lock.front_door", "Front door", "locked"),
        ] {
            s.insert(id.into(), json!({ "entity_id": id, "state": st, "attributes": { "friendly_name": name } }));
        }
    }
    let token = token.to_string();
    let st = states.clone();
    let h: Arc<Handler> = Arc::new(move |method, path, bearer, body| {
        if bearer != Some(token.as_str()) {
            return j(401, json!({ "message": "401: Unauthorized" }));
        }
        let mut s = st.lock().unwrap();
        let set = |s: &mut BTreeMap<String, Value>, id: &str, v: &str| -> bool {
            match s.get_mut(id) {
                Some(e) => {
                    e["state"] = json!(v);
                    true
                }
                None => false,
            }
        };
        match (method, path) {
            ("GET", "/api/states") => j(200, Value::Array(s.values().cloned().collect())),
            ("POST", p) if p.starts_with("/api/services/") => {
                let svc = p.rsplit('/').next().unwrap_or("");
                let id = serde_json::from_slice::<Value>(body).ok().and_then(|v| v["entity_id"].as_str().map(String::from)).unwrap_or_default();
                let new = match svc {
                    "turn_on" => "on",
                    "turn_off" => "off",
                    "lock" => "locked",
                    "unlock" => "unlocked",
                    _ => return j(400, json!({ "message": "unknown service" })),
                };
                if !set(&mut s, &id, new) {
                    return j(400, json!({ "message": "unknown entity" }));
                }
                j(200, Value::Array(vec![s[&id].clone()]))
            }
            ("POST", "/api/mcp") => {
                let Ok(rq) = serde_json::from_slice::<Value>(body) else { return j(400, json!({})) };
                let id = rq["id"].clone();
                if id.is_null() {
                    return (202, "application/json".into(), Vec::new());
                }
                let result = match rq["method"].as_str().unwrap_or("") {
                    "initialize" => json!({ "protocolVersion": "2025-03-26", "capabilities": { "tools": {} }, "serverInfo": { "name": "home-assistant (simulated)", "version": "sim" } }),
                    "tools/list" => json!({ "tools": [
                        { "name": "HassTurnOn", "description": "Turns on a device or entity", "inputSchema": { "type": "object", "properties": { "name": { "type": "string" } } } },
                        { "name": "HassTurnOff", "description": "Turns off a device or entity", "inputSchema": { "type": "object", "properties": { "name": { "type": "string" } } } },
                        { "name": "GetLiveContext", "description": "Current states of exposed entities", "inputSchema": { "type": "object", "properties": {} } }
                    ] }),
                    "tools/call" => {
                        let name = rq["params"]["arguments"]["name"].as_str().unwrap_or("").to_string();
                        let target = s.iter().find(|(_, v)| v["attributes"]["friendly_name"].as_str() == Some(name.as_str())).map(|(k, _)| k.clone());
                        let text = match (rq["params"]["name"].as_str().unwrap_or(""), target) {
                            ("GetLiveContext", _) => {
                                s.values().map(|v| format!("- {}: {}", v["attributes"]["friendly_name"].as_str().unwrap_or(""), v["state"].as_str().unwrap_or(""))).collect::<Vec<_>>().join("\n")
                            }
                            ("HassTurnOn", Some(t)) => {
                                set(&mut s, &t, "on");
                                format!("Turned on {name}")
                            }
                            ("HassTurnOff", Some(t)) => {
                                set(&mut s, &t, "off");
                                format!("Turned off {name}")
                            }
                            (_, None) => {
                                return j(200, json!({ "jsonrpc": "2.0", "id": id, "result": { "isError": true, "content": [{ "type": "text", "text": format!("no entity named {name}") }] } }))
                            }
                            _ => return j(200, json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32601, "message": "unknown tool" } })),
                        };
                        json!({ "content": [{ "type": "text", "text": text }] })
                    }
                    _ => return j(200, json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32601, "message": "unknown method" } })),
                };
                j(200, json!({ "jsonrpc": "2.0", "id": id, "result": result }))
            }
            _ => j(404, json!({ "message": "not found" })),
        }
    });
    Ok((http_sim(h)?, states))
}

/// Simulated ESPHome device with web_server: switch/relay and sensor/temperature.
pub fn esphome() -> std::io::Result<(HttpSim, Arc<AtomicBool>)> {
    let relay = Arc::new(AtomicBool::new(false));
    let r = relay.clone();
    let h: Arc<Handler> = Arc::new(move |method, path, _bearer, _body| match (method, path) {
        ("GET", "/switch/relay") => {
            let on = r.load(Ordering::Relaxed);
            j(200, json!({ "id": "switch-relay", "name": "Garage relay", "state": if on { "ON" } else { "OFF" }, "value": on }))
        }
        ("GET", "/sensor/temperature") => j(200, json!({ "id": "sensor-temperature", "name": "Garage temperature", "state": "14.2 °C", "value": 14.2 })),
        ("POST", "/switch/relay/turn_on") => {
            r.store(true, Ordering::Relaxed);
            (200, "text/plain".into(), Vec::new())
        }
        ("POST", "/switch/relay/turn_off") => {
            r.store(false, Ordering::Relaxed);
            (200, "text/plain".into(), Vec::new())
        }
        _ => j(404, json!({})),
    });
    Ok((http_sim(h)?, relay))
}
