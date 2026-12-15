//! What a node can do: architecture, cores, memory, load, toolchains.

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Caps {
    pub arch: String,
    pub os: String,
    pub cores: u32,
    pub mem_mb: u64,
    pub mem_free_mb: u64,
    pub load1: f64,
    /// Tasks it runs at once.
    pub slots: u32,
    /// Tasks running now.
    pub busy: u32,
    pub toolchains: Vec<String>,
    pub version: String,
    /// "worker", "peer" (a coordinator lending capacity) or "client".
    pub kind: String,
    /// Task ids it is running now (workers 0.5.11+): after a reconnect the
    /// coordinator resumes these instead of starting them over.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub running: Option<Vec<String>>,
}

/// Tools a task may need, looked up on PATH.
pub const TOOLCHAINS: &[&str] = &["git", "cargo", "python3", "node", "go", "java", "dotnet", "ruby", "gcc", "make"];

pub fn on_path(bin: &str) -> bool {
    let Some(path) = std::env::var_os("PATH") else { return false };
    std::env::split_paths(&path).any(|d| {
        let p = d.join(bin);
        p.is_file() || (cfg!(windows) && d.join(format!("{bin}.exe")).is_file())
    })
}

/// (total, available) memory in MB, from /proc/meminfo on Linux.
pub fn memory_mb() -> (u64, u64) {
    let Ok(s) = std::fs::read_to_string("/proc/meminfo") else { return (0, 0) };
    let get = |k: &str| s.lines().find(|l| l.starts_with(k)).and_then(|l| l.split_whitespace().nth(1)).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0) / 1024;
    (get("MemTotal:"), get("MemAvailable:"))
}

pub fn load1() -> f64 {
    std::fs::read_to_string("/proc/loadavg").ok().and_then(|s| s.split_whitespace().next().and_then(|v| v.parse().ok())).unwrap_or(0.0)
}

pub fn probe(kind: &str, slots: u32, busy: u32, version: &str) -> Caps {
    let (mem, free) = memory_mb();
    Caps {
        arch: std::env::consts::ARCH.into(),
        os: std::env::consts::OS.into(),
        cores: std::thread::available_parallelism().map(|n| n.get() as u32).unwrap_or(1),
        mem_mb: mem,
        mem_free_mb: free,
        load1: load1(),
        slots,
        busy,
        toolchains: TOOLCHAINS.iter().filter(|t| on_path(t)).map(|t| t.to_string()).collect(),
        version: version.into(),
        kind: kind.into(),
        running: None,
    }
}
