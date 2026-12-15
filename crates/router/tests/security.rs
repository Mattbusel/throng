//! End-to-end checks of the coordinator over real sockets: enrollment,
//! authorization, revocation, the API token, forged and misdirected
//! results, the gateway's task check, and the verified cost ladder.

use std::io::{Read, Write};
use std::sync::Arc;
use std::time::{Duration, Instant};
use throng_router::config::Config;
use throng_router::core::Core;
use throng_router::jobs::{Job, JobState, Sub};
use throng_swarmnet::caps::Caps;
use throng_swarmnet::code::Invite;
use throng_swarmnet::proto::{JobSpec, Msg, RepoRef, TaskKind, TaskResult, TaskSpec};
use throng_swarmnet::secure::{self, Preamble};
use throng_swarmnet::signed::Signed;
use throng_swarmnet::{b64, hash_hex, key32, Identity, Link};

fn start() -> (Arc<Core>, String, String) {
    let dir = std::env::temp_dir().join(format!("throng-router-test-{}", throng_swarmnet::random_id()));
    let cfg = Config { name: "test-router".into(), state_dir: dir, listen: "127.0.0.1:0".into(), api_listen: "127.0.0.1:0".into(), mdns: false, max_attempts: 3, ..Default::default() };
    let core = throng_router::start(cfg).unwrap();
    let (s, a) = core.bound.lock().unwrap().unwrap();
    (core, s.to_string(), a.to_string())
}

fn invite(core: &Core, name: &str, roles: &str) -> Invite {
    let code = throng_router::make_invite(core, name, roles.split(',').map(String::from).collect(), 600).unwrap();
    Invite::decode(&code).unwrap()
}

fn dial(addr: &str, id: &Identity, core: &Core) -> Link {
    let l = secure::dial(addr, &Preamble::Direct, id, Some(core.id.noise_pub()), Duration::from_secs(5)).unwrap();
    l.reader.set_timeout(Some(Duration::from_secs(10))).unwrap();
    l
}

fn caps(slots: u32) -> Caps {
    Caps { kind: "worker".into(), slots, cores: 8, toolchains: vec!["git".into(), "cargo".into()], ..Default::default() }
}

/// Join with an invite, then Hello; returns the link after Welcome.
fn join(addr: &str, core: &Core, id: &Identity, inv: &Invite) -> Link {
    let mut l = dial(addr, id, core);
    l.writer.send(&Msg::Join { invite: inv.s.clone(), name: "x".into(), sign_pub: b64(&id.sign_pub()) }).unwrap();
    match l.reader.recv::<Msg>().unwrap() {
        Msg::Enrolled { record } => {
            let e: throng_swarmnet::proto::Enrollment = record.open(Some(&core.id.sign_pub())).unwrap();
            assert_eq!(e.noise_pub, b64(&id.noise_pub()));
        }
        m => panic!("expected enrolled, got {m:?}"),
    }
    l.writer.send(&Msg::Hello { name: "x".into(), sign_pub: b64(&id.sign_pub()), caps: caps(2) }).unwrap();
    match l.reader.recv::<Msg>().unwrap() {
        Msg::Welcome { .. } => l,
        m => panic!("expected welcome, got {m:?}"),
    }
}

/// Next message that is not a ping (answering pings).
fn next(l: &mut Link) -> Msg {
    loop {
        match l.reader.recv::<Msg>().unwrap() {
            Msg::Ping { seq, ts } => l.writer.send(&Msg::Pong { seq, ts }).unwrap(),
            m => return m,
        }
    }
}

fn http(addr: &str, token: Option<&str>, path: &str) -> (u16, String) {
    let mut s = std::net::TcpStream::connect(addr).unwrap();
    let auth = token.map(|t| format!("Authorization: Bearer {t}\r\n")).unwrap_or_default();
    write!(s, "GET {path} HTTP/1.1\r\nHost: x\r\n{auth}Connection: close\r\n\r\n").unwrap();
    let mut out = String::new();
    s.read_to_string(&mut out).unwrap();
    let code = out.split_whitespace().nth(1).unwrap().parse().unwrap();
    (code, out)
}

#[test]
fn unauthenticated_unknown_and_wrong_scope_are_refused() {
    let (core, addr, api) = start();
    // An unknown key saying hello is refused.
    let stranger = Identity::generate();
    let mut l = dial(&addr, &stranger, &core);
    l.writer.send(&Msg::Hello { name: "s".into(), sign_pub: b64(&stranger.sign_pub()), caps: caps(1) }).unwrap();
    assert!(matches!(l.reader.recv::<Msg>().unwrap(), Msg::Denied { .. }));
    // A forged invite secret is refused.
    let mut l = dial(&addr, &stranger, &core);
    l.writer.send(&Msg::Join { invite: b64(&[7u8; 24]), name: "s".into(), sign_pub: b64(&stranger.sign_pub()) }).unwrap();
    assert!(matches!(l.reader.recv::<Msg>().unwrap(), Msg::Denied { reason } if reason.contains("unknown invite")));
    // A dialer that pins the wrong coordinator key never completes.
    let wrong = Identity::generate().noise_pub();
    assert!(secure::dial(&addr, &Preamble::Direct, &stranger, Some(wrong), Duration::from_secs(5)).is_err());
    // A run-only worker cannot submit jobs or read job lists.
    let w = Identity::generate();
    let inv = invite(&core, "w1", "run");
    let mut l = join(&addr, &core, &w, &inv);
    l.writer.send(&Msg::Submit { job: JobSpec { kind: "research".into(), goal: "x".into(), ..Default::default() } }).unwrap();
    assert!(matches!(next(&mut l), Msg::Error { reason } if reason.contains("submit")));
    l.writer.send(&Msg::Query { what: "jobs".into(), id: None }).unwrap();
    assert!(matches!(next(&mut l), Msg::Error { .. }));
    // A used invite cannot be used again, even by another key.
    let other = Identity::generate();
    let mut l2 = dial(&addr, &other, &core);
    l2.writer.send(&Msg::Join { invite: inv.s.clone(), name: "y".into(), sign_pub: b64(&other.sign_pub()) }).unwrap();
    assert!(matches!(l2.reader.recv::<Msg>().unwrap(), Msg::Denied { reason } if reason.contains("already used")));
    // A submit node can query but not administer.
    let c = Identity::generate();
    let mut lc = join(&addr, &core, &c, &invite(&core, "client", "submit"));
    lc.writer.send(&Msg::Query { what: "nodes".into(), id: None }).unwrap();
    match next(&mut lc) {
        Msg::Answer { data } => assert!(data["error"].as_str().unwrap().contains("forbidden")),
        m => panic!("{m:?}"),
    }
    // The control API has no unauthenticated route.
    for p in ["/api/status", "/api/jobs", "/api/nodes", "/", "/api/net"] {
        assert_eq!(http(&api, None, p).0, 401, "{p}");
        assert_eq!(http(&api, Some("wrong-token"), p).0, 401, "{p}");
    }
    let tok = std::fs::read_to_string(core.cfg.token_path()).unwrap();
    let (code, body) = http(&api, Some(tok.trim()), "/api/status");
    assert_eq!(code, 200);
    assert!(body.contains("\"workers\": 1"), "{body}");
}

#[test]
fn revoked_node_is_dropped_and_cannot_return() {
    let (core, addr, _) = start();
    let w = Identity::generate();
    let mut l = join(&addr, &core, &w, &invite(&core, "w2", "run"));
    assert_eq!(core.nodes.lock().unwrap().revoke("w2").len(), 1);
    // Dropped within one pinger cycle.
    let t = Instant::now();
    loop {
        match l.reader.recv::<Msg>() {
            Ok(Msg::Denied { .. }) | Err(_) => break,
            Ok(_) => {}
        }
        assert!(t.elapsed() < Duration::from_secs(15));
    }
    let mut l = dial(&addr, &w, &core);
    l.writer.send(&Msg::Hello { name: "w2".into(), sign_pub: b64(&w.sign_pub()), caps: caps(1) }).unwrap();
    assert!(matches!(l.reader.recv::<Msg>().unwrap(), Msg::Denied { .. }));
}

fn add_job(core: &Core) -> String {
    let id = "jtest".to_string();
    let job = Job {
        id: id.clone(),
        spec: JobSpec { kind: "code".into(), repo: Some(RepoRef { url: "git://example/repo".into(), rev: String::new() }), goal: "add a function".into(), ..Default::default() },
        state: JobState::Running,
        submitted_by: "test".into(),
        created: 0,
        updated: 0,
        budget_usd: 1.0,
        spent_usd: 0.0,
        subs: vec![Sub { title: "one".into(), prompt: "do it".into(), state: "pending".into(), ..Default::default() }],
        integration: vec![],
        patch: None,
        report: None,
        error: None,
        log: vec![],
        fetches: 0,
        retries: 0,
        retry_at: 0,
    };
    core.jobs.lock().unwrap().map.insert(id.clone(), job);
    core.poke();
    id
}

fn result_for(task: &Signed, spec: &TaskSpec, verified: Option<bool>, diff: &str) -> TaskResult {
    TaskResult {
        task_id: spec.task_id.clone(),
        job_id: spec.job_id.clone(),
        task_hash: task.body_hash(),
        node: "w".into(),
        ok: true,
        verified,
        summary: "1 passed".into(),
        diff: diff.into(),
        diff_hash: hash_hex(diff.as_bytes()),
        ..Default::default()
    }
}

fn wait_task(l: &mut Link, core: &Core) -> (Signed, TaskSpec) {
    loop {
        if let Msg::Task { task } = next(l) {
            let spec: TaskSpec = task.open(Some(&core.id.sign_pub())).unwrap();
            return (task, spec);
        }
    }
}

#[test]
fn ladder_forgery_and_acceptance() {
    let (core, addr, _) = start();
    let w = Identity::generate();
    let mut l = join(&addr, &core, &w, &invite(&core, "w3", "run"));
    let job = add_job(&core);
    // First rung.
    let (task, spec) = wait_task(&mut l, &core);
    assert_eq!(spec.to, b64(&w.noise_pub()));
    let TaskKind::Agent { model, .. } = &spec.kind else { panic!() };
    assert_eq!(model, &core.cfg.ladder[0]);
    // The gateway refuses a model call for a task this node does not run.
    l.writer
        .send(&Msg::ModelReq { id: 1, task_id: "t-not-mine".into(), api: "anthropic".into(), path: "/v1/messages".into(), body: "{\"model\":\"claude-haiku-5-5\"}".into(), version: None, beta: None })
        .unwrap();
    assert!(matches!(next(&mut l), Msg::ModelResp { status: 403, .. }));
    // ...and a model that is not on the ladder, for a task it does run.
    l.writer
        .send(&Msg::ModelReq { id: 2, task_id: spec.task_id.clone(), api: "anthropic".into(), path: "/v1/messages".into(), body: "{\"model\":\"claude-fable-5-2\"}".into(), version: None, beta: None })
        .unwrap();
    assert!(matches!(next(&mut l), Msg::ModelResp { status: 403, .. }));
    // ...and a path outside the allowlist.
    l.writer
        .send(&Msg::ModelReq {
            id: 3,
            task_id: spec.task_id.clone(),
            api: "anthropic".into(),
            path: "/v1/organizations".into(),
            body: "{\"model\":\"claude-haiku-5-5\"}".into(),
            version: None,
            beta: None,
        })
        .unwrap();
    assert!(matches!(next(&mut l), Msg::ModelResp { status: 403, .. }));
    // A result signed by another key is ignored.
    let forger = Identity::generate();
    l.writer.send(&Msg::Result { result: Signed::seal(&forger, &result_for(&task, &spec, Some(true), "+x\n")) }).unwrap();
    // A result for a different task body (wrong hash) is ignored.
    let mut wrong = result_for(&task, &spec, Some(true), "+x\n");
    wrong.task_hash = hash_hex(b"other task");
    l.writer.send(&Msg::Result { result: Signed::seal(&w, &wrong) }).unwrap();
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(core.jobs.lock().unwrap().map[&job].subs[0].state, "running");
    let log = core.log.lock().unwrap().iter().cloned().collect::<Vec<_>>().join("\n");
    assert!(log.contains("result rejected"), "{log}");
    // The engine rejects the change: the subtask moves up one rung.
    l.writer.send(&Msg::Result { result: Signed::seal(&w, &result_for(&task, &spec, Some(false), "+bad\n")) }).unwrap();
    let (task2, spec2) = wait_task(&mut l, &core);
    let TaskKind::Agent { model, .. } = &spec2.kind else { panic!() };
    assert_eq!(model, &core.cfg.ladder[1]);
    // A replay of the old (already answered) task's result changes nothing.
    l.writer.send(&Msg::Result { result: Signed::seal(&w, &result_for(&task, &spec, Some(true), "+x\n")) }).unwrap();
    // Verified result on rung 2: accepted, then the integration check.
    let diff = "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1 +1,2 @@\n fn a() {}\n+fn b() {}\n";
    l.writer.send(&Msg::Result { result: Signed::seal(&w, &result_for(&task2, &spec2, Some(true), diff)) }).unwrap();
    let (task3, spec3) = wait_task(&mut l, &core);
    let TaskKind::Check { patches } = &spec3.kind else { panic!("expected the integration check") };
    assert_eq!(patches, &vec![diff.to_string()]);
    l.writer.send(&Msg::Result { result: Signed::seal(&w, &result_for(&task3, &spec3, Some(true), diff)) }).unwrap();
    let t = Instant::now();
    while core.jobs.lock().unwrap().map[&job].state != JobState::Done {
        assert!(t.elapsed() < Duration::from_secs(5), "{:?}", core.jobs.lock().unwrap().map[&job].log);
        std::thread::sleep(Duration::from_millis(50));
    }
    let j = core.jobs.lock().unwrap().map[&job].clone();
    assert_eq!(j.patch.as_deref(), Some(diff));
    assert_eq!(j.subs[0].attempts.len(), 2);
    assert!(j.subs[0].attempts[0].outcome.starts_with("rejected"));
    assert_eq!(j.subs[0].attempts[1].outcome, "accepted");
    let _ = key32;
}

#[test]
fn relay_reaches_a_coordinator_with_no_reachable_address() {
    // R is reachable; C only dials out to R and registers as a relay target.
    let (r, r_addr, _) = start();
    let inv_c = throng_router::make_invite(&r, "C", vec!["relay".into()], 600).unwrap();
    let dir = std::env::temp_dir().join(format!("throng-router-test-{}", throng_swarmnet::random_id()));
    let cfg = Config {
        name: "C".into(),
        state_dir: dir,
        listen: "127.0.0.1:0".into(),
        api_listen: "127.0.0.1:0".into(),
        mdns: false,
        peers: vec![throng_router::config::Peer { name: "R".into(), addr: r_addr.clone(), key: r.noise_b64(), invite: inv_c, lend: false, relay: true }],
        ..Default::default()
    };
    let c = throng_router::start(cfg).unwrap();
    let t = Instant::now();
    while !r.live.lock().unwrap().values().any(|l| l.name == "C") {
        assert!(t.elapsed() < Duration::from_secs(10), "C never linked to R");
        std::thread::sleep(Duration::from_millis(100));
    }
    // A worker that knows only R's address joins C through R. The Noise
    // session is end to end: the worker pins C's key, not R's.
    let w = Identity::generate();
    let inv = invite(&c, "w-relayed", "run");
    let mut l = secure::dial(&r_addr, &Preamble::Relay(c.id.noise_pub()), &w, Some(c.id.noise_pub()), Duration::from_secs(10)).unwrap();
    l.reader.set_timeout(Some(Duration::from_secs(10))).unwrap();
    l.writer.send(&Msg::Join { invite: inv.s.clone(), name: "w".into(), sign_pub: b64(&w.sign_pub()) }).unwrap();
    match l.reader.recv::<Msg>().unwrap() {
        Msg::Enrolled { record } => {
            let e: throng_swarmnet::proto::Enrollment = record.open(Some(&c.id.sign_pub())).unwrap();
            assert_eq!(e.coordinator, "C");
        }
        m => panic!("{m:?}"),
    }
    // Pinning R's key through the relay fails: R cannot impersonate C.
    assert!(secure::dial(&r_addr, &Preamble::Relay(c.id.noise_pub()), &w, Some(r.id.noise_pub()), Duration::from_secs(10)).is_err());
    // Relaying to a key that is not a registered relay target is refused.
    let nobody = Identity::generate().noise_pub();
    assert!(secure::dial(&r_addr, &Preamble::Relay(nobody), &w, Some(nobody), Duration::from_secs(5)).is_err());
}
