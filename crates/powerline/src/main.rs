//! throng-powerline: CLI for the experimental powerline fabric.

use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr, TcpListener};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;
use throng_powerline::coord;
use throng_powerline::node::{Node, NodeConfig};
use throng_powerline::registry::{CoordState, NodeState};
use throng_powerline::{fabric, iface, Medium};

const USAGE: &str = "throng-powerline (experimental): household wiring as a throng fabric

Simulator (no hardware):
  sim [--json]                          full demo: enrollment, discovery, links, compute, devices, faults
  mcp --sim                             MCP server (stdio) over the simulated home

Coordinator (machine with a wired NIC on powerline adapter A):
  coord-init (--iface <wired NIC> | --bind-ip <ip>) [--target <broadcast:7790>]... [--plc-iface <iface for plcstat>] [--name home]
  invite [--wait-s 600]                 print a single-use invite and wait for the node to join
  discover                              enrolled nodes on the powerline segment
  prove-link [--out report.json]        acceptance test: wired-only path, powerline adapters, node link, throughput, a verified job
  run <primes|pi_hits|hash_chain> <n> [--shards 16] [--spot 0.1]
  devices | device-call <node> <device> <action> | hub-tool <node> <hub> <tool> [json args]
  mcp                                   MCP server (stdio) for agents
  revoke <node>

Node (machine with a wired NIC on powerline adapter B):
  join <invite> --name <node> (--iface <wired NIC> | --bind-ip <ip>)
  node [--config node.json]             serve (foreground; Ctrl-C stops it)

Diagnostics:
  ifaces                                host interfaces and their medium
  fabric --plc-iface <iface>            HomePlug adapters via open-plc-utils plcstat -t

State: --dir <path> (default ~/.throng/powerline/{coord,node})";

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct CoordCfg {
    name: String,
    #[serde(default)]
    iface: Option<String>,
    #[serde(default)]
    bind_ip: Option<String>,
    #[serde(default)]
    targets: Vec<String>,
    #[serde(default)]
    plc_iface: Option<String>,
}

struct Args {
    pos: Vec<String>,
    opts: HashMap<String, Vec<String>>,
    flags: Vec<String>,
}

impl Args {
    fn parse() -> Args {
        let mut a = Args { pos: Vec::new(), opts: HashMap::new(), flags: Vec::new() };
        let v: Vec<String> = std::env::args().skip(1).collect();
        let mut i = 0;
        while i < v.len() {
            if let Some(k) = v[i].strip_prefix("--") {
                if matches!(k, "json" | "sim") {
                    a.flags.push(k.into());
                } else if let Some(val) = v.get(i + 1) {
                    a.opts.entry(k.into()).or_default().push(val.clone());
                    i += 1;
                }
            } else {
                a.pos.push(v[i].clone());
            }
            i += 1;
        }
        a
    }
    fn get(&self, k: &str) -> Option<String> {
        self.opts.get(k).and_then(|v| v.last().cloned())
    }
    fn flag(&self, k: &str) -> bool {
        self.flags.iter().any(|f| f == k)
    }
}

fn home() -> PathBuf {
    std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).map(PathBuf::from).unwrap_or_else(|| ".".into())
}

fn die(m: impl std::fmt::Display) -> ! {
    eprintln!("throng-powerline: {m}");
    std::process::exit(1)
}

fn ok<T, E: std::fmt::Display>(r: Result<T, E>) -> T {
    r.unwrap_or_else(|e| die(e))
}

fn coord_dir(a: &Args) -> PathBuf {
    a.get("dir").map(PathBuf::from).unwrap_or_else(|| home().join(".throng/powerline/coord"))
}
fn node_dir(a: &Args) -> PathBuf {
    a.get("dir").map(PathBuf::from).unwrap_or_else(|| home().join(".throng/powerline/node"))
}

fn load_coord(a: &Args) -> (CoordState, CoordCfg, IpAddr, Vec<SocketAddr>) {
    let dir = coord_dir(a);
    let cfg: CoordCfg = serde_json::from_slice(&std::fs::read(dir.join("coord.json")).unwrap_or_else(|_| die("no coordinator here: run coord-init"))).unwrap_or_else(|e| die(e));
    let src: IpAddr = match (&cfg.bind_ip, &cfg.iface) {
        (Some(ip), _) => ok(ip.parse()),
        (None, Some(i)) => ok(iface::powerline_bind(i)).1,
        _ => die("coord.json needs iface or bind_ip"),
    };
    let targets = cfg.targets.iter().map(|t| ok(t.parse::<SocketAddr>())).collect();
    (ok(CoordState::open(&dir, &cfg.name)), cfg, src, targets)
}

fn print(v: &serde_json::Value) {
    println!("{}", serde_json::to_string_pretty(v).unwrap());
}

fn main() {
    let a = Args::parse();
    let cmd = a.pos.first().cloned().unwrap_or_default();
    match cmd.as_str() {
        "sim" => {
            let r = ok(throng_powerline::demo::run(a.flag("json")));
            if a.flag("json") {
                print(&r);
            }
            let pass = r["all_links_on_powerline"] == json!(true)
                && r["rogue_discovered"] == json!(false)
                && r["job1"]["answer"] == json!("1270607")
                && !r["job1"]["spot_check_failures"].as_array().map(|v| v.is_empty()).unwrap_or(true);
            eprintln!("{}", if pass { "SIM PASS" } else { "SIM FAIL" });
            std::process::exit(if pass { 0 } else { 1 });
        }
        "ifaces" => print(&json!(iface::list())),
        "fabric" => print(&json!(ok(fabric::discover_hardware(&a.get("plc-iface").unwrap_or_else(|| die("--plc-iface <iface>")))))),
        "coord-init" => {
            let dir = coord_dir(&a);
            let cfg = CoordCfg {
                name: a.get("name").unwrap_or_else(|| "home".into()),
                iface: a.get("iface"),
                bind_ip: a.get("bind-ip"),
                targets: a.opts.get("target").cloned().unwrap_or_default(),
                plc_iface: a.get("plc-iface"),
            };
            if cfg.iface.is_none() && cfg.bind_ip.is_none() {
                die("give --iface <wired NIC on the powerline adapter> (or --bind-ip)");
            }
            if let Some(i) = &cfg.iface {
                ok(iface::powerline_bind(i));
            }
            ok(std::fs::create_dir_all(&dir));
            ok(std::fs::write(dir.join("coord.json"), serde_json::to_vec_pretty(&cfg).unwrap()));
            let st = ok(CoordState::open(&dir, &cfg.name));
            println!("coordinator {} ready in {} (key {})", cfg.name, dir.display(), st.id.short_id());
        }
        "invite" => {
            let (mut st, _cfg, src, _) = load_coord(&a);
            let l = ok(TcpListener::bind(SocketAddr::new(src, throng_powerline::JOIN_PORT)));
            let code = ok(st.invite(&l.local_addr().unwrap().to_string()));
            println!("{code}");
            eprintln!("waiting for the node to join on {} (single use)...", l.local_addr().unwrap());
            let joined = ok(coord::serve_joins(&mut st, &l, 1, Duration::from_secs(a.get("wait-s").and_then(|s| s.parse().ok()).unwrap_or(600))));
            if joined.is_empty() {
                die("no node joined before the invite listener closed");
            }
        }
        "join" => {
            let code = a.pos.get(1).cloned().unwrap_or_else(|| die("join <invite>"));
            let name = a.get("name").unwrap_or_else(|| die("--name <node>"));
            let dir = node_dir(&a);
            let mut st = ok(NodeState::open(&dir));
            let src: IpAddr = match (a.get("bind-ip"), a.get("iface")) {
                (Some(ip), _) => ok(ip.parse()),
                (None, Some(i)) => ok(iface::powerline_bind(&i)).1,
                _ => die("--iface <wired NIC on the powerline adapter> (or --bind-ip)"),
            };
            let rec = ok(coord::join(&mut st, &code, &name, Some(src)));
            let cfg = NodeConfig {
                name: name.clone(),
                iface: a.get("iface"),
                bind_ip: a.get("bind-ip"),
                port: throng_powerline::NODE_PORT,
                discovery_port: throng_powerline::DISCOVERY_PORT,
                advertise: None,
                hubs: Vec::new(),
                allow: throng_powerline::devices::default_allow(),
                sim: false,
                slots: None,
                sim_fault: None,
            };
            let p = dir.join("node.json");
            if !p.exists() {
                ok(std::fs::write(&p, serde_json::to_vec_pretty(&cfg).unwrap()));
            }
            println!("enrolled as {} with coordinator {}; config {} (add hubs and allow rules there)", rec.name, rec.coordinator, p.display());
        }
        "node" => {
            let dir = node_dir(&a);
            let p = a.get("config").map(PathBuf::from).unwrap_or_else(|| dir.join("node.json"));
            let cfg: NodeConfig = ok(serde_json::from_slice(&std::fs::read(&p).unwrap_or_else(|_| die(format!("{}: run join first", p.display())))));
            let st = ok(NodeState::open(&dir));
            let n = Arc::new(ok(Node::load(cfg, &st)));
            eprintln!("node {} serving on {}:{} (powerline side only); Ctrl-C stops it", n.cfg.name, ok(n.cfg.bind()), n.cfg.port);
            ok(n.serve(Arc::new(AtomicBool::new(false))));
        }
        "discover" => {
            let (st, _, src, t) = load_coord(&a);
            print(&json!(ok(coord::discover(&st, src, &t, Duration::from_secs(2)))));
        }
        "revoke" => {
            let dir = coord_dir(&a);
            let cfg: CoordCfg = serde_json::from_slice(&std::fs::read(dir.join("coord.json")).unwrap_or_default()).unwrap_or_default();
            let mut st = ok(CoordState::open(&dir, &cfg.name));
            println!("{}", ok(st.revoke(a.pos.get(1).map(String::as_str).unwrap_or(""))));
        }
        "run" | "devices" | "device-call" | "hub-tool" => {
            let (st, cfg, src, t) = load_coord(&a);
            let ctx = throng_powerline::mcp::Ctx::Real { coord: Box::new(st), src, targets: t, plc_iface: cfg.plc_iface };
            let p = |i: usize| a.pos.get(i).cloned().unwrap_or_default();
            let (tool, args) = match cmd.as_str() {
                "run" => (
                    "powerline_run",
                    json!({ "job": p(1), "n": p(2).parse::<u64>().unwrap_or(0), "shards": a.get("shards").and_then(|s| s.parse::<u64>().ok()).unwrap_or(16), "spot": a.get("spot").and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.1) }),
                ),
                "devices" => ("powerline_devices", json!({})),
                "device-call" => ("powerline_device_call", json!({ "node": p(1), "device": p(2), "action": p(3) })),
                _ => ("powerline_hub_tool", json!({ "node": p(1), "hub": p(2), "tool": p(3), "args": serde_json::from_str::<serde_json::Value>(&p(4)).unwrap_or(json!({})) })),
            };
            print(&ok(throng_powerline::mcp::call(&ctx, tool, &args)));
        }
        "mcp" => {
            let ctx = if a.flag("sim") {
                throng_powerline::mcp::Ctx::Sim(Box::new(ok(throng_powerline::demo::Home::build())))
            } else {
                let (st, cfg, src, t) = load_coord(&a);
                throng_powerline::mcp::Ctx::Real { coord: Box::new(st), src, targets: t, plc_iface: cfg.plc_iface }
            };
            throng_powerline::mcp::serve_stdio(ctx);
        }
        "prove-link" => prove_link(&a),
        _ => {
            eprintln!("{USAGE}");
            std::process::exit(if cmd.is_empty() || cmd == "help" { 0 } else { 2 });
        }
    }
}

/// The hardware acceptance test: does throng talk to a remote node over the
/// household wiring, without Wi-Fi?
fn prove_link(a: &Args) {
    let (st, cfg, src, targets) = load_coord(a);
    let mut checks: Vec<(String, bool, String)> = Vec::new();
    let local = iface::owner_of(&iface::list(), &src);
    let wired = local.as_ref().map(|i| i.medium == Medium::Wired).unwrap_or(false);
    checks.push(("coordinator link bound to a wired NIC (not Wi-Fi)".into(), wired, format!("{src} on {:?}", local.as_ref().map(|i| (&i.name, &i.medium)))));
    let fab = cfg.plc_iface.as_deref().map(fabric::discover_hardware);
    let fab_ok = matches!(&fab, Some(Ok(f)) if f.remotes().next().is_some());
    checks.push((
        "HomePlug adapters answer on the wiring (open-plc-utils)".into(),
        fab_ok,
        match &fab {
            Some(Ok(f)) => format!("{} adapters, PHY bottleneck {:?} Mbit/s", f.adapters.len(), f.bottleneck_mbps()),
            Some(Err(e)) => e.clone(),
            None => "plc_iface not set in coord.json".into(),
        },
    ));
    let found = coord::discover(&st, src, &targets, Duration::from_secs(2)).unwrap_or_default();
    checks.push(("enrolled node discovered over the segment".into(), !found.is_empty(), format!("{:?}", found.iter().map(|f| &f.name).collect::<Vec<_>>())));
    let mut nodes = Vec::new();
    for f in &found {
        match coord::connect(&st, src, f) {
            Ok(s) => {
                let node_wired = s.caps.link.medium == Medium::Wired;
                let behind = match &fab {
                    Some(Ok(fv)) => fv.adapter_for_host(&s.caps.link.mac).map(|ad| format!("behind adapter {} (PHY {:?}/{:?} Mbit/s)", ad.mac, ad.tx_mbps, ad.rx_mbps)),
                    _ => None,
                };
                let bench = s.bench(4 << 20).ok();
                let small = s.bench(64).ok();
                let mut links = HashMap::new();
                links.insert(s.name.clone(), bench.map(|b| b.1).unwrap_or(10.0));
                let job = coord::run_job(&st, std::slice::from_ref(&s), &links, "primes", 10_000_000, 8, 0.25);
                let job_ok = job.as_ref().map(|j| j.answer == "664579" && j.spot_check_failures.is_empty()).unwrap_or(false);
                checks.push((format!("{}: node's end of the link is wired", s.name), node_wired, format!("{} {:?} {}", s.caps.link.iface, s.caps.link.medium, s.caps.link.mac)));
                checks.push((format!("{}: node NIC sits behind a powerline adapter", s.name), behind.is_some(), behind.clone().unwrap_or_else(|| "not matched (needs open-plc-utils)".into())));
                checks.push((
                    format!("{}: verified distributed job over the link", s.name),
                    job_ok,
                    job.as_ref().map(|j| format!("primes < 1e7 = {} in {} ms", j.answer, j.wall_ms)).unwrap_or_else(|e| e.clone()),
                ));
                nodes.push(json!({ "node": s.name, "caps": s.caps, "goodput_mbps_4mib": bench.map(|b| b.1), "rtt_64b_ms": small.map(|b| b.0), "powerline_adapter": behind }));
                s.close();
            }
            Err(e) => checks.push((format!("{}: link", f.name), false, e)),
        }
    }
    let pass = checks.iter().all(|c| c.1);
    let report = json!({
        "verdict": if pass { "PASS: throng reached the node over the household wiring on wired NICs only" } else { "FAIL" },
        "at": throng_swarmnet::now_s(),
        "checks": checks.iter().map(|(n, ok, d)| json!({ "check": n, "ok": ok, "detail": d })).collect::<Vec<_>>(),
        "fabric": fab.and_then(|f| f.ok()),
        "nodes": nodes,
    });
    for (n, ok, d) in &checks {
        eprintln!("[{}] {n}: {d}", if *ok { "PASS" } else { "FAIL" });
    }
    if let Some(p) = a.get("out") {
        ok(std::fs::write(p, serde_json::to_vec_pretty(&report).unwrap()));
    }
    print(&report);
    std::process::exit(if pass { 0 } else { 1 });
}
