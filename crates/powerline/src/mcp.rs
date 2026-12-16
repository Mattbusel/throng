//! The physical-device MCP interface: an MCP server (stdio, JSON-RPC 2.0)
//! that lets any agent see the powerline fabric, find enrolled nodes, run
//! distributed compute and act on devices, all through the node allow lists.

use crate::coord::{self, Session};
use crate::registry::CoordState;
use crate::PlMsg;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

/// Where the tools act: the simulator, or a real coordinator.
pub enum Ctx {
    Sim(Box<crate::demo::Home>),
    Real { coord: Box<CoordState>, src: IpAddr, targets: Vec<SocketAddr>, plc_iface: Option<String> },
}

impl Ctx {
    fn coord(&self) -> &CoordState {
        match self {
            Ctx::Sim(h) => &h.coord,
            Ctx::Real { coord, .. } => coord,
        }
    }
    fn src(&self) -> IpAddr {
        match self {
            Ctx::Sim(h) => h.src,
            Ctx::Real { src, .. } => *src,
        }
    }
    fn targets(&self) -> &[SocketAddr] {
        match self {
            Ctx::Sim(h) => &h.targets,
            Ctx::Real { targets, .. } => targets,
        }
    }
    fn sessions(&self, only: Option<&str>) -> Result<Vec<Session>, String> {
        let found = coord::discover(self.coord(), self.src(), self.targets(), Duration::from_millis(800))?;
        found.iter().filter(|f| only.map(|o| o == f.name).unwrap_or(true)).map(|f| coord::connect(self.coord(), self.src(), f)).collect()
    }
}

pub fn tools() -> Value {
    let obj = |props: Value, req: &[&str]| json!({ "type": "object", "properties": props, "required": req });
    json!([
        { "name": "powerline_fabric", "description": "HomePlug adapters on the household wiring and the PHY rates between them (open-plc-utils plcstat, or the simulator).", "inputSchema": obj(json!({}), &[]) },
        { "name": "powerline_nodes", "description": "Discover enrolled throng nodes on the powerline segment and their registered capabilities (cores, slots, link medium, kernels, device hubs).", "inputSchema": obj(json!({}), &[]) },
        { "name": "powerline_bench", "description": "Measure the powerline link to a node: round trip and goodput.", "inputSchema": obj(json!({ "node": { "type": "string" }, "bytes": { "type": "integer", "default": 1048576 } }), &["node"]) },
        { "name": "powerline_run", "description": "Run a distributed compute job across the enrolled nodes (primes: count primes below n; pi_hits: Monte Carlo pi with n samples; hash_chain: n blake3 rounds per shard). Results are signed per node and spot-checked.", "inputSchema": obj(json!({ "job": { "type": "string", "enum": ["primes", "pi_hits", "hash_chain"] }, "n": { "type": "integer" }, "shards": { "type": "integer", "default": 16 }, "spot": { "type": "number", "default": 0.1 } }), &["job", "n"]) },
        { "name": "powerline_devices", "description": "Physical devices and hub tools (Home Assistant, ESPHome) each node exposes, as its allow list permits.", "inputSchema": obj(json!({ "node": { "type": "string" } }), &[]) },
        { "name": "powerline_device_call", "description": "Act on a device through the node that fronts it (turn_on, turn_off, toggle, ...). The node's allow list decides.", "inputSchema": obj(json!({ "node": { "type": "string" }, "device": { "type": "string" }, "action": { "type": "string" } }), &["node", "device", "action"]) },
        { "name": "powerline_hub_tool", "description": "Call an MCP tool on a node's Home Assistant MCP hub (e.g. HassTurnOn {name}).", "inputSchema": obj(json!({ "node": { "type": "string" }, "hub": { "type": "string" }, "tool": { "type": "string" }, "args": { "type": "object" } }), &["node", "hub", "tool"]) }
    ])
}

pub fn call(ctx: &Ctx, name: &str, a: &Value) -> Result<Value, String> {
    let s = |k: &str| a[k].as_str().map(String::from).ok_or_else(|| format!("missing {k}"));
    let t = Duration::from_secs(15);
    let reply = |sess: &Session, m: PlMsg| -> Result<Value, String> {
        match sess.request(&m, t)? {
            PlMsg::DeviceResult { ok, detail } => Ok(json!({ "ok": ok, "detail": detail })),
            PlMsg::DeviceList { devices, tools } => Ok(json!({ "devices": devices, "tools": tools })),
            other => Err(format!("unexpected reply {other:?}")),
        }
    };
    let close = |v: Vec<Session>| v.iter().for_each(Session::close);
    match name {
        "powerline_fabric" => match ctx {
            Ctx::Sim(h) => Ok(serde_json::to_value(&h.fabric).unwrap()),
            Ctx::Real { plc_iface, .. } => crate::fabric::discover_hardware(plc_iface.as_deref().ok_or("set plc_iface in coord.json")?).map(|f| serde_json::to_value(f).unwrap()),
        },
        "powerline_nodes" => {
            let v = ctx.sessions(None)?;
            let out = json!(v.iter().map(|x| &x.caps).collect::<Vec<_>>());
            close(v);
            Ok(out)
        }
        "powerline_bench" => {
            let v = ctx.sessions(Some(&s("node")?))?;
            let x = v.first().ok_or("node not found")?;
            let (rtt, mbps) = x.bench(a["bytes"].as_u64().unwrap_or(1 << 20) as usize)?;
            close(v);
            Ok(json!({ "round_trip_ms": rtt, "goodput_mbps": mbps }))
        }
        "powerline_run" => {
            let v = ctx.sessions(None)?;
            let mut links = HashMap::new();
            for x in &v {
                links.insert(x.name.clone(), x.bench(256 << 10).map(|r| r.1).unwrap_or(10.0));
            }
            let r = coord::run_job(ctx.coord(), &v, &links, &s("job")?, a["n"].as_u64().ok_or("missing n")?, a["shards"].as_u64().unwrap_or(16) as usize, a["spot"].as_f64().unwrap_or(0.1));
            close(v);
            let mut r = serde_json::to_value(r?).unwrap();
            r.as_object_mut().unwrap().remove("records");
            Ok(r)
        }
        "powerline_devices" => {
            let only = a["node"].as_str();
            let v = ctx.sessions(only)?;
            let mut out = serde_json::Map::new();
            for x in &v {
                out.insert(x.name.clone(), reply(x, PlMsg::Devices).unwrap_or_else(|e| json!({ "error": e })));
            }
            close(v);
            Ok(Value::Object(out))
        }
        "powerline_device_call" => {
            let v = ctx.sessions(Some(&s("node")?))?;
            let r = reply(v.first().ok_or("node not found")?, PlMsg::DeviceCall { id: s("device")?, action: s("action")?, args: Value::Null });
            close(v);
            r
        }
        "powerline_hub_tool" => {
            let v = ctx.sessions(Some(&s("node")?))?;
            let r = reply(v.first().ok_or("node not found")?, PlMsg::ToolCall { hub: s("hub")?, tool: s("tool")?, args: a["args"].clone() });
            close(v);
            r
        }
        _ => Err(format!("unknown tool {name}")),
    }
}

/// Handle one JSON-RPC message; None for notifications.
pub fn handle(ctx: &Ctx, m: &Value) -> Option<Value> {
    let id = m.get("id")?.clone();
    let method = m["method"].as_str().unwrap_or("");
    let result = match method {
        "initialize" => {
            json!({ "protocolVersion": m["params"]["protocolVersion"].as_str().unwrap_or("2025-03-26"), "capabilities": { "tools": {} }, "serverInfo": { "name": "throng-powerline", "version": env!("CARGO_PKG_VERSION") } })
        }
        "ping" => json!({}),
        "tools/list" => json!({ "tools": tools() }),
        "tools/call" => {
            let name = m["params"]["name"].as_str().unwrap_or("");
            match call(ctx, name, &m["params"]["arguments"]) {
                Ok(v) => {
                    let sc = if v.is_object() { v.clone() } else { json!({ "result": v }) };
                    json!({ "content": [{ "type": "text", "text": serde_json::to_string_pretty(&v).unwrap() }], "structuredContent": sc })
                }
                Err(e) => json!({ "isError": true, "content": [{ "type": "text", "text": e }] }),
            }
        }
        _ => return Some(json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32601, "message": format!("unknown method {method}") } })),
    };
    Some(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
}

/// Serve MCP over stdio until stdin closes.
pub fn serve_stdio(ctx: Ctx) {
    let stdin = std::io::stdin();
    let mut out = std::io::stdout();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let Ok(m) = serde_json::from_str::<Value>(&line) else { continue };
        if let Some(r) = handle(&ctx, &m) {
            let _ = writeln!(out, "{}", serde_json::to_string(&r).unwrap());
            let _ = out.flush();
        }
    }
}
