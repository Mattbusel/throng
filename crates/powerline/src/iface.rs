//! Host interfaces: which NIC a link runs over, and whether it is wired.
//!
//! A powerline adapter presents itself to the host as plain 802.3 Ethernet.
//! Binding links to that NIC's address (and refusing wireless ones) is what
//! keeps a "powerline" link from silently running over Wi-Fi.

use crate::{LinkInfo, Medium};
use serde::{Deserialize, Serialize};
use std::net::IpAddr;
use std::process::Command;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Iface {
    pub name: String,
    pub ips: Vec<String>,
    pub mac: String,
    pub medium: Medium,
    pub up: bool,
}

/// Interfaces of this host with their medium.
pub fn list() -> Vec<Iface> {
    if cfg!(windows) {
        windows()
    } else {
        linux()
    }
}

fn windows() -> Vec<Iface> {
    let ps = "Get-NetAdapter | ForEach-Object { $a=$_; [pscustomobject]@{ name=$a.Name; mac=$a.MacAddress; media=[string]$a.PhysicalMediaType; up=($a.Status -eq 'Up'); ips=@(Get-NetIPAddress -InterfaceIndex $a.ifIndex -AddressFamily IPv4 -ErrorAction SilentlyContinue | ForEach-Object { $_.IPAddress }) } } | ConvertTo-Json -Depth 3";
    let out = match Command::new("powershell").args(["-NoProfile", "-NonInteractive", "-Command", ps]).output() {
        Ok(o) => o.stdout,
        Err(_) => return Vec::new(),
    };
    let v: serde_json::Value = serde_json::from_slice(&out).unwrap_or(serde_json::Value::Null);
    let arr = match v {
        serde_json::Value::Array(a) => a,
        serde_json::Value::Object(_) => vec![v],
        _ => Vec::new(),
    };
    arr.iter()
        .map(|a| {
            let media = a["media"].as_str().unwrap_or("");
            let name = a["name"].as_str().unwrap_or("").to_string();
            let medium = if media.contains("802.11") {
                Medium::Wireless
            } else if media.contains("802.3") {
                Medium::Wired
            } else {
                Medium::Unknown
            };
            let ips = match &a["ips"] {
                serde_json::Value::Array(x) => x.iter().filter_map(|i| i.as_str().map(String::from)).collect(),
                serde_json::Value::String(s) => vec![s.clone()],
                _ => Vec::new(),
            };
            Iface { name, ips, mac: crate::fabric::norm_mac(a["mac"].as_str().unwrap_or("")), medium, up: a["up"].as_bool().unwrap_or(false) }
        })
        .collect()
}

fn linux() -> Vec<Iface> {
    let mut v = Vec::new();
    let Ok(rd) = std::fs::read_dir("/sys/class/net") else { return v };
    // IPv4 addresses per interface from `ip -4 -o addr` (iproute2 / busybox on OpenWrt).
    let addrs = Command::new("ip").args(["-4", "-o", "addr"]).output().map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let p = e.path();
        let medium = if name == "lo" {
            Medium::Loopback
        } else if p.join("wireless").exists() || p.join("phy80211").exists() {
            Medium::Wireless
        } else if std::fs::read_to_string(p.join("type")).map(|t| t.trim() == "1").unwrap_or(false) && p.join("device").exists() {
            Medium::Wired
        } else {
            Medium::Unknown
        };
        let up = std::fs::read_to_string(p.join("operstate")).map(|s| s.trim() == "up").unwrap_or(false);
        let mac = std::fs::read_to_string(p.join("address")).unwrap_or_default().trim().to_string();
        let ips =
            addrs.lines().filter(|l| l.split_whitespace().nth(1) == Some(name.as_str())).filter_map(|l| l.split_whitespace().nth(3).and_then(|c| c.split('/').next()).map(String::from)).collect();
        v.push(Iface { name, ips, mac, medium, up });
    }
    v
}

/// The interface that owns `ip`.
pub fn owner_of(ifaces: &[Iface], ip: &IpAddr) -> Option<Iface> {
    if ip.is_loopback() {
        return Some(Iface { name: "loopback".into(), ips: vec![ip.to_string()], mac: String::new(), medium: Medium::Loopback, up: true });
    }
    let s = ip.to_string();
    ifaces.iter().find(|i| i.ips.contains(&s)).cloned()
}

/// Describe the local end of a link bound to `ip`. `sim` marks a simulated powerline channel.
pub fn link_info(ip: &IpAddr, sim: bool) -> LinkInfo {
    if sim {
        return LinkInfo { iface: "sim-plc0".into(), ip: ip.to_string(), medium: Medium::SimPowerline, mac: String::new() };
    }
    match owner_of(&list(), ip) {
        Some(i) => LinkInfo { iface: i.name, ip: ip.to_string(), medium: i.medium, mac: i.mac },
        None => LinkInfo { iface: "?".into(), ip: ip.to_string(), medium: Medium::Unknown, mac: String::new() },
    }
}

/// Pick the address to bind powerline links to: the named interface, which
/// must be wired and up. Wireless interfaces are refused.
pub fn powerline_bind(name: &str) -> Result<(Iface, IpAddr), String> {
    let all = list();
    let i = all.iter().find(|i| i.name == name).ok_or_else(|| format!("no interface named {name:?}; have: {}", all.iter().map(|i| i.name.as_str()).collect::<Vec<_>>().join(", ")))?;
    if i.medium == Medium::Wireless {
        return Err(format!("{name} is wireless: a powerline link must run on the wired NIC plugged into the adapter"));
    }
    if i.medium != Medium::Wired {
        return Err(format!("{name} is not a wired Ethernet interface ({:?})", i.medium));
    }
    if !i.up {
        return Err(format!("{name} is down: plug it into the powerline adapter"));
    }
    let ip = i.ips.first().ok_or_else(|| format!("{name} has no IPv4 address"))?.parse::<IpAddr>().map_err(|e| e.to_string())?;
    Ok((i.clone(), ip))
}
