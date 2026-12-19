//! Remote cache level: an in-process axum server on 127.0.0.1:0 speaking the
//! documented protocol, and engines with separate data dirs sharing through it.

use axum::{
    body::Bytes,
    extract::{Path as UrlPath, State},
    http::{header, HeaderMap, StatusCode},
    routing::get,
    Router,
};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use throng_engine::cache::UnitResult;
use throng_engine::remote_cache::{RemoteCache, RemoteConfig};
use throng_engine::tree::{BaseTree, HashMemo, WorkspaceState};
use throng_engine::{Engine, EngineConfig, Outcome, Priority};

#[derive(Default)]
struct Store {
    map: Mutex<HashMap<String, Vec<u8>>>,
    puts: Mutex<usize>,
    token: String,
}

fn ok_token(s: &Store, h: &HeaderMap) -> bool {
    h.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()) == Some(format!("Bearer {}", s.token).as_str())
}

async fn start(token: &str) -> (String, Arc<Store>) {
    let store = Arc::new(Store { token: token.into(), ..Default::default() });
    async fn get_r(State(s): State<Arc<Store>>, UrlPath(k): UrlPath<String>, h: HeaderMap) -> (StatusCode, Vec<u8>) {
        if !ok_token(&s, &h) {
            return (StatusCode::UNAUTHORIZED, vec![]);
        }
        match s.map.lock().get(&k) {
            Some(b) => (StatusCode::OK, b.clone()),
            None => (StatusCode::NOT_FOUND, vec![]),
        }
    }
    async fn put_r(State(s): State<Arc<Store>>, UrlPath(k): UrlPath<String>, h: HeaderMap, body: Bytes) -> StatusCode {
        if !ok_token(&s, &h) {
            return StatusCode::UNAUTHORIZED;
        }
        *s.puts.lock() += 1;
        s.map.lock().insert(k, body.to_vec());
        StatusCode::NO_CONTENT
    }
    let app = Router::new().route("/v1/results/{key}", get(get_r).put(put_r)).with_state(store.clone());
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move {
        axum::serve(l, app).await.unwrap();
    });
    (url, store)
}

fn write(root: &Path, rel: &str, s: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, s).unwrap();
}

fn project_files(root: &Path, run: &str) {
    write(root, "throng.toml", &format!("[check.t]\nrun = \"{run}\"\ninputs = [\"src/**\"]\n"));
    write(root, "src/a.txt", "hello\n");
}

fn engine(data: &Path, remote: Option<RemoteConfig>) -> Engine {
    let mut cfg = EngineConfig::default_in(data.to_path_buf());
    cfg.remote_cache = remote;
    Engine::new(cfg)
}

async fn check(e: &Engine, repo: &Path) -> throng_engine::CheckResult {
    let p = e.open_project(repo, "p").unwrap();
    let memo = HashMemo::default();
    let st = WorkspaceState::new(BaseTree::index(repo, &memo).unwrap());
    e.check(&p, &st, "t", "agent", Priority::Blocking, false).await.unwrap()
}

fn cfg(url: &str, token: &str) -> Option<RemoteConfig> {
    Some(RemoteConfig { url: url.into(), token: Some(token.into()) })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn result_from_engine_a_is_a_remote_hit_for_engine_b() {
    let (url, store) = start("sekrit").await;
    let (ra, rb) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    project_files(ra.path(), "echo hi");
    project_files(rb.path(), "echo hi");
    let (da, db) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let a = engine(da.path(), cfg(&url, "sekrit"));
    let r = check(&a, ra.path()).await;
    assert!(r.ok && r.outcome == Outcome::Ran, "{}", r.summary);
    assert_eq!(*store.puts.lock(), 1);

    let b = engine(db.path(), cfg(&url, "sekrit"));
    let r = check(&b, rb.path()).await;
    assert!(r.ok, "{}", r.summary);
    assert_eq!(r.outcome, Outcome::RemoteHit, "{}", r.summary);
    assert_eq!(r.units_ran, 0);
    assert_eq!(b.stats().remote_hits, 1);
    assert_eq!(b.stats().builds_saved, 1);
    assert_eq!(b.stats().units_run, 0);
    // Now local: the second ask is a plain hit.
    assert_eq!(check(&b, rb.path()).await.outcome, Outcome::Hit);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn environment_failures_are_never_uploaded() {
    let (url, store) = start("t").await;
    let rc = RemoteCache::new(&RemoteConfig { url: url.clone(), token: Some("t".into()) }).unwrap();
    let key = [7u8; 32];
    let mk = |code: i32, out: &str| UnitResult {
        src: String::new(),
        unit: "u".into(),
        key: throng_engine::tree::hex(&key),
        ok: code == 0,
        exit_code: code,
        counts: None,
        failing: vec![],
        flaky: vec![],
        output: out.into(),
        duration_ms: 1,
        ran_at_ms: 0,
        ran_for: "a".into(),
    };
    rc.put(&key, &mk(-1, "spawn failed")).await;
    rc.put(&key, &mk(-2, "x\n[throng: timed out]")).await;
    rc.put(&key, &mk(-1, "engine: unit did not produce a result")).await;
    assert_eq!(*store.puts.lock(), 0);
    rc.put(&key, &mk(1, "assertion failed")).await;
    assert_eq!(*store.puts.lock(), 1);
    assert!(rc.get(&key).await.is_some());

    // A real timed-out run through the engine uploads nothing either.
    let repo = tempfile::tempdir().unwrap();
    let sleeper = if cfg!(windows) { "ping -n 30 127.0.0.1" } else { "sleep 30" };
    project_files(repo.path(), sleeper);
    let data = tempfile::tempdir().unwrap();
    let mut c = EngineConfig::default_in(data.path().to_path_buf());
    c.remote_cache = cfg(&url, "t");
    c.job_timeout = std::time::Duration::from_secs(1);
    let e = Engine::new(c);
    let before = *store.puts.lock();
    let r = check(&e, repo.path()).await;
    assert!(!r.ok);
    assert_eq!(*store.puts.lock(), before);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dead_remote_falls_back_to_local() {
    // Grab a port, then close it so nothing listens there.
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    drop(l);
    let repo = tempfile::tempdir().unwrap();
    project_files(repo.path(), "echo hi");
    let data = tempfile::tempdir().unwrap();
    let e = engine(data.path(), cfg(&url, "x"));
    let r = check(&e, repo.path()).await;
    assert!(r.ok && r.outcome == Outcome::Ran, "{}", r.summary);
    assert_eq!(check(&e, repo.path()).await.outcome, Outcome::Hit);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wrong_token_gets_no_hits() {
    let (url, store) = start("right").await;
    let (ra, rb) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    project_files(ra.path(), "echo hi");
    project_files(rb.path(), "echo hi");
    let (da, db) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let a = engine(da.path(), cfg(&url, "right"));
    assert!(check(&a, ra.path()).await.ok);
    assert_eq!(*store.puts.lock(), 1);
    let b = engine(db.path(), cfg(&url, "wrong"));
    let r = check(&b, rb.path()).await;
    assert_eq!(r.outcome, Outcome::Ran, "{}", r.summary);
    assert_eq!(b.stats().remote_hits, 0);
    assert_eq!(*store.puts.lock(), 1);
}
