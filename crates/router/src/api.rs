//! The control API: HTTP with a bearer token on every route (no
//! unauthenticated endpoint), and the same queries over the swarm link for
//! enrolled nodes with the submit or admin role.

use crate::core::{Core, VERSION};
use serde_json::{json, Value};
use std::net::TcpListener;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;
use throng_swarmnet::minihttp::{read_request, write_response};
use throng_swarmnet::proto::{role, JobSpec};

pub fn status(core: &Core) -> Value {
    let live = core.live.lock().unwrap();
    let jobs = core.jobs.lock().unwrap();
    let net = core.net.lock().unwrap();
    let mut by_state = serde_json::Map::new();
    for j in jobs.map.values() {
        let k = serde_json::to_value(j.state).unwrap_or_default().as_str().unwrap_or("").to_string();
        let n = by_state.get(&k).and_then(|v| v.as_u64()).unwrap_or(0) + 1;
        by_state.insert(k, json!(n));
    }
    let sp = core.spend.lock().unwrap().clone();
    let workers = live.values().filter(|l| l.has(role::RUN) && l.caps.kind == "worker").count();
    let peers = live.values().filter(|l| l.caps.kind == "peer").count();
    json!({
        "name": core.cfg.name, "version": VERSION, "uptime_s": core.started.elapsed().as_secs(),
        "noise_pub": core.noise_b64(), "sign_pub": core.sign_b64(), "listen": core.cfg.listen,
        "links": live.len(), "workers": workers, "peers": peers,
        "slots": live.values().filter(|l| l.has(role::RUN)).map(|l| l.caps.slots).sum::<u32>(),
        "running_tasks": jobs.inflight.len(), "jobs": by_state,
        "spend": {"today_usd": sp.today_usd, "total_usd": sp.total_usd, "calls": sp.calls, "daily_budget_usd": core.cfg.daily_budget_usd},
        "ladder": core.cfg.ladder, "planner_model": core.cfg.planner_model,
        "upstream": core.upstream.lock().unwrap().keys().cloned().collect::<Vec<_>>(),
        "router": {"rss_kb": net.rss_kb, "cpu_pct": net.cpu_pct, "threads": net.threads, "load1": net.load1, "mem_total_mb": net.mem_total_mb, "mem_avail_mb": net.mem_avail_mb, "conntrack": net.conntrack, "conntrack_max": net.conntrack_max},
        "schedules": core.cfg.schedules.iter().map(|s| json!({"name": s.name, "cron": s.cron, "kind": s.job.kind})).collect::<Vec<_>>(),
    })
}

pub fn nodes(core: &Core) -> Value {
    let live = core.live.lock().unwrap();
    let busy = core.jobs.lock().unwrap().busy_by_node();
    let net = core.net.lock().unwrap();
    let db = core.nodes.lock().unwrap();
    let mut out = vec![];
    for n in &db.nodes {
        let l = live.get(&n.noise_pub);
        let ip = l.and_then(|l| l.addr.rsplit_once(':').map(|(h, _)| h.trim_matches(['[', ']']).to_string())).unwrap_or_default();
        out.push(json!({
            "name": n.name, "roles": n.roles, "key": n.noise_pub, "enrolled_at": n.enrolled_at, "revoked_at": n.revoked_at,
            "online": l.is_some(), "addr": l.map(|l| l.addr.clone()), "connected_at": l.map(|l| l.connected_at),
            "caps": l.map(|l| serde_json::to_value(&l.caps).unwrap_or_default()),
            "busy": busy.get(&n.noise_pub).copied().unwrap_or(0),
            "rtt_ms": l.and_then(|l| l.rtt_ms()), "loss": l.map(|l| l.loss()),
            "link": l.and_then(|_| net.link_info(&ip)),
            "spend_today_usd": core.spend.lock().unwrap().by_node.get(&n.name).copied().unwrap_or(0.0),
        }));
    }
    Value::Array(out)
}

pub fn net(core: &Core) -> Value {
    serde_json::to_value(&*core.net.lock().unwrap()).unwrap_or_default()
}

/// One query, answered for an admin or for the node `by` (submit role:
/// only its own jobs).
pub fn query(core: &Arc<Core>, what: &str, id: Option<&str>, admin: bool, by: &str) -> Value {
    let own = |sub: &str| admin || sub == by;
    match what {
        "status" => status(core),
        "nodes" if admin => nodes(core),
        "net" if admin => net(core),
        "log" if admin => json!(core.log.lock().unwrap().iter().cloned().collect::<Vec<_>>()),
        "jobs" => {
            let jobs = core.jobs.lock().unwrap();
            Value::Array(jobs.map.values().rev().filter(|j| own(&j.submitted_by)).take(100).map(|j| j.summary()).collect())
        }
        "job" | "patch" | "report" => {
            let jobs = core.jobs.lock().unwrap();
            match id.and_then(|i| jobs.map.get(i)).filter(|j| own(&j.submitted_by)) {
                Some(j) if what == "job" => serde_json::to_value(j).unwrap_or_default(),
                Some(j) if what == "patch" => json!({"id": j.id, "state": j.state, "patch": j.patch}),
                Some(j) => json!({"id": j.id, "state": j.state, "report": j.report}),
                None => json!({"error": "no such job"}),
            }
        }
        "cancel" => {
            let ok = {
                let jobs = core.jobs.lock().unwrap();
                id.and_then(|i| jobs.map.get(i)).map(|j| own(&j.submitted_by)).unwrap_or(false)
            };
            json!({"cancelled": ok && id.map(|i| crate::jobs::cancel(core, i)).unwrap_or(false)})
        }
        "invite" if admin => {
            let v: Value = id.and_then(|s| serde_json::from_str(s).ok()).unwrap_or_default();
            let name = v["name"].as_str().unwrap_or("");
            let roles: Vec<String> = v["roles"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_else(|| vec![role::RUN.into()]);
            match crate::make_invite(core, name, roles, v["ttl_s"].as_u64().unwrap_or(86400)) {
                Ok(code) => json!({"invite": code}),
                Err(e) => json!({"error": e}),
            }
        }
        "revoke" if admin => {
            let keys = core.nodes.lock().unwrap().revoke(id.unwrap_or(""));
            core.enforce_revocations();
            json!({"revoked": keys.len()})
        }
        _ => json!({"error": format!("unknown or forbidden query {what}")}),
    }
}

pub fn token(core: &Core) -> String {
    std::fs::read_to_string(core.cfg.token_path()).unwrap_or_default().trim().to_string()
}

pub fn serve(core: Arc<Core>, l: TcpListener) -> std::io::Result<()> {
    core.note(format!("control API on http://{} (bearer token in {})", l.local_addr()?, core.cfg.token_path().display()));
    let open = Arc::new(AtomicU32::new(0));
    for s in l.incoming() {
        let Ok(mut s) = s else { continue };
        if open.load(Ordering::Relaxed) >= 16 {
            let _ = write_response(&mut s, 503, "application/json", b"{\"error\":\"busy\"}");
            continue;
        }
        let c = core.clone();
        let o = open.clone();
        o.fetch_add(1, Ordering::Relaxed);
        let _ = std::thread::Builder::new().stack_size(256 * 1024).spawn(move || {
            let _ = s.set_read_timeout(Some(Duration::from_secs(10)));
            let _ = s.set_write_timeout(Some(Duration::from_secs(10)));
            handle(&c, &mut s);
            o.fetch_sub(1, Ordering::Relaxed);
        });
    }
    Ok(())
}

fn handle(core: &Arc<Core>, s: &mut std::net::TcpStream) {
    let Ok(req) = read_request(&mut *s, 1 << 20) else {
        let _ = write_response(s, 400, "application/json", b"{\"error\":\"bad request\"}");
        return;
    };
    let tok = token(core);
    let ok = !tok.is_empty() && req.bearer().map(|b| throng_swarmnet::ct_eq(b.as_bytes(), tok.as_bytes())).unwrap_or(false);
    if !ok {
        std::thread::sleep(Duration::from_millis(300));
        let _ = write_response(s, 401, "application/json", b"{\"error\":\"bearer token required\"}");
        return;
    }
    let path = req.path.split('?').next().unwrap_or("").to_string();
    let parts: Vec<&str> = path.trim_matches('/').split('/').collect();
    let (code, body): (u16, Value) = match (req.method.as_str(), parts.as_slice()) {
        ("GET", ["api", "status"]) => (200, status(core)),
        ("GET", ["api", "nodes"]) => (200, nodes(core)),
        ("GET", ["api", "net"]) => (200, net(core)),
        ("GET", ["api", "log"]) => (200, query(core, "log", None, true, "admin")),
        ("GET", ["api", "tasks"]) => (200, core.jobs.lock().unwrap().tasks()),
        ("GET", ["api", "metrics"]) => (200, core.jobs.lock().unwrap().metrics(throng_swarmnet::now_s().saturating_sub(86_400))),
        ("GET", ["api", "metrics", h]) => match h.parse::<u64>() {
            Ok(h) => (200, core.jobs.lock().unwrap().metrics(throng_swarmnet::now_s().saturating_sub(h * 3600))),
            Err(_) => (400, json!({"error": "hours: a whole number"})),
        },
        ("GET", ["api", "jobs"]) => (200, query(core, "jobs", None, true, "admin")),
        ("GET", ["api", "jobs", id]) => (200, query(core, "job", Some(id), true, "admin")),
        ("GET", ["api", "jobs", id, "patch"]) => {
            let v = query(core, "patch", Some(id), true, "admin");
            let p = v["patch"].as_str().unwrap_or("").to_string();
            let _ = write_response(s, if v["patch"].is_string() { 200 } else { 404 }, "text/x-diff; charset=utf-8", p.as_bytes());
            return;
        }
        ("GET", ["api", "jobs", id, "report"]) => (200, query(core, "report", Some(id), true, "admin")),
        ("POST", ["api", "jobs"]) => match serde_json::from_slice::<JobSpec>(&req.body) {
            Ok(spec) => match crate::jobs::submit(core, spec, "api") {
                Ok(id) => (201, json!({"id": id})),
                Err(e) => (400, json!({"error": e})),
            },
            Err(e) => (400, json!({"error": format!("job spec: {e}")})),
        },
        ("POST", ["api", "jobs", id, "cancel"]) => (200, query(core, "cancel", Some(id), true, "admin")),
        ("POST", ["api", "invite"]) => (200, query(core, "invite", Some(&String::from_utf8_lossy(&req.body)), true, "admin")),
        ("POST", ["api", "revoke", who]) => (200, query(core, "revoke", Some(who), true, "admin")),
        ("POST", ["api", "x402", "settle"]) => crate::services::settle_own(core, &req.body),
        ("POST", ["api", "x402", "verify"]) => crate::services::verify_own(core, &req.body),
        _ => (404, json!({"error": "not found"})),
    };
    let _ = write_response(s, code, "application/json", serde_json::to_string_pretty(&body).unwrap_or_default().as_bytes());
}
