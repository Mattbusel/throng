//! `throng-router`: run the coordinator, or talk to the one running here.

use std::io::Write;
use std::path::PathBuf;
use std::time::Duration;
use throng_router::config::Config;
use throng_swarmnet::minihttp::read_response;

const USAGE: &str = "throng-router: a throng swarm coordinator for OpenWrt routers

usage: throng-router [--config FILE] <command>

  run                      run the coordinator (procd starts this)
  init                     create the key pair and API token; print the public key
  invite NAME [--roles run,submit,federate,relay,admin] [--ttl SECONDS]
                           a single-use code a worker or peer joins with
  revoke NAME              revoke a node (its link drops within seconds)
  status | nodes | net | jobs | log
  tasks                    running tasks with liveness evidence (model calls, tokens, edits, checks)
  metrics [HOURS]          productive output over the last HOURS (default 24): accepted subtasks,
                           lines changed, tests passed, tokens, per hour
  job ID | patch ID | report ID | cancel ID
  submit --goal TEXT [--repo URL] [--rev REV] [--kind code|research]
         [--budget USD] [--needs cargo,python3] [--research] [--max-subtasks N]
  fetch URL                fetch through the SSRF guard (what agents get)
  version

config: /var/etc/throng/config.json (rendered from /etc/config/throng)";

fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let mut cfg_path = PathBuf::from(std::env::var("THRONG_ROUTER_CONFIG").unwrap_or_else(|_| "/var/etc/throng/config.json".into()));
    if let Some(i) = args.iter().position(|a| a == "--config") {
        if i + 1 < args.len() {
            cfg_path = PathBuf::from(args.remove(i + 1));
            args.remove(i);
        }
    }
    let code = match run(&cfg_path, &args) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("throng-router: {e}");
            1
        }
    };
    std::process::exit(code);
}

fn flag(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1).cloned())
}

fn load(p: &std::path::Path) -> Result<Config, String> {
    if p.exists() {
        Config::load(p)
    } else {
        Err(format!("{} not found (on OpenWrt: /etc/init.d/throng start renders it from /etc/config/throng)", p.display()))
    }
}

fn run(cfg_path: &std::path::Path, args: &[String]) -> Result<i32, String> {
    let cmd = args.first().map(String::as_str).unwrap_or("help");
    match cmd {
        "version" | "--version" | "-V" => {
            println!("throng-router {}", env!("CARGO_PKG_VERSION"));
            Ok(0)
        }
        "help" | "--help" | "-h" => {
            println!("{USAGE}");
            Ok(0)
        }
        "run" => {
            let cfg = load(cfg_path)?;
            let core = throng_router::start(cfg).map_err(|e| format!("start: {e}"))?;
            core.note(format!("throng-router {} up as {}", env!("CARGO_PKG_VERSION"), core.cfg.name));
            loop {
                std::thread::sleep(Duration::from_secs(3600));
            }
        }
        "init" => {
            let cfg = load(cfg_path)?;
            let id = throng_router::init_state(&cfg).map_err(|e| e.to_string())?;
            println!("noise key {}", throng_swarmnet::b64(&id.noise_pub()));
            println!("api token {}", cfg.token_path().display());
            Ok(0)
        }
        "invite" => {
            let cfg = load(cfg_path)?;
            let name = args.get(1).ok_or("invite NAME")?;
            let roles: Vec<String> = flag(args, "--roles").unwrap_or_else(|| "run".into()).split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
            let ttl = flag(args, "--ttl").and_then(|t| t.parse().ok()).unwrap_or(86400);
            let id = throng_router::init_state(&cfg).map_err(|e| e.to_string())?;
            let mut db = throng_router::nodes::NodeDb::open(&cfg.state_dir);
            let code = throng_router::invite_code(&cfg, &id, &mut db, name, roles, ttl, None)?;
            fix_owner(&cfg);
            println!("{code}");
            eprintln!("on the worker: throng worker --join {code}");
            Ok(0)
        }
        "revoke" => {
            let cfg = load(cfg_path)?;
            let who = args.get(1).ok_or("revoke NAME")?;
            let mut db = throng_router::nodes::NodeDb::open(&cfg.state_dir);
            let n = db.revoke(who);
            fix_owner(&cfg);
            println!("revoked {} key(s)", n.len());
            Ok(if n.is_empty() { 2 } else { 0 })
        }
        "fetch" => {
            let cfg = load(cfg_path).unwrap_or_default();
            let url = args.get(1).ok_or("fetch URL")?;
            let p = throng_swarmnet::ssrf::Policy { allow_private: cfg.fetch.allow_private, allow_hosts: cfg.fetch.allow_hosts.clone(), deny_hosts: cfg.fetch.deny_hosts.clone() };
            match throng_router::llm::fetch(&p, url, cfg.fetch.max_bytes, Duration::from_secs(cfg.fetch.timeout_s)) {
                Ok((u, ct, text)) => {
                    println!("{u} ({ct})\n{}", text.chars().take(2000).collect::<String>());
                    Ok(0)
                }
                Err(e) => {
                    println!("refused: {e}");
                    Ok(3)
                }
            }
        }
        "status" | "nodes" | "net" | "jobs" | "log" | "tasks" => api(cfg_path, "GET", &format!("/api/{cmd}"), None),
        "metrics" => api(cfg_path, "GET", &format!("/api/metrics/{}", args.get(1).map(String::as_str).unwrap_or("24")), None),
        "job" => api(cfg_path, "GET", &format!("/api/jobs/{}", args.get(1).ok_or("job ID")?), None),
        "patch" => api(cfg_path, "GET", &format!("/api/jobs/{}/patch", args.get(1).ok_or("patch ID")?), None),
        "report" => api(cfg_path, "GET", &format!("/api/jobs/{}/report", args.get(1).ok_or("report ID")?), None),
        "cancel" => api(cfg_path, "POST", &format!("/api/jobs/{}/cancel", args.get(1).ok_or("cancel ID")?), Some(String::new())),
        "submit" => {
            let goal = flag(args, "--goal").ok_or("submit --goal TEXT")?;
            let mut job = serde_json::json!({"kind": flag(args, "--kind").unwrap_or_else(|| "code".into()), "goal": goal, "research": args.iter().any(|a| a == "--research")});
            if let Some(r) = flag(args, "--repo") {
                job["repo"] = serde_json::json!({"url": r, "rev": flag(args, "--rev").unwrap_or_default()});
            }
            if let Some(b) = flag(args, "--budget").and_then(|b| b.parse::<f64>().ok()) {
                job["budget_usd"] = b.into();
            }
            if let Some(n) = flag(args, "--needs") {
                job["needs"] = n.split(',').map(|s| s.trim()).filter(|s| !s.is_empty()).collect::<Vec<_>>().into();
            }
            if let Some(n) = flag(args, "--max-subtasks").and_then(|b| b.parse::<u32>().ok()) {
                job["max_subtasks"] = n.into();
            }
            api(cfg_path, "POST", "/api/jobs", Some(job.to_string()))
        }
        other => Err(format!("unknown command {other}\n\n{USAGE}")),
    }
}

/// Call the local coordinator's API with the token from the state dir.
fn api(cfg_path: &std::path::Path, method: &str, path: &str, body: Option<String>) -> Result<i32, String> {
    let cfg = load(cfg_path)?;
    let token = std::fs::read_to_string(cfg.token_path()).map_err(|e| format!("{}: {e} (run as root or the throng user)", cfg.token_path().display()))?;
    let addr = cfg.api_listen.replace("0.0.0.0", "127.0.0.1");
    let mut s = std::net::TcpStream::connect(&addr).map_err(|e| format!("{addr}: {e} (is the coordinator running?)"))?;
    s.set_read_timeout(Some(Duration::from_secs(30))).ok();
    let b = body.unwrap_or_default();
    let req =
        format!("{method} {path} HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{b}", token.trim(), b.len());
    s.write_all(req.as_bytes()).map_err(|e| e.to_string())?;
    let r = read_response(s, 64 << 20).map_err(|e| e.to_string())?;
    let text = String::from_utf8_lossy(&r.body);
    println!("{}", text.trim_end());
    Ok(if r.status < 300 { 0 } else { 2 })
}

/// Run as root, the CLI writes files the coordinator (user throng) must
/// read and update: give them to the state directory's owner.
fn fix_owner(cfg: &Config) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if let Ok(m) = std::fs::metadata(&cfg.state_dir) {
            for f in ["invites.json", "nodes.json", "identity.json", "api_token"] {
                let _ = std::os::unix::fs::chown(cfg.state_dir.join(f), Some(m.uid()), Some(m.gid()));
            }
        }
    }
    #[cfg(not(unix))]
    let _ = cfg;
}
