//! The service runner: a strategy's verified service, running behind its
//! gateway route.
//!
//! Each tick, for every gateway route a strategy exposed (`expose_service`
//! cleared and registered), when that strategy's workspace has a committed
//! `serve.sh` (only engine-verified patches are committed there):
//!
//! 1. the policy judges `expose_service` for the route again, as things
//!    stand (the emergency stop stops every service);
//! 2. the workspace's HEAD is exported to `<dir>/<route>/<commit>` and its
//!    check (`sh ./checks.sh`) runs there as the service's own user; a
//!    revision whose check fails is never started;
//! 3. a procd service `throng-svc-<route>` runs `serve.sh` as an
//!    unprivileged per-service user (`svc-<route>`, no shell, no login),
//!    with `PORT`/`HOST=127.0.0.1` set to its route's loopback port, inside
//!    a cgroup with memory, CPU and process limits, restarted when it
//!    crashes (procd respawn), its output in the system log;
//! 4. every tick checks what the user's sockets listen on: anything but
//!    `127.0.0.1:<its port>` stops the service (it must stay behind the
//!    gateway, which is the only thing the tunnel publishes).
//!
//! Starting, updating and stopping a service are written to the actions
//! log (`stage: service`). Nothing here chooses what a service does.

use crate::actions::{is_stopped, limits_of, ActionLog, Contacts};
use crate::executor::ExecutorCfg;
use crate::ledger::Ledger;
use crate::policy::{Action, Policy, Verdict};
use crate::util::{now, read_json_or_default, rfc3339, write_json_atomic};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RunnerCfg {
    /// Off by default.
    pub enabled: bool,
    /// Deployed revisions and service data: `<dir>/<route>/{<commit>,data}`.
    pub dir: PathBuf,
    /// The file in the workspace that starts the service.
    pub entry: String,
    pub memory_mb: u64,
    /// Share of one CPU core, percent.
    pub cpu_percent: u32,
    pub pids_max: u32,
    /// First uid/gid for service users.
    pub uid_base: u32,
    /// The check before a revision starts (seconds).
    pub check_timeout_s: u64,
    pub init_dir: PathBuf,
    /// This binary, as procd runs it (`service-exec`).
    pub binary: PathBuf,
    /// Run services (and their checks) in the toolbox container
    /// (`[executor.toolbox]`), so a service may use any language or
    /// package; the container publishes only `127.0.0.1:<port>`.
    pub container: bool,
}

impl Default for RunnerCfg {
    fn default() -> Self {
        RunnerCfg {
            enabled: false,
            dir: PathBuf::from("/srv/throng-services"),
            entry: "serve.sh".into(),
            memory_mb: 128,
            cpu_percent: 50,
            pids_max: 64,
            uid_base: 22000,
            check_timeout_s: 300,
            init_dir: PathBuf::from("/etc/init.d"),
            binary: PathBuf::from("/usr/bin/throng-economy"),
            container: false,
        }
    }
}

/// What the runner knows about one service (`services-state.json`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Svc {
    pub strategy: String,
    pub port: u16,
    pub user: String,
    pub uid: u32,
    /// Running revision.
    pub commit: String,
    pub running: bool,
    pub started_at: u64,
    /// A revision whose check failed (not tried again).
    pub failed_commit: String,
    pub last_error: String,
}

/// The host, as the runner uses it (procd on OpenWrt; a fake in tests).
pub trait System {
    /// (uid, gid) of the service user, created when missing.
    fn ensure_user(&mut self, user: &str, home: &Path) -> Result<(u32, u32)>;
    /// Export the workspace HEAD into `dest` (owned by uid/gid).
    fn export(&mut self, workspace: &Path, dest: &Path, uid: u32, gid: u32) -> Result<()>;
    /// Run the revision's check as the service user.
    fn check(&mut self, dir: &Path, uid: u32, gid: u32, env: &[(String, String)], timeout: Duration) -> std::result::Result<(), String>;
    /// Install (or replace) and (re)start the procd service.
    fn start(&mut self, name: &str, init_script: &str) -> Result<()>;
    fn stop(&mut self, name: &str) -> Result<()>;
    /// (address, port) of TCP sockets the uid listens on.
    fn listening(&mut self, uid: u32) -> Vec<(String, u16)>;
}

/// The workspace's HEAD commit when it has a committed entry file.
pub fn runnable(workspace: &Path, entry: &str) -> Option<String> {
    let git = |args: &[&str]| {
        Command::new("git")
            .arg("-c")
            .arg("safe.directory=*")
            .arg("-C")
            .arg(workspace)
            .args(args)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
    };
    git(&["cat-file", "-e", &format!("HEAD:{entry}")])?;
    git(&["rev-parse", "--short=12", "HEAD"])
}

/// A route name as a user name (`svc-<route>`, at most 31 chars).
pub fn user_for(route: &str) -> String {
    let mut u = format!("svc-{route}");
    u.truncate(31);
    u
}

pub fn init_script(cfg: &RunnerCfg, route: &str, dir: &Path, data: &Path, uid: u32, gid: u32, port: u16) -> String {
    format!(
        "#!/bin/sh /etc/rc.common\n# throng service runner: route /{route}/ (written by throng-economy; do not edit)\nSTART=99\nSTOP=10\nUSE_PROCD=1\n\nstart_service() {{\n\tprocd_open_instance\n\tprocd_set_param command {bin} service-exec --name {route} --dir {dir} --data {data} --uid {uid} --gid {gid} --port {port} --memory-mb {mem} --cpu-percent {cpu} --pids {pids} --entry {entry}\n\tprocd_set_param respawn 3600 5 5\n\tprocd_set_param stdout 1\n\tprocd_set_param stderr 1\n\tprocd_close_instance\n}}\n",
        bin = cfg.binary.display(),
        dir = dir.display(),
        data = data.display(),
        mem = cfg.memory_mb,
        cpu = cfg.cpu_percent,
        pids = cfg.pids_max,
        entry = cfg.entry,
    )
}

/// The procd service of a route whose service runs in the toolbox container.
pub fn container_init_script(cfg: &RunnerCfg, tb: &crate::toolbox::ToolboxCfg, route: &str, dir: &Path, data: &Path, port: u16) -> String {
    let run = container_run(cfg, tb, route, dir, data, port);
    let args: Vec<String> = tb.args(&run, &format!("exec sh ./{}", cfg.entry)).into_iter().map(|a| format!("'{}'", a.replace('\'', "'\\''"))).collect();
    format!(
        "#!/bin/sh /etc/rc.common\n# throng service runner: route /{route}/ in the toolbox container (written by throng-economy; do not edit)\nSTART=99\nSTOP=10\nUSE_PROCD=1\n\nstart_service() {{\n\tprocd_open_instance\n\tprocd_set_param command {engine} {args}\n\tprocd_set_param respawn 3600 5 5\n\tprocd_set_param stdout 1\n\tprocd_set_param stderr 1\n\tprocd_close_instance\n}}\n\nstop_service() {{\n\t{engine} stop -t 5 {cname} >/dev/null 2>&1\n}}\n",
        engine = tb.engine.display(),
        args = args.join(" "),
        cname = crate::toolbox::container_name("throng-svc", route),
    )
}

fn container_run(cfg: &RunnerCfg, _tb: &crate::toolbox::ToolboxCfg, route: &str, dir: &Path, data: &Path, port: u16) -> crate::toolbox::Run {
    crate::toolbox::Run {
        name: Some(crate::toolbox::container_name("throng-svc", route)),
        mounts: vec![(dir.to_path_buf(), "/srv/app".into(), true), (data.to_path_buf(), "/data".into(), false)],
        env: vec![("PORT".into(), port.to_string()), ("HOST".into(), "0.0.0.0".into()), ("BIND".into(), format!("0.0.0.0:{port}")), ("DATA_DIR".into(), "/data".into())],
        publish: Some(port),
        workdir: Some("/srv/app".into()),
        memory_mb: Some(cfg.memory_mb),
        cpus: Some(f64::from(cfg.cpu_percent.clamp(1, 800)) / 100.0),
        pids: Some(cfg.pids_max),
        interactive: false,
        with_broker: false,
    }
}

fn service_name(route: &str) -> String {
    format!("throng-svc-{route}")
}

fn env_for(port: u16, data: &Path) -> Vec<(String, String)> {
    vec![
        ("PATH".into(), "/usr/sbin:/usr/bin:/sbin:/bin".into()),
        ("HOME".into(), data.display().to_string()),
        ("DATA_DIR".into(), data.display().to_string()),
        ("PORT".into(), port.to_string()),
        ("HOST".into(), "127.0.0.1".into()),
        ("BIND".into(), format!("127.0.0.1:{port}")),
    ]
}

/// One pass over the routes. Returns notes for the journal.
#[allow(clippy::too_many_arguments)]
pub fn reconcile(home: &Path, cfg: &ExecutorCfg, policy: &Policy, ledger: &Ledger, log: &mut ActionLog, contacts: &Contacts, sys: &mut dyn System) -> Result<Vec<String>> {
    let rc = &cfg.runner;
    let mut notes = vec![];
    if !rc.enabled {
        return Ok(notes);
    }
    let state_path = home.join("services-state.json");
    let mut svcs: BTreeMap<String, Svc> = read_json_or_default(&state_path)?;
    let before = svcs.clone();
    let stopped = is_stopped(home);
    let routes: BTreeMap<String, Value> = std::fs::read(&cfg.services_file)
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .and_then(|v| v["services"].as_object().cloned())
        .map(|m| m.into_iter().collect())
        .unwrap_or_default();
    let owners = crate::executor::route_owners(home);
    let ctx = crate::node::build_ctx(home, policy, ledger, log, contacts, now());

    // services whose route is gone, or everything under the stop
    let names: Vec<String> = svcs.keys().cloned().collect();
    for name in names {
        let gone = !routes.contains_key(&name);
        let s = svcs.get_mut(&name).unwrap();
        if s.running && (stopped || gone) {
            let why = if stopped { "emergency stop" } else { "its gateway route was removed" };
            sys.stop(&service_name(&name))?;
            s.running = false;
            log.append_stage(
                Some(&s.strategy),
                Action::ExposeService { name: name.clone(), port: s.port },
                Verdict::Forbid(why.into()),
                &format!("service runner: stopped {name} ({why})"),
                Value::Null,
                None,
                Some("service"),
            )?;
            notes.push(format!("service {name}: stopped ({why})"));
        }
    }
    if stopped {
        if svcs != before {
            write_json_atomic(&state_path, &svcs)?;
        }
        return Ok(notes);
    }

    for (name, r) in &routes {
        let Some(port) = r["port"].as_u64().and_then(|p| u16::try_from(p).ok()).filter(|p| *p >= 1024) else { continue };
        let Some(strategy) = r["strategy"].as_str().map(String::from).or_else(|| owners.get(name).cloned()) else { continue };
        let Some(ws_root) = cfg.workspace_dir.as_ref() else { continue };
        let ws_name: String = strategy.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
        let ws = ws_root.join(ws_name);
        let Some(commit) = runnable(&ws, &rc.entry) else { continue };
        let s = svcs.entry(name.clone()).or_default();
        s.strategy = strategy.clone();

        // a running service must listen on its loopback port only
        if s.running {
            let bad: Vec<String> = sys.listening(s.uid).into_iter().filter(|(a, p)| !(a == "127.0.0.1" && *p == s.port)).map(|(a, p)| format!("{a}:{p}")).collect();
            if !bad.is_empty() {
                sys.stop(&service_name(name))?;
                s.running = false;
                s.failed_commit = s.commit.clone();
                s.last_error = format!("listened on {} (only 127.0.0.1:{} is allowed)", bad.join(", "), s.port);
                log.append_stage(
                    Some(&strategy),
                    Action::ExposeService { name: name.clone(), port },
                    Verdict::Forbid(s.last_error.clone()),
                    &format!("service runner: stopped {name}"),
                    Value::Null,
                    None,
                    Some("service"),
                )?;
                notes.push(format!("service {name}: stopped, {}", s.last_error));
                continue;
            }
        }
        if (s.running && s.commit == commit && s.port == port) || s.failed_commit == commit {
            continue;
        }

        // judged now, as the policy stands
        let action = Action::ExposeService { name: name.clone(), port };
        if let Verdict::Forbid(why) = policy.evaluate(&action, &ctx) {
            log.append_stage(Some(&strategy), action, Verdict::Forbid(why.clone()), "service runner: start refused", limits_of(policy, &ctx), None, Some("service"))?;
            notes.push(format!("service {name}: not started: {why}"));
            continue;
        }

        let user = user_for(name);
        let base = rc.dir.join(name);
        let data = base.join("data");
        let dest = base.join(&commit);
        let (uid, gid) = match sys.ensure_user(&user, &data) {
            Ok(x) => x,
            Err(e) => {
                s.last_error = format!("user {user}: {e:#}");
                notes.push(format!("service {name}: {}", s.last_error));
                continue;
            }
        };
        if let Err(e) = sys.export(&ws, &dest, uid, gid) {
            s.last_error = format!("export {commit}: {e:#}");
            notes.push(format!("service {name}: {}", s.last_error));
            continue;
        }
        let in_box = rc.container && cfg.toolbox.enabled;
        if in_box {
            let _ = std::fs::create_dir_all(&data);
            crate::toolbox::chown_for_container(&cfg.toolbox, &dest);
            crate::toolbox::chown_for_container(&cfg.toolbox, &data);
        }
        if let Err(e) = sys.check(&dest, uid, gid, &env_for(port, &data), Duration::from_secs(rc.check_timeout_s)) {
            s.failed_commit = commit.clone();
            s.last_error = format!("check failed at {commit}: {}", e.chars().take(300).collect::<String>());
            notes.push(format!("service {name}: not started, {}", s.last_error));
            continue;
        }
        let script = if in_box { container_init_script(rc, &cfg.toolbox, name, &dest, &data, port) } else { init_script(rc, name, &dest, &data, uid, gid, port) };
        if let Err(e) = sys.start(&service_name(name), &script) {
            s.last_error = format!("start: {e:#}");
            notes.push(format!("service {name}: {}", s.last_error));
            continue;
        }
        let what = if s.running { format!("updated {} -> {commit}", s.commit) } else { format!("started {commit}") };
        *s = Svc { strategy: strategy.clone(), port, user: user.clone(), uid, commit: commit.clone(), running: true, started_at: now(), failed_commit: String::new(), last_error: String::new() };
        log.append_stage(
            Some(&strategy),
            Action::ExposeService { name: name.clone(), port },
            Verdict::Allow,
            &format!("service runner: {what} as {} on 127.0.0.1:{port} ({} MB, {}% CPU)", if in_box { "the toolbox container" } else { user.as_str() }, rc.memory_mb, rc.cpu_percent),
            limits_of(policy, &ctx),
            None,
            Some("service"),
        )?;
        notes.push(format!("service {name}: {what} as {user} on 127.0.0.1:{port}"));
    }
    if svcs != before {
        write_json_atomic(&state_path, &svcs)?;
    }
    Ok(notes)
}

/// Status lines for `throng economy services`.
pub fn status(home: &Path) -> Vec<String> {
    let svcs: BTreeMap<String, Svc> = read_json_or_default(&home.join("services-state.json")).unwrap_or_default();
    svcs.iter()
        .map(|(n, s)| {
            format!(
                "{n:<24} {:<8} {} port {} user {} strategy {}{}{}",
                if s.running { "running" } else { "stopped" },
                if s.commit.is_empty() { "-" } else { &s.commit },
                s.port,
                s.user,
                s.strategy,
                if s.started_at > 0 { format!(" since {}", rfc3339(s.started_at)) } else { String::new() },
                if s.last_error.is_empty() { String::new() } else { format!(" [{}]", s.last_error) }
            )
        })
        .collect()
}

// ---------------------------------------------------------------- procd

/// OpenWrt: users in /etc/passwd, procd init scripts, cgroup v2 limits.
pub struct Procd {
    pub cfg: RunnerCfg,
    /// Set: checks run in the toolbox container.
    pub toolbox: Option<crate::toolbox::ToolboxCfg>,
}

impl System for Procd {
    fn ensure_user(&mut self, user: &str, home: &Path) -> Result<(u32, u32)> {
        ensure_user_in(Path::new("/etc"), user, home, self.cfg.uid_base)
    }

    fn export(&mut self, workspace: &Path, dest: &Path, uid: u32, gid: u32) -> Result<()> {
        if !dest.exists() {
            let tmp = dest.with_extension("tmp");
            let _ = std::fs::remove_dir_all(&tmp);
            std::fs::create_dir_all(&tmp)?;
            let mut arch =
                Command::new("git").arg("-c").arg("safe.directory=*").arg("-C").arg(workspace).args(["archive", "--format=tar", "HEAD"]).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
            let st = Command::new("tar").arg("-x").arg("-C").arg(&tmp).stdin(arch.stdout.take().unwrap()).status()?;
            anyhow::ensure!(arch.wait()?.success() && st.success(), "git archive | tar failed");
            std::fs::rename(&tmp, dest)?;
        }
        if let Some(base) = dest.parent() {
            std::fs::create_dir_all(base.join("data"))?;
            chown(&base.join("data"), uid, gid);
        }
        chown(dest, uid, gid);
        Ok(())
    }

    fn check(&mut self, dir: &Path, uid: u32, gid: u32, env: &[(String, String)], timeout: Duration) -> std::result::Result<(), String> {
        if !dir.join("checks.sh").exists() {
            return Err("the revision has no checks.sh".into());
        }
        let mut c;
        if let Some(tb) = self.toolbox.as_ref().filter(|t| t.enabled && self.cfg.container) {
            let data = env.iter().find(|(k, _)| k == "DATA_DIR").map(|(_, v)| PathBuf::from(v)).unwrap_or_else(|| dir.join("../data"));
            let port: u16 = env.iter().find(|(k, _)| k == "PORT").and_then(|(_, v)| v.parse().ok()).unwrap_or(0);
            let mut run = container_run(&self.cfg, tb, "check", dir, &data, port);
            run.name = None;
            run.publish = None;
            c = Command::new(&tb.engine);
            c.args(tb.args(&run, "sh ./checks.sh")).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
        } else {
            c = Command::new("/bin/sh");
            c.arg("./checks.sh").current_dir(dir).env_clear().stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
            for (k, v) in env {
                c.env(k, v);
            }
            #[cfg(unix)]
            {
                use std::os::unix::process::CommandExt;
                c.uid(uid).gid(gid);
            }
        }
        let _ = (uid, gid);
        let mut child = c.spawn().map_err(|e| format!("start checks.sh: {e}"))?;
        let t = Instant::now();
        loop {
            match child.try_wait() {
                Ok(Some(st)) if st.success() => return Ok(()),
                Ok(Some(st)) => {
                    let mut err = String::new();
                    if let Some(mut e) = child.stderr.take() {
                        let _ = std::io::Read::read_to_string(&mut e, &mut err);
                    }
                    return Err(format!("exit {}: {}", st.code().unwrap_or(-1), err.lines().rev().take(3).collect::<Vec<_>>().join(" | ")));
                }
                Ok(None) if t.elapsed() > timeout => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!("timed out after {}s", timeout.as_secs()));
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(200)),
                Err(e) => return Err(e.to_string()),
            }
        }
    }

    fn start(&mut self, name: &str, init_script: &str) -> Result<()> {
        let p = self.cfg.init_dir.join(name);
        crate::util::write_atomic(&p, init_script.as_bytes())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755))?;
        }
        let run = |a: &str| Command::new(&p).arg(a).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
        run("enable")?;
        anyhow::ensure!(run("restart")?.success(), "{} restart failed", p.display());
        Ok(())
    }

    fn stop(&mut self, name: &str) -> Result<()> {
        let p = self.cfg.init_dir.join(name);
        if p.exists() {
            let _ = Command::new(&p).arg("stop").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
            let _ = Command::new(&p).arg("disable").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
        }
        let cg = Path::new("/sys/fs/cgroup").join(name);
        let _ = std::fs::write(cg.join("cgroup.kill"), "1");
        Ok(())
    }

    fn listening(&mut self, uid: u32) -> Vec<(String, u16)> {
        let mut out = listeners(&std::fs::read_to_string("/proc/net/tcp").unwrap_or_default(), uid, false);
        out.extend(listeners(&std::fs::read_to_string("/proc/net/tcp6").unwrap_or_default(), uid, true));
        out
    }
}

fn chown(p: &Path, uid: u32, gid: u32) {
    let _ = Command::new("chown").arg("-R").arg(format!("{uid}:{gid}")).arg(p).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
}

/// LISTEN sockets of `uid` in a /proc/net/tcp{,6} table.
pub fn listeners(table: &str, uid: u32, v6: bool) -> Vec<(String, u16)> {
    let mut out = vec![];
    for l in table.lines().skip(1) {
        let f: Vec<&str> = l.split_whitespace().collect();
        if f.len() < 8 || f[3] != "0A" || f[7].parse::<u32>().ok() != Some(uid) {
            continue;
        }
        let Some((a, p)) = f[1].split_once(':') else { continue };
        let port = u16::from_str_radix(p, 16).unwrap_or(0);
        let addr = if !v6 && a.len() == 8 {
            let n = u32::from_str_radix(a, 16).unwrap_or(0);
            std::net::Ipv4Addr::from(n.swap_bytes()).to_string()
        } else if a == "00000000000000000000000001000000" {
            "::1".into()
        } else if a == "0000000000000000FFFF00000100007F" {
            "127.0.0.1".into()
        } else if a.chars().all(|c| c == '0') {
            "::".into()
        } else {
            format!("[{a}]")
        };
        out.push((addr, port));
    }
    out
}

/// Add a system user (no shell, no password) to `<etc>/passwd`, `group`
/// and `shadow` when missing.
pub fn ensure_user_in(etc: &Path, user: &str, home: &Path, base: u32) -> Result<(u32, u32)> {
    anyhow::ensure!(!user.is_empty() && user.len() <= 31 && user.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'), "bad user name {user:?}");
    let passwd = std::fs::read_to_string(etc.join("passwd")).unwrap_or_default();
    let group = std::fs::read_to_string(etc.join("group")).unwrap_or_default();
    for l in passwd.lines() {
        let f: Vec<&str> = l.split(':').collect();
        if f.len() >= 4 && f[0] == user {
            return Ok((f[2].parse()?, f[3].parse()?));
        }
    }
    let used: Vec<u32> = passwd.lines().chain(group.lines()).filter_map(|l| l.split(':').nth(2)?.parse().ok()).collect();
    let id = (base..base + 10_000).find(|i| !used.contains(i)).ok_or_else(|| anyhow::anyhow!("no free uid"))?;
    let app = |f: &str, line: String| -> Result<()> {
        use std::io::Write;
        let p = etc.join(f);
        let mut cur = std::fs::read_to_string(&p).unwrap_or_default();
        if !cur.is_empty() && !cur.ends_with('\n') {
            cur.push('\n');
        }
        cur.push_str(&line);
        let tmp = p.with_extension("throng-tmp");
        let mut fh = std::fs::File::create(&tmp)?;
        fh.write_all(cur.as_bytes())?;
        fh.sync_all()?;
        if let Ok(m) = std::fs::metadata(&p) {
            let _ = std::fs::set_permissions(&tmp, m.permissions());
        }
        std::fs::rename(&tmp, &p)?;
        Ok(())
    };
    app("group", format!("{user}:x:{id}:\n"))?;
    app("passwd", format!("{user}:x:{id}:{id}:throng service:{}:/bin/false\n", home.display()))?;
    if etc.join("shadow").exists() {
        app("shadow", format!("{user}:*:0:0:99999:7:::\n"))?;
    }
    Ok((id, id))
}

/// `throng-economy service-exec`: the procd command of a service. As root:
/// put itself in a cgroup with the limits, then run the entry file as the
/// service user (supplementary groups dropped) with a clean environment.
#[cfg(unix)]
#[allow(clippy::too_many_arguments)]
pub fn service_exec(name: &str, dir: &Path, data: &Path, uid: u32, gid: u32, port: u16, memory_mb: u64, cpu_percent: u32, pids: u32, entry: &str) -> Result<()> {
    use std::os::unix::process::CommandExt;
    anyhow::ensure!(uid != 0 && gid != 0, "a service never runs as root");
    anyhow::ensure!(crate::executor::valid_route(name), "bad service name");
    let root = Path::new("/sys/fs/cgroup");
    anyhow::ensure!(root.join("cgroup.controllers").exists(), "cgroup v2 is not mounted at /sys/fs/cgroup: refusing to run without limits");
    let _ = std::fs::write(root.join("cgroup.subtree_control"), "+cpu +memory +pids");
    let cg = root.join(format!("throng-svc-{name}"));
    let _ = std::fs::create_dir(&cg);
    std::fs::write(cg.join("memory.max"), (memory_mb * 1024 * 1024).to_string())?;
    let _ = std::fs::write(cg.join("memory.swap.max"), "0");
    std::fs::write(cg.join("cpu.max"), format!("{} 100000", u64::from(cpu_percent.clamp(1, 800)) * 1000))?;
    std::fs::write(cg.join("pids.max"), pids.to_string())?;
    std::fs::write(cg.join("cgroup.procs"), std::process::id().to_string())?;
    let mut c = Command::new("/bin/sh");
    c.arg(format!("./{entry}")).current_dir(dir).env_clear().uid(uid).gid(gid);
    for (k, v) in env_for(port, data) {
        c.env(k, v);
    }
    let e = c.exec();
    Err(anyhow::anyhow!("exec {entry}: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::coordinator::FileCoordinator;
    use crate::node::take_action;
    use crate::policy::test_config;

    #[derive(Default)]
    struct Fake {
        calls: Vec<String>,
        check_fails: bool,
        listen: Vec<(String, u16)>,
    }

    impl System for Fake {
        fn ensure_user(&mut self, user: &str, _home: &Path) -> Result<(u32, u32)> {
            self.calls.push(format!("user {user}"));
            Ok((22000, 22000))
        }
        fn export(&mut self, _ws: &Path, dest: &Path, _u: u32, _g: u32) -> Result<()> {
            self.calls.push(format!("export {}", dest.file_name().unwrap().to_string_lossy()));
            Ok(())
        }
        fn check(&mut self, _d: &Path, _u: u32, _g: u32, env: &[(String, String)], _t: Duration) -> std::result::Result<(), String> {
            assert!(env.iter().any(|(k, v)| k == "HOST" && v == "127.0.0.1"));
            self.calls.push("check".into());
            if self.check_fails {
                Err("exit 1: test failed".into())
            } else {
                Ok(())
            }
        }
        fn start(&mut self, name: &str, script: &str) -> Result<()> {
            assert!(script.contains("service-exec") && script.contains("respawn") && script.contains("--memory-mb"));
            self.calls.push(format!("start {name}"));
            Ok(())
        }
        fn stop(&mut self, name: &str) -> Result<()> {
            self.calls.push(format!("stop {name}"));
            Ok(())
        }
        fn listening(&mut self, _uid: u32) -> Vec<(String, u16)> {
            self.listen.clone()
        }
    }

    fn git(dir: &Path, args: &[&str]) {
        assert!(Command::new("git").arg("-C").arg(dir).args(args).stdout(Stdio::null()).stderr(Stdio::null()).status().unwrap().success(), "git {args:?}");
    }

    struct T {
        _d: tempfile::TempDir,
        home: PathBuf,
        ws: PathBuf,
        cfg: ExecutorCfg,
        policy: Policy,
        ledger: Ledger,
        log: ActionLog,
        contacts: Contacts,
    }

    fn setup() -> T {
        let d = tempfile::tempdir().unwrap();
        let home = d.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let wsroot = d.path().join("ws");
        let ws = wsroot.join("s1");
        std::fs::create_dir_all(&ws).unwrap();
        git(&ws, &["init", "-q"]);
        std::fs::write(ws.join("checks.sh"), "exit 0\n").unwrap();
        git(&ws, &["add", "-A"]);
        git(&ws, &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "-m", "ws"]);
        let mut cfg = ExecutorCfg { workspace_dir: Some(wsroot), services_file: home.join("services.json"), ..Default::default() };
        cfg.runner.enabled = true;
        cfg.runner.dir = d.path().join("svc");
        std::fs::write(&cfg.services_file, r#"{"services":{"geo-api":{"port":22996,"strategy":"s1"}}}"#).unwrap();
        T {
            ledger: Ledger::open(&home.join("ledger.jsonl")).unwrap(),
            log: ActionLog::open(&home.join("actions.jsonl")).unwrap(),
            contacts: Contacts::default(),
            policy: Policy::new(test_config()),
            home,
            ws,
            cfg,
            _d: d,
        }
    }

    impl T {
        fn pass(&mut self, sys: &mut Fake) -> Vec<String> {
            reconcile(&self.home, &self.cfg, &self.policy, &self.ledger, &mut self.log, &self.contacts, sys).unwrap()
        }
        fn commit_serve(&self, body: &str) {
            std::fs::write(self.ws.join("serve.sh"), body).unwrap();
            git(&self.ws, &["add", "-A"]);
            git(&self.ws, &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "-m", "serve"]);
        }
    }

    #[test]
    fn lifecycle_start_update_violation_and_stop() {
        let mut t = setup();
        let mut sys = Fake::default();
        // no serve.sh committed yet: nothing runs
        assert!(t.pass(&mut sys).is_empty());
        assert!(sys.calls.is_empty());
        // an uncommitted serve.sh is not a verified service
        std::fs::write(t.ws.join("serve.sh"), "echo hi").unwrap();
        assert!(t.pass(&mut sys).is_empty());
        t.commit_serve("busybox httpd -f -p 127.0.0.1:$PORT\n");
        let notes = t.pass(&mut sys);
        assert!(notes[0].contains("started") && notes[0].contains("127.0.0.1:22996"), "{notes:?}");
        assert_eq!(sys.calls, vec!["user svc-geo-api".to_string(), sys.calls[1].clone(), "check".into(), "start throng-svc-geo-api".into()]);
        assert!(t.log.records().last().unwrap().stage.as_deref() == Some("service"));
        // nothing changed: nothing happens
        sys.calls.clear();
        sys.listen = vec![("127.0.0.1".into(), 22996)];
        assert!(t.pass(&mut sys).is_empty());
        assert!(sys.calls.is_empty());
        // a new verified commit: updated
        t.commit_serve("busybox httpd -f -v -p 127.0.0.1:$PORT\n");
        let notes = t.pass(&mut sys);
        assert!(notes[0].contains("updated"), "{notes:?}");
        // listening beyond loopback: stopped, and that revision is not restarted
        sys.calls.clear();
        sys.listen = vec![("0.0.0.0".into(), 22996)];
        let notes = t.pass(&mut sys);
        assert!(notes[0].contains("stopped") && notes[0].contains("0.0.0.0:22996"), "{notes:?}");
        assert_eq!(sys.calls, vec!["stop throng-svc-geo-api"]);
        sys.listen.clear();
        assert!(t.pass(&mut sys).is_empty(), "the bad revision stays stopped");
        // a fixed commit runs again; the emergency stop stops it
        t.commit_serve("busybox httpd -f -p 127.0.0.1:$PORT # fixed\n");
        assert!(t.pass(&mut sys)[0].contains("started"));
        crate::actions::stop(&t.home, "test").unwrap();
        sys.calls.clear();
        let notes = t.pass(&mut sys);
        assert!(notes[0].contains("emergency stop"), "{notes:?}");
        assert_eq!(sys.calls, vec!["stop throng-svc-geo-api"]);
        assert!(status(&t.home)[0].contains("stopped"));
    }

    #[test]
    fn failing_check_never_starts_and_route_owner_comes_from_jobs() {
        let mut t = setup();
        // a route without a strategy field: owner from the expose_service job
        std::fs::write(&t.cfg.services_file, r#"{"services":{"geo-api":{"port":22996}}}"#).unwrap();
        let mut coord = FileCoordinator::open(&t.home.join("jobs.jsonl")).unwrap();
        let id = take_action(&t.home, &t.policy, &mut t.ledger, &mut t.log, &mut t.contacts, &mut coord, Some("s1"), Action::ExposeService { name: "geo-api".into(), port: 443 }, "t", 1.0)
            .unwrap()
            .unwrap();
        coord.done(&id, "public URL", vec![]).unwrap();
        t.commit_serve("exit 1\n");
        let mut sys = Fake { check_fails: true, ..Default::default() };
        let notes = t.pass(&mut sys);
        assert!(notes[0].contains("check failed"), "{notes:?}");
        assert!(!sys.calls.iter().any(|c| c.starts_with("start")));
        sys.calls.clear();
        assert!(t.pass(&mut sys).is_empty(), "a failed revision is not re-checked every tick");
        assert!(sys.calls.is_empty());
    }

    #[test]
    fn users_and_listeners() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("passwd"), "root:x:0:0:root:/root:/bin/ash\nthrong:x:377:377:throng:/var/run/throng:/bin/false\n").unwrap();
        std::fs::write(d.path().join("group"), "root:x:0:\nsvc:x:22000:\n").unwrap();
        std::fs::write(d.path().join("shadow"), "root:*:0:0:99999:7:::\n").unwrap();
        let (u, g) = ensure_user_in(d.path(), "svc-geo-api", Path::new("/srv/x/data"), 22000).unwrap();
        assert_eq!((u, g), (22001, 22001), "22000 is taken by a group");
        assert_eq!(ensure_user_in(d.path(), "svc-geo-api", Path::new("/srv/x/data"), 22000).unwrap(), (22001, 22001));
        assert!(std::fs::read_to_string(d.path().join("passwd")).unwrap().contains("svc-geo-api:x:22001:22001:throng service:/srv/x/data:/bin/false"));
        assert!(std::fs::read_to_string(d.path().join("shadow")).unwrap().contains("svc-geo-api:*:"));
        assert!(ensure_user_in(d.path(), "bad:name", Path::new("/x"), 22000).is_err());
        let t4 = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n   0: 0100007F:59D4 00000000:0000 0A 00000000:00000000 00:00000000 00000000 22001        0 1\n   1: 00000000:59D5 00000000:0000 0A 00000000:00000000 00:00000000 00000000 22001        0 2\n   2: 0100007F:1F90 00000000:0000 0A 00000000:00000000 00:00000000 00000000   377        0 3\n   3: 0100007F:59D6 0100007F:1234 01 00000000:00000000 00:00000000 00000000 22001        0 4\n";
        assert_eq!(listeners(t4, 22001, false), vec![("127.0.0.1".to_string(), 0x59D4), ("0.0.0.0".to_string(), 0x59D5)]);
        assert_eq!(user_for("a-very-long-route-name-that-goes-on-and-on"), "svc-a-very-long-route-name-that");
    }
}
