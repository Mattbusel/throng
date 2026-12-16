//! The end-to-end simulator demo (`throng-powerline sim`): a home whose
//! nodes talk only over simulated powerline channels, with real enrollment,
//! real Noise links, real compute, and simulated Home Assistant and ESPHome.

use crate::coord::{self, Found, Session};
use crate::devices::{AllowRule, HubConfig};
use crate::node::{Node, NodeConfig};
use crate::registry::{CoordState, NodeState};
use crate::sim::{self, Channel, ChannelSpec};
use crate::{Medium, PlMsg};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr, TcpListener, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

fn free_tcp() -> u16 {
    TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}
fn free_udp() -> u16 {
    UdpSocket::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

struct SimNode {
    name: &'static str,
    spec: ChannelSpec,
    hubs: Vec<HubConfig>,
    allow: Vec<AllowRule>,
    fault: Option<&'static str>,
}

fn spec(phy: f64, eff: f64, ow: f64, noise: f64, stall: f64) -> ChannelSpec {
    ChannelSpec { phy_mbps: phy, efficiency: eff, one_way_ms: ow, noise_p: noise, noise_stall_ms: stall }
}

pub struct Home {
    pub coord: CoordState,
    pub src: IpAddr,
    pub targets: Vec<SocketAddr>,
    pub channels: HashMap<String, Channel>,
    pub fabric: crate::fabric::FabricView,
    pub stop: Arc<AtomicBool>,
    pub ha_states: sim::HaStates,
    pub esp_relay: Arc<AtomicBool>,
    dir: std::path::PathBuf,
    _servers: Vec<sim::HttpSim>,
}

impl Drop for Home {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        std::fs::remove_dir_all(&self.dir).ok();
    }
}

impl Home {
    /// Build the simulated home: hubs, coordinator, four enrolled nodes, one rogue.
    pub fn build() -> Result<Home, String> {
        let dir = std::env::temp_dir().join(format!("throng-powerline-sim-{}", crate::rid()));
        let token = crate::rid();
        let (ha, ha_states) = sim::home_assistant(&token).map_err(|e| e.to_string())?;
        let (esp, esp_relay) = sim::esphome().map_err(|e| e.to_string())?;
        let hub = |kind: &str, name: &str, url: String| HubConfig { kind: kind.into(), name: name.into(), url, token_env: None, token: Some(token.clone()), entities: Vec::new() };
        let nodes = vec![
            SimNode {
                name: "kitchen",
                spec: spec(480.0, 0.5, 1.5, 0.002, 8.0),
                hubs: vec![hub("home_assistant", "ha", ha.url.clone()), hub("home_assistant_mcp", "ha-mcp", format!("{}/api/mcp", ha.url))],
                allow: vec![
                    AllowRule { device: "*".into(), actions: vec!["read".into()] },
                    AllowRule { device: "ha:light.*".into(), actions: vec!["turn_on".into(), "turn_off".into()] },
                    AllowRule { device: "ha-mcp:*".into(), actions: vec!["tool:Hass*".into(), "tool:GetLiveContext".into()] },
                ],
                fault: None,
            },
            SimNode {
                name: "garage",
                spec: spec(160.0, 0.45, 3.0, 0.01, 25.0),
                hubs: vec![HubConfig {
                    kind: "esphome".into(),
                    name: "esp".into(),
                    url: esp.url.clone(),
                    token_env: None,
                    token: None,
                    entities: vec!["switch/relay".into(), "sensor/temperature".into()],
                }],
                allow: crate::devices::default_allow(),
                fault: None,
            },
            SimNode { name: "attic", spec: spec(300.0, 0.5, 2.0, 0.004, 12.0), hubs: Vec::new(), allow: crate::devices::default_allow(), fault: None },
            SimNode { name: "basement", spec: spec(250.0, 0.5, 2.0, 0.004, 12.0), hubs: Vec::new(), allow: crate::devices::default_allow(), fault: Some("wrong_answers") },
        ];
        let mut coord = CoordState::open(&dir.join("coord"), "home").map_err(|e| e.to_string())?;
        let stop = Arc::new(AtomicBool::new(false));
        let mut channels = HashMap::new();
        let mut targets = Vec::new();
        for n in &nodes {
            // Enroll over a powerline channel in front of the join listener.
            let jl = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
            let jchan = Channel::start(jl.local_addr().unwrap(), n.spec.clone(), 7).map_err(|e| e.to_string())?;
            let invite = coord.invite(&jchan.addr.to_string()).map_err(|e| e.to_string())?;
            let ndir = dir.join(n.name);
            let name = n.name.to_string();
            let joiner = std::thread::spawn(move || {
                let mut st = NodeState::open(&ndir).map_err(|e| e.to_string())?;
                coord::join(&mut st, &invite, &name, Some("127.0.0.1".parse().unwrap()))
            });
            let joined = coord::serve_joins(&mut coord, &jl, 1, Duration::from_secs(20))?;
            joiner.join().map_err(|_| "join thread panicked")??;
            if joined.len() != 1 {
                return Err(format!("{} did not join", n.name));
            }
            // Start the node behind its own channel.
            let (port, uport) = (free_tcp(), free_udp());
            let chan = Channel::start(SocketAddr::from(([127, 0, 0, 1], port)), n.spec.clone(), n.name.len() as u64).map_err(|e| e.to_string())?;
            let cfg = NodeConfig {
                name: n.name.into(),
                iface: None,
                bind_ip: Some("127.0.0.1".into()),
                port,
                discovery_port: uport,
                advertise: Some(chan.addr.to_string()),
                hubs: n.hubs.clone(),
                allow: n.allow.clone(),
                sim: true,
                slots: Some(2),
                sim_fault: n.fault.map(String::from),
            };
            let st = NodeState::open(&dir.join(n.name)).map_err(|e| e.to_string())?;
            let node = Arc::new(Node::load(cfg, &st)?);
            let s2 = stop.clone();
            std::thread::spawn(move || node.serve(s2));
            targets.push(SocketAddr::from(([127, 0, 0, 1], uport)));
            channels.insert(n.name.to_string(), chan);
        }
        // A rogue node: enrolled with the neighbor's coordinator, plugged into the same wiring.
        let mut neighbor = CoordState::open(&dir.join("neighbor"), "neighbor").map_err(|e| e.to_string())?;
        let jl = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
        let inv = neighbor.invite(&jl.local_addr().unwrap().to_string()).map_err(|e| e.to_string())?;
        let rdir = dir.join("rogue");
        let rj = std::thread::spawn(move || {
            let mut st = NodeState::open(&rdir).map_err(|e| e.to_string())?;
            coord::join(&mut st, &inv, "rogue", None)
        });
        coord::serve_joins(&mut neighbor, &jl, 1, Duration::from_secs(20))?;
        rj.join().map_err(|_| "rogue join panicked")??;
        let (rp, ru) = (free_tcp(), free_udp());
        let rcfg = NodeConfig {
            name: "rogue".into(),
            iface: None,
            bind_ip: Some("127.0.0.1".into()),
            port: rp,
            discovery_port: ru,
            advertise: None,
            hubs: Vec::new(),
            allow: crate::devices::default_allow(),
            sim: true,
            slots: Some(1),
            sim_fault: None,
        };
        let rnode = Arc::new(Node::load(rcfg, &NodeState::open(&dir.join("rogue")).map_err(|e| e.to_string())?)?);
        let s2 = stop.clone();
        std::thread::spawn(move || rnode.serve(s2));
        targets.push(SocketAddr::from(([127, 0, 0, 1], ru)));
        std::thread::sleep(Duration::from_millis(150));
        let fab = sim::fabric(&nodes.iter().map(|n| (n.name.to_string(), &n.spec)).collect::<Vec<_>>());
        Ok(Home { coord, src: "127.0.0.1".parse().unwrap(), targets, channels, fabric: fab, stop, ha_states, esp_relay, dir, _servers: vec![ha, esp] })
    }

    pub fn discover(&self) -> Result<Vec<Found>, String> {
        coord::discover(&self.coord, self.src, &self.targets, Duration::from_millis(800))
    }

    pub fn connect_all(&self) -> Result<Vec<Session>, String> {
        self.discover()?.iter().map(|f| coord::connect(&self.coord, self.src, f)).collect()
    }
}

/// Run the whole demo; returns the report (and prints progress on stderr).
pub fn run(quiet: bool) -> Result<Value, String> {
    let say = |s: String| {
        if !quiet {
            eprintln!("{s}");
        }
    };
    let home = Home::build()?;
    say(format!("fabric (simulated plcstat): {} adapters, bottleneck {} Mbit/s PHY", home.fabric.adapters.len(), home.fabric.bottleneck_mbps().unwrap_or(0)));
    let found = home.discover()?;
    let names: Vec<&str> = found.iter().map(|f| f.name.as_str()).collect();
    say(format!("discovered enrolled nodes: {names:?} (rogue node on the same wiring stayed silent)"));
    let sessions: Vec<Session> = found.iter().map(|f| coord::connect(&home.coord, home.src, f)).collect::<Result<_, _>>()?;
    let mut links = HashMap::new();
    let mut link_rows = Vec::new();
    for s in &sessions {
        let (rtt, mbps) = s.bench(1 << 20)?;
        let (rtt_small, _) = s.bench(64)?;
        say(format!(
            "  {:<9} link {:?} via {} | 64 B round trip {:.1} ms | 1 MiB echo {:.0} Mbit/s (channel goodput {:.0})",
            s.name,
            s.caps.link.medium,
            s.caps.link.iface,
            rtt_small,
            mbps,
            home.channels[&s.name].spec.goodput_mbps()
        ));
        links.insert(s.name.clone(), mbps);
        link_rows.push(json!({ "node": s.name, "medium": s.caps.link.medium, "iface": s.caps.link.iface, "rtt_64b_ms": rtt_small, "rtt_1mib_ms": rtt, "goodput_mbps": mbps, "cores": s.caps.host.cores, "slots": s.caps.host.slots, "kernels": s.caps.kernels, "hubs": s.caps.hubs, "devices": s.caps.devices }));
    }
    // Job 1: primes below 20,000,000 with a lying node in the swarm.
    let j1 = coord::run_job(&home.coord, &sessions, &links, "primes", 20_000_000, 40, 0.1)?;
    say(format!("job 1 primes < 2e7 = {} (expected 1270607) in {} ms; done by {:?}; caught lying: {:?}; reassigned {}", j1.answer, j1.wall_ms, j1.done_by, j1.spot_check_failures, j1.reassigned));
    let caught: Vec<String> = j1.spot_check_failures.iter().map(|f| f.split(' ').next().unwrap_or("").to_string()).collect();
    let honest: Vec<Session> = sessions.into_iter().filter(|s| !caught.contains(&s.name)).collect();
    // Job 2: Monte Carlo pi while the attic adapter is pulled out of the wall mid-job.
    let attic = &home.channels["attic"];
    let unplug_at = Duration::from_millis(120);
    std::thread::scope(|sc| -> Result<Value, String> {
        sc.spawn(|| {
            std::thread::sleep(unplug_at);
            attic.unplug();
        });
        let j2 = coord::run_job(&home.coord, &honest, &links, "pi_hits", 24_000_000, 48, 0.1)?;
        say(format!("job 2 pi ~ {} in {} ms with attic unplugged at {} ms; done by {:?}; reassigned {}", j2.answer, j2.wall_ms, unplug_at.as_millis(), j2.done_by, j2.reassigned));
        // Devices.
        let kitchen = honest.iter().find(|s| s.name == "kitchen").ok_or("kitchen missing")?;
        let garage = honest.iter().find(|s| s.name == "garage").ok_or("garage missing")?;
        let t = Duration::from_secs(10);
        let list = |s: &Session| match s.request(&PlMsg::Devices, t) {
            Ok(PlMsg::DeviceList { devices, tools }) => {
                json!({ "devices": devices.iter().map(|d| json!({"id": d.id, "state": d.state})).collect::<Vec<_>>(), "tools": tools.iter().map(|t| t["name"].clone()).collect::<Vec<_>>() })
            }
            other => json!({ "error": format!("{other:?}") }),
        };
        let call = |s: &Session, m: PlMsg| match s.request(&m, t) {
            Ok(PlMsg::DeviceResult { ok, detail }) => json!({ "ok": ok, "detail": detail }),
            other => json!({ "ok": false, "detail": format!("{other:?}") }),
        };
        let kl = list(kitchen);
        let gl = list(garage);
        let on = call(kitchen, PlMsg::DeviceCall { id: "ha:light.kitchen".into(), action: "turn_on".into(), args: Value::Null });
        let porch = call(kitchen, PlMsg::ToolCall { hub: "ha-mcp".into(), tool: "HassTurnOff".into(), args: json!({ "name": "Porch light" }) });
        let unlock = call(kitchen, PlMsg::DeviceCall { id: "ha:lock.front_door".into(), action: "unlock".into(), args: Value::Null });
        let relay = call(garage, PlMsg::DeviceCall { id: "esp:switch/relay".into(), action: "turn_on".into(), args: Value::Null });
        let st = home.ha_states.lock().unwrap().clone();
        let after = json!({ "light.kitchen": st["light.kitchen"]["state"], "light.porch": st["light.porch"]["state"], "lock.front_door": st["lock.front_door"]["state"], "esp:switch/relay": if home.esp_relay.load(Ordering::Relaxed) { "ON" } else { "OFF" } });
        say(format!(
            "devices: kitchen light on -> {}, porch off via HA MCP -> {}, front door unlock -> {} (policy), garage relay -> {} (read-only node); states now {after}",
            on["ok"], porch["ok"], unlock["ok"], relay["ok"]
        ));
        for s in &honest {
            s.close();
        }
        let wifi_free = link_rows.iter().all(|r| r["medium"] == json!(Medium::SimPowerline));
        Ok(json!({
            "fabric": home.fabric,
            "discovered": names,
            "rogue_discovered": names.contains(&"rogue"),
            "links": link_rows,
            "all_links_on_powerline": wifi_free,
            "job1": j1,
            "job2": j2,
            "devices": { "kitchen": kl, "garage": gl, "kitchen_light_on": on, "porch_off_via_mcp": porch, "front_door_unlock": unlock, "garage_relay_on": relay, "states_after": after },
        }))
    })
}
