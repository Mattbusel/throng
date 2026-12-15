//! The toolbox: a full Linux userland (Debian with Python, Node.js, Rust,
//! build tools, SQLite/PostgreSQL, headless Chromium with Playwright) in
//! containers on the node, for services, self-built capabilities, effector
//! plugins and browser automation.
//!
//! Every container runs with the same fixed user namespace (container root
//! is an unprivileged host id range), on the `throng` network whose fw4 zone
//! reaches only the internet (private, loopback, link-local, CGNAT and the
//! router's own addresses are refused), with memory, CPU and process limits,
//! and with only the mounts named here: never the node's home, its secrets,
//! the policy, the ledger, the actions log or any system file. Inside, the
//! user `w` may install packages (`sudo apt-get`, pip/uv, npm, cargo), which
//! changes only that container.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ToolboxCfg {
    /// Off: services run as plain users on the host (busybox only), and
    /// library effectors and the browser are unavailable.
    pub enabled: bool,
    pub engine: PathBuf,
    pub image: String,
    pub network: String,
    pub dns: Vec<String>,
    /// `container:host:size`, the same for every container.
    pub uidmap: String,
    /// The credential broker as containers reach it (empty: none).
    pub broker_url: String,
    /// The agent client token for the broker (mounted read-only).
    pub broker_token_file: Option<PathBuf>,
    /// Persistent data for capabilities and browser state: `<data_dir>/<name>`.
    pub data_dir: PathBuf,
    pub memory_mb: u64,
    /// Swap a container may use beyond `memory_mb` (the node's swap), so a
    /// big build slows down instead of being OOM-killed.
    pub swap_mb: u64,
    pub cpus: f64,
    pub pids_max: u32,
    /// `CARGO_BUILD_JOBS` (and `MAKEFLAGS -j`) inside containers.
    pub build_jobs: u32,
}

impl Default for ToolboxCfg {
    fn default() -> Self {
        ToolboxCfg {
            enabled: false,
            engine: PathBuf::from("/usr/bin/podman"),
            image: "localhost/throng-toolbox:latest".into(),
            network: "throng".into(),
            dns: vec!["9.9.9.9".into(), "1.1.1.1".into()],
            uidmap: "0:200000:65536".into(),
            broker_url: String::new(),
            broker_token_file: None,
            data_dir: PathBuf::from("/srv/throng-toolbox/data"),
            memory_mb: 1024,
            swap_mb: 1024,
            cpus: 2.0,
            pids_max: 512,
            build_jobs: 2,
        }
    }
}

/// One container run.
#[derive(Clone, Debug, Default)]
pub struct Run {
    pub name: Option<String>,
    /// (host path, container path, read-only)
    pub mounts: Vec<(PathBuf, String, bool)>,
    pub env: Vec<(String, String)>,
    /// Publish `127.0.0.1:<port>` to the same port inside.
    pub publish: Option<u16>,
    pub workdir: Option<String>,
    pub memory_mb: Option<u64>,
    pub cpus: Option<f64>,
    pub pids: Option<u32>,
    pub interactive: bool,
    pub with_broker: bool,
}

impl ToolboxCfg {
    /// The engine's argv (without the engine itself) for `podman run ... sh -c <cmd>`.
    pub fn args(&self, r: &Run, cmd: &str) -> Vec<String> {
        let mut a: Vec<String> = vec!["run".into(), "--rm".into(), "--network".into(), self.network.clone()];
        for d in &self.dns {
            a.push("--dns".into());
            a.push(d.clone());
        }
        let parts: Vec<&str> = self.uidmap.split(':').collect();
        if parts.len() == 3 {
            a.push("--uidmap".into());
            a.push(self.uidmap.clone());
            a.push("--gidmap".into());
            a.push(self.uidmap.clone());
        }
        if let Some(n) = &r.name {
            a.push("--name".into());
            a.push(n.clone());
            a.push("--replace".into());
        }
        a.push("--memory".into());
        a.push(format!("{}m", r.memory_mb.unwrap_or(self.memory_mb)));
        a.push("--memory-swap".into());
        a.push(format!("{}m", r.memory_mb.unwrap_or(self.memory_mb) + self.swap_mb));
        a.push("-e".into());
        a.push(format!("CARGO_BUILD_JOBS={}", self.build_jobs.max(1)));
        a.push("-e".into());
        a.push(format!("MAKEFLAGS=-j{}", self.build_jobs.max(1)));
        a.push("--cpus".into());
        a.push(format!("{:.2}", r.cpus.unwrap_or(self.cpus)));
        a.push("--pids-limit".into());
        a.push(r.pids.unwrap_or(self.pids_max).to_string());
        a.push("--cap-drop".into());
        a.push("NET_RAW,SYS_CHROOT,MKNOD,AUDIT_WRITE".into());
        if r.interactive {
            a.push("-i".into());
        }
        if let Some(p) = r.publish {
            a.push("-p".into());
            a.push(format!("127.0.0.1:{p}:{p}"));
        }
        for (h, c, ro) in &r.mounts {
            a.push("-v".into());
            a.push(format!("{}:{}{}", h.display(), c, if *ro { ":ro" } else { "" }));
        }
        if r.with_broker && !self.broker_url.is_empty() {
            a.push("-e".into());
            a.push(format!("THRONG_BROKER_URL={}", self.broker_url));
            if let Some(t) = &self.broker_token_file {
                a.push("-v".into());
                a.push(format!("{}:/run/throng/broker-token:ro", t.display()));
                a.push("-e".into());
                a.push("THRONG_BROKER_TOKEN_FILE=/run/throng/broker-token".into());
            }
        }
        for (k, v) in &r.env {
            a.push("-e".into());
            a.push(format!("{k}={v}"));
        }
        if let Some(w) = &r.workdir {
            a.push("-w".into());
            a.push(w.clone());
        }
        a.push(self.image.clone());
        a.push("sh".into());
        a.push("-c".into());
        a.push(cmd.into());
        a
    }

    pub fn data_for(&self, name: &str) -> PathBuf {
        self.data_dir.join(name)
    }
}

/// Container names: lowercase alphanumerics and dashes.
pub fn container_name(prefix: &str, name: &str) -> String {
    let n: String = name.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' }).collect();
    format!("{prefix}-{n}")
}

/// Chown a host directory to the container user `w` (uid 1000 inside).
pub fn chown_for_container(cfg: &ToolboxCfg, p: &Path) {
    let base: u32 = cfg.uidmap.split(':').nth(1).and_then(|s| s.parse().ok()).unwrap_or(200000);
    let id = base + 1000;
    let _ = Command::new("chown").args(["-R", &format!("{id}:{id}")]).arg(p).status();
}

use std::process::Command;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn container_args_carry_limits_network_and_only_named_mounts() {
        let mut c = ToolboxCfg { enabled: true, broker_url: "http://10.89.0.1:7790".into(), broker_token_file: Some("/etc/throng-broker/agent.token".into()), ..Default::default() };
        c.image = "localhost/throng-toolbox:0.5.7".into();
        let r = Run { name: Some("svc-x".into()), publish: Some(24000), mounts: vec![("/srv/a".into(), "/srv/app".into(), true)], with_broker: true, ..Default::default() };
        let a = c.args(&r, "./serve.sh").join(" ");
        assert!(a.starts_with("run --rm --network throng"));
        assert!(a.contains("--uidmap 0:200000:65536"));
        assert!(a.contains("-p 127.0.0.1:24000:24000"));
        assert!(a.contains("-v /srv/a:/srv/app:ro"));
        assert!(a.contains("--memory 1024m") && a.contains("--memory-swap 2048m") && a.contains("--pids-limit 512") && a.contains("CARGO_BUILD_JOBS=2"));
        assert!(a.contains("THRONG_BROKER_URL=http://10.89.0.1:7790"));
        assert!(!a.contains("/etc/throng-economy"));
        assert!(a.ends_with("localhost/throng-toolbox:0.5.7 sh -c ./serve.sh"));
        assert_eq!(container_name("throng-svc", "Geo_API"), "throng-svc-geo-api");
    }
}
