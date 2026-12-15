//! What only the router sees: interface throughput, connection tracking,
//! DHCP leases, ARP, and per-station Wi-Fi signal and bitrate from hostapd
//! over ubus. The dispatcher uses it to rank workers (a worker on a weak
//! Wi-Fi link ranks lower); the status API reports it.

use crate::core::Core;
use serde::Serialize;
use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Clone, Debug, Default, Serialize)]
pub struct IfRate {
    pub name: String,
    pub rx_bps: f64,
    pub tx_bps: f64,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Station {
    pub signal: Option<i64>,
    pub rx_rate_kbps: Option<u64>,
    pub tx_rate_kbps: Option<u64>,
    pub iface: String,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct LinkInfo {
    /// wifi | lan | remote
    pub kind: String,
    pub mac: Option<String>,
    pub hostname: Option<String>,
    pub signal: Option<i64>,
    pub tx_rate_kbps: Option<u64>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Net {
    pub sampled_at: u64,
    pub ifaces: Vec<IfRate>,
    pub load1: f64,
    pub mem_total_mb: u64,
    pub mem_avail_mb: u64,
    pub rss_kb: u64,
    pub cpu_pct: f64,
    pub threads: u64,
    pub conntrack: Option<u64>,
    pub conntrack_max: Option<u64>,
    pub stations: HashMap<String, Station>,
    pub leases: HashMap<String, (String, String)>,
    pub arp: HashMap<String, String>,
    pub ubus: bool,
}

impl Net {
    pub fn link_info(&self, ip: &str) -> Option<LinkInfo> {
        if ip.is_empty() {
            return None;
        }
        let mac = self.arp.get(ip).cloned().or_else(|| self.leases.get(ip).map(|l| l.0.clone()));
        let host = self.leases.get(ip).map(|l| l.1.clone());
        match &mac {
            None => Some(LinkInfo { kind: "remote".into(), ..Default::default() }),
            Some(m) => {
                let st = self.stations.get(&m.to_ascii_lowercase());
                Some(LinkInfo {
                    kind: if st.is_some() { "wifi" } else { "lan" }.into(),
                    mac: mac.clone(),
                    hostname: host,
                    signal: st.and_then(|s| s.signal),
                    tx_rate_kbps: st.and_then(|s| s.tx_rate_kbps),
                })
            }
        }
    }
}

fn read(p: &str) -> String {
    std::fs::read_to_string(p).unwrap_or_default()
}

fn dev_counters() -> Vec<(String, u64, u64)> {
    read("/proc/net/dev")
        .lines()
        .skip(2)
        .filter_map(|l| {
            let (n, rest) = l.split_once(':')?;
            let f: Vec<u64> = rest.split_whitespace().filter_map(|x| x.parse().ok()).collect();
            Some((n.trim().to_string(), *f.first()?, *f.get(8)?))
        })
        .collect()
}

fn self_cpu_ticks() -> u64 {
    let s = read("/proc/self/stat");
    // Fields after the ")" of the command name; utime and stime are 14 and 15.
    let rest = s.rsplit_once(')').map(|x| x.1).unwrap_or("");
    let f: Vec<&str> = rest.split_whitespace().collect();
    f.get(11).and_then(|x| x.parse::<u64>().ok()).unwrap_or(0) + f.get(12).and_then(|x| x.parse::<u64>().ok()).unwrap_or(0)
}

fn status_field(k: &str) -> u64 {
    read("/proc/self/status").lines().find(|l| l.starts_with(k)).and_then(|l| l.split_whitespace().nth(1)).and_then(|v| v.parse().ok()).unwrap_or(0)
}

fn ubus_json(args: &[&str]) -> Option<serde_json::Value> {
    let out = std::process::Command::new("ubus").args(args).stderr(std::process::Stdio::null()).output().ok()?;
    if !out.status.success() {
        return None;
    }
    serde_json::from_slice(&out.stdout).ok()
}

fn stations() -> (bool, HashMap<String, Station>) {
    let mut m = HashMap::new();
    let Ok(out) = std::process::Command::new("ubus").arg("list").arg("hostapd.*").stderr(std::process::Stdio::null()).output() else { return (false, m) };
    for obj in String::from_utf8_lossy(&out.stdout).lines() {
        let obj = obj.trim();
        if obj.is_empty() {
            continue;
        }
        let Some(v) = ubus_json(&["call", obj, "get_clients"]) else { continue };
        for (mac, c) in v["clients"].as_object().into_iter().flatten() {
            m.insert(
                mac.to_ascii_lowercase(),
                Station { signal: c["signal"].as_i64(), rx_rate_kbps: c["rate"]["rx"].as_u64(), tx_rate_kbps: c["rate"]["tx"].as_u64(), iface: obj.trim_start_matches("hostapd.").to_string() },
            );
        }
    }
    (true, m)
}

/// Sample every 5 s (Wi-Fi and leases every 30 s) until stop.
pub fn monitor(core: Arc<Core>) {
    let mut prev: HashMap<String, (u64, u64)> = HashMap::new();
    let mut prev_t = Instant::now();
    let mut prev_cpu = self_cpu_ticks();
    let mut n = 0u64;
    while !core.stop.load(Ordering::Relaxed) {
        let now = Instant::now();
        let dt = now.duration_since(prev_t).as_secs_f64().max(0.001);
        let counters = dev_counters();
        let mut ifaces = vec![];
        for (name, rx, tx) in &counters {
            let (prx, ptx) = prev.get(name).copied().unwrap_or((*rx, *tx));
            ifaces.push(IfRate { name: name.clone(), rx_bps: (rx.saturating_sub(prx)) as f64 * 8.0 / dt, tx_bps: (tx.saturating_sub(ptx)) as f64 * 8.0 / dt, rx_bytes: *rx, tx_bytes: *tx });
            prev.insert(name.clone(), (*rx, *tx));
        }
        let cpu = self_cpu_ticks();
        let cpu_pct = (cpu.saturating_sub(prev_cpu)) as f64 / 100.0 / dt * 100.0;
        prev_cpu = cpu;
        prev_t = now;
        let (mem, avail) = throng_swarmnet::caps::memory_mb();
        let ct = read("/proc/sys/net/netfilter/nf_conntrack_count").trim().parse().ok();
        let ctm = read("/proc/sys/net/netfilter/nf_conntrack_max").trim().parse().ok();
        let slow = if n % 6 == 0 {
            let (ubus, st) = stations();
            let leases: HashMap<String, (String, String)> = read("/tmp/dhcp.leases")
                .lines()
                .filter_map(|l| {
                    let f: Vec<&str> = l.split_whitespace().collect();
                    Some((f.get(2)?.to_string(), (f.get(1)?.to_ascii_lowercase(), f.get(3).unwrap_or(&"*").to_string())))
                })
                .collect();
            let arp: HashMap<String, String> = read("/proc/net/arp")
                .lines()
                .skip(1)
                .filter_map(|l| {
                    let f: Vec<&str> = l.split_whitespace().collect();
                    (f.get(3)? != &"00:00:00:00:00:00").then(|| (f[0].to_string(), f[3].to_ascii_lowercase()))
                })
                .collect();
            Some((ubus, st, leases, arp))
        } else {
            None
        };
        {
            let mut net = core.net.lock().unwrap();
            net.sampled_at = throng_swarmnet::now_s();
            net.ifaces = ifaces;
            net.load1 = throng_swarmnet::caps::load1();
            net.mem_total_mb = mem;
            net.mem_avail_mb = avail;
            net.rss_kb = status_field("VmRSS:");
            net.threads = status_field("Threads:");
            net.cpu_pct = cpu_pct;
            net.conntrack = ct;
            net.conntrack_max = ctm;
            if let Some((ubus, st, leases, arp)) = slow {
                net.ubus = ubus;
                net.stations = st;
                net.leases = leases;
                net.arp = arp;
            }
        }
        n += 1;
        std::thread::sleep(Duration::from_secs(5));
    }
}
