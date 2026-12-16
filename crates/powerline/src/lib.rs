//! throng Powerline (experimental): household electrical wiring as a
//! communications fabric for distributed throng intelligence.
//!
//! Layers, bottom up:
//! * [`fabric`]: the powerline medium itself. HomePlug AV/AV2 adapters are
//!   found and measured with Qualcomm's open-plc-utils (`plcstat -t`); the
//!   simulator provides the same view without hardware.
//! * [`iface`]: the host side. A node binds its links to the wired NIC that
//!   is plugged into a powerline adapter and refuses wireless interfaces, so
//!   traffic cannot quietly fall back to Wi-Fi.
//! * Links: swarmnet's Noise XX sessions (per-node X25519 + Ed25519 keys),
//!   with the remote key pinned on both sides.
//! * [`registry`]: single-use invites and coordinator-signed enrollments.
//! * [`node`] / [`coord`]: enrolled-node discovery over the powerline
//!   segment, capability registration, distributed compute ([`kernels`],
//!   [`alloc`]) with signed and spot-checked results, and physical devices
//!   ([`devices`]: Home Assistant REST and MCP, ESPHome web server) behind a
//!   per-node allow list.
//! * [`mcp`]: the physical-device MCP interface for agents.
//! * [`sim`]: a simulated powerline fabric (rate-shaped, noisy channels,
//!   simulated adapters, Home Assistant and ESPHome) for development.

pub mod alloc;
pub mod coord;
pub mod demo;
pub mod devices;
pub mod fabric;
pub mod http;
pub mod iface;
pub mod kernels;
pub mod mcp;
pub mod node;
pub mod registry;
pub mod sim;

use serde::{Deserialize, Serialize};
use throng_swarmnet::caps::Caps;
use throng_swarmnet::signed::Signed;

/// TCP port a node listens on for coordinator links.
pub const NODE_PORT: u16 = 7791;
/// UDP port nodes answer discovery on.
pub const DISCOVERY_PORT: u16 = 7790;
/// TCP port a coordinator accepts joins on while an invite is open.
pub const JOIN_PORT: u16 = 7792;
pub const DISCOVERY_MAGIC: &str = "THRONG-PL/1";

/// How a host interface reaches the network.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Medium {
    /// 802.3 Ethernet (what a powerline adapter presents to the host).
    Wired,
    Wireless,
    Loopback,
    /// A simulated powerline channel.
    SimPowerline,
    Unknown,
}

/// The interface a link actually runs over, as its own host sees it.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct LinkInfo {
    pub iface: String,
    pub ip: String,
    pub medium: Medium,
    /// MAC of that NIC: the coordinator matches it against the bridged-host
    /// column of the powerline adapters (`plcstat -t` BDA).
    #[serde(default)]
    pub mac: String,
}

/// What a node registers with the coordinator.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct NodeCaps {
    pub name: String,
    pub host: Caps,
    pub link: LinkInfo,
    /// Compute kernels it runs.
    pub kernels: Vec<String>,
    /// Device hubs it fronts (kind:name).
    pub hubs: Vec<String>,
    /// Physical devices visible through those hubs.
    pub devices: usize,
}

/// Signed by the coordinator: a discovery probe (nodes answer only their own coordinator).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Probe {
    pub magic: String,
    pub nonce: String,
    pub ts: u64,
}

/// Signed by a node: its answer to a probe.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Beacon {
    pub nonce: String,
    pub name: String,
    pub noise_pub: String,
    /// host:port of its link listener.
    pub addr: String,
    pub link: LinkInfo,
}

/// A unit of distributed work, signed by the coordinator and addressed to one node.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct PlTask {
    pub task_id: String,
    pub job_id: String,
    pub kernel: kernels::Kernel,
    pub to: String,
    pub issued_at: u64,
    pub expires_at: u64,
}

/// A node's signed answer.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct PlResult {
    pub task_id: String,
    pub task_hash: String,
    pub node: String,
    pub output: Result<String, String>,
    pub duration_ms: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Device {
    /// hub name + entity id, e.g. "ha:light.kitchen" or "esp:switch/relay".
    pub id: String,
    pub name: String,
    pub state: String,
    #[serde(default)]
    pub attributes: serde_json::Value,
}

/// Messages on a powerline link (inside the Noise session).
/// (Transient wire messages: variant size differences do not matter here.)
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum PlMsg {
    /// Node -> coordinator join listener.
    Join {
        invite_secret: String,
        name: String,
        sign_pub: String,
    },
    Enrolled {
        record: Signed,
    },
    Denied {
        reason: String,
    },
    /// Coordinator -> node, first message: its signed enrollment of this node.
    Hello {
        enrollment: Signed,
    },
    Caps {
        caps: NodeCaps,
    },
    Task {
        task: Signed,
    },
    Result {
        result: Signed,
    },
    /// Link measurement: the node echoes the payload (base64) back.
    Bench {
        payload: String,
    },
    Devices,
    DeviceList {
        devices: Vec<Device>,
        tools: Vec<serde_json::Value>,
    },
    DeviceCall {
        id: String,
        action: String,
        #[serde(default)]
        args: serde_json::Value,
    },
    /// MCP passthrough to a hub that speaks MCP (Home Assistant's MCP server).
    ToolCall {
        hub: String,
        tool: String,
        #[serde(default)]
        args: serde_json::Value,
    },
    DeviceResult {
        ok: bool,
        detail: serde_json::Value,
    },
    Bye,
    Error {
        reason: String,
    },
}

/// Random hex id.
pub fn rid() -> String {
    throng_swarmnet::random_id()
}

/// Simple glob: `*` matches any run of characters.
pub fn glob(pat: &str, s: &str) -> bool {
    fn go(p: &[u8], s: &[u8]) -> bool {
        match (p.first(), s.first()) {
            (None, None) => true,
            (Some(b'*'), _) => go(&p[1..], s) || (!s.is_empty() && go(p, &s[1..])),
            (Some(a), Some(b)) if a == b => go(&p[1..], &s[1..]),
            _ => false,
        }
    }
    go(pat.as_bytes(), s.as_bytes())
}

#[cfg(test)]
mod tests {
    #[test]
    fn glob_works() {
        assert!(super::glob("ha:light.*", "ha:light.kitchen"));
        assert!(super::glob("*", "x"));
        assert!(!super::glob("ha:switch.*", "ha:light.kitchen"));
    }
}
