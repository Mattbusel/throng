//! `throng ci` and throng cloud: run history is opt-in.
//!
//! The real binary runs a whole `throng ci` job (scripted model, no network)
//! against a mock GitHub API, a mock throng cloud and a recording HTTP proxy
//! that every other outbound request would go through. Without a run key no
//! request may reach anything but the GitHub mock (the default cloud URL is
//! left in place, so a report would hit the proxy). With a run key the one
//! report carries the run key and never the GitHub token.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const GH_TOKEN: &str = "ghs_e2eSecret7f3aToken";

#[derive(Clone, Debug)]
struct Req {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: String,
}

/// A tiny HTTP/1.1 server on 127.0.0.1 that records every request.
struct Server {
    url: String,
    reqs: Arc<Mutex<Vec<Req>>>,
    stop: Arc<AtomicBool>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl Server {
    fn start(route: fn(&Req) -> (u16, String)) -> Server {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        l.set_nonblocking(true).unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        let reqs: Arc<Mutex<Vec<Req>>> = Arc::default();
        let stop = Arc::new(AtomicBool::new(false));
        let (r2, s2) = (reqs.clone(), stop.clone());
        std::thread::spawn(move || {
            while !s2.load(Ordering::Relaxed) {
                match l.accept() {
                    Ok((s, _)) => {
                        let r3 = r2.clone();
                        std::thread::spawn(move || handle(s, &r3, route));
                    }
                    Err(_) => std::thread::sleep(Duration::from_millis(10)),
                }
            }
        });
        Server { url, reqs, stop }
    }

    fn requests(&self) -> Vec<Req> {
        self.reqs.lock().unwrap().clone()
    }
}

fn handle(s: TcpStream, reqs: &Mutex<Vec<Req>>, route: fn(&Req) -> (u16, String)) {
    let _ = s.set_nonblocking(false);
    let _ = s.set_read_timeout(Some(Duration::from_secs(10)));
    let mut r = BufReader::new(s.try_clone().unwrap());
    let mut line = String::new();
    if r.read_line(&mut line).unwrap_or(0) == 0 {
        return;
    }
    let mut parts = line.split_whitespace();
    let (method, path) = (parts.next().unwrap_or("").to_string(), parts.next().unwrap_or("").to_string());
    let mut headers = Vec::new();
    loop {
        let mut h = String::new();
        if r.read_line(&mut h).unwrap_or(0) == 0 || h.trim().is_empty() {
            break;
        }
        if let Some((k, v)) = h.split_once(':') {
            headers.push((k.trim().to_ascii_lowercase(), v.trim().to_string()));
        }
    }
    let len = headers.iter().find(|h| h.0 == "content-length").and_then(|h| h.1.parse::<usize>().ok()).unwrap_or(0);
    let mut body = vec![0u8; len];
    let _ = r.read_exact(&mut body);
    let req = Req { method, path, headers, body: String::from_utf8_lossy(&body).to_string() };
    reqs.lock().unwrap().push(req.clone());
    let (code, text) = route(&req);
    let resp = format!("HTTP/1.1 {code} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}", text.len());
    let mut w = s.try_clone().unwrap();
    let _ = w.write_all(resp.as_bytes());
    let _ = w.flush();
}

fn github(r: &Req) -> (u16, String) {
    let p = r.path.split('?').next().unwrap_or("");
    match (r.method.as_str(), p) {
        ("GET", "/repos/o/r") => (200, r#"{"full_name":"o/r","default_branch":"main"}"#.into()),
        ("GET", p) if p.ends_with("/permission") => (200, r#"{"permission":"write"}"#.into()),
        ("GET", "/repos/o/r/pulls") => (200, "[]".into()),
        ("POST", "/repos/o/r/pulls") => (201, r#"{"number":8,"html_url":"https://github.com/o/r/pull/8"}"#.into()),
        ("POST", p) if p.ends_with("/reactions") => (201, r#"{"id":1}"#.into()),
        ("POST", p) if p.ends_with("/comments") => (201, r#"{"id":99,"html_url":"https://github.com/o/r/issues/15#issuecomment-99"}"#.into()),
        _ => (404, r#"{"message":"Not Found"}"#.into()),
    }
}

fn cloud(r: &Req) -> (u16, String) {
    match (r.method.as_str(), r.path.as_str()) {
        ("POST", "/api/runs") => (201, r#"{"ok":true}"#.into()),
        _ => (404, "{}".into()),
    }
}

fn refuse(_: &Req) -> (u16, String) {
    (403, "{}".into())
}

fn git(dir: &Path, args: &[&str]) {
    let o = Command::new("git").current_dir(dir).args(args).output().expect("git");
    assert!(o.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&o.stderr));
}

struct Run {
    code: i32,
    stdout: String,
    stderr: String,
}

/// One `throng ci` job on a fresh repository: a dispatch for issue 15.
fn run_ci(gh: &Server, proxy: &Server, cloud_url: Option<&str>, run_key: Option<&str>) -> Run {
    let t = tempfile::tempdir().unwrap();
    let ws = t.path().join("ws");
    let remote = t.path().join("remote.git");
    std::fs::create_dir_all(ws.join(".github")).unwrap();
    git(t.path(), &["init", "-q", "--bare", remote.to_str().unwrap()]);
    git(&ws, &["init", "-q", "-b", "main"]);
    git(&ws, &["config", "user.email", "t@example.com"]);
    git(&ws, &["config", "user.name", "t"]);
    git(&ws, &["config", "commit.gpgsign", "false"]);
    std::fs::write(ws.join("notes.txt"), "a\n").unwrap();
    std::fs::write(ws.join(".github/throng.toml"), "provider = \"mock-ci-report\"\nmodel = \"m\"\nagents = 1\nmax_steps = 3\nminutes = 2\nbudget_usd = 1.0\n").unwrap();
    git(&ws, &["add", "-A"]);
    git(&ws, &["commit", "-q", "-m", "init"]);
    git(&ws, &["push", "-q", remote.to_str().unwrap(), "main:refs/heads/main"]);
    let script = t.path().join("script.json");
    std::fs::write(&script, r#"{"kind":"mock-ci-report","scripts":[{"match":"","replies":[{"text":"No change is needed."}]}]}"#).unwrap();
    let ev = t.path().join("event.json");
    std::fs::write(&ev, r#"{"inputs":{"goal":"Add a line to notes.txt","issue":"15"},"repository":{"full_name":"o/r","default_branch":"main"}}"#).unwrap();
    let home = t.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let cfg = home.join("config.toml");
    std::fs::write(&cfg, "").unwrap();

    let mut cmd = Command::new(env!("CARGO_BIN_EXE_throng"));
    // Nothing from the outer environment that could select a model, a
    // cloud, a proxy or a key, or write into an outer Actions job.
    for (k, _) in std::env::vars_os() {
        let k = k.to_string_lossy().to_string();
        let u = k.to_ascii_uppercase();
        if u.starts_with("GITHUB_") || u.starts_with("THRONG_") || u.starts_with("ACTIONS_") || u.ends_with("_API_KEY") || u.ends_with("_PROXY") || u == "CLAUDE_CODE_OAUTH_TOKEN" || u == "GH_TOKEN" {
            cmd.env_remove(&k);
        }
    }
    for k in ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "http_proxy", "https_proxy", "all_proxy"] {
        cmd.env(k, &proxy.url);
    }
    cmd.env("NO_PROXY", "127.0.0.1,localhost").env("no_proxy", "127.0.0.1,localhost");
    cmd.env("GITHUB_TOKEN", GH_TOKEN).env("THRONG_TEST_SCRIPT", &script).env("THRONG_HOME", &home).env("THRONG_CONFIG", &cfg).env("THRONG_GC", "off");
    if let Some(k) = run_key {
        cmd.env("THRONG_RUN_KEY", k);
    }
    cmd.arg("--data-dir").arg(t.path().join("data")).arg("ci");
    cmd.arg("--event-path").arg(&ev).args(["--event-name", "workflow_dispatch", "--repository", "o/r"]);
    cmd.arg("--workspace").arg(&ws).arg("--api-url").arg(&gh.url).arg("--push-url").arg(&remote);
    if let Some(u) = cloud_url {
        cmd.arg("--cloud-url").arg(u);
    }
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().expect("spawn throng");
    let mut out = child.stdout.take().unwrap();
    let mut err = child.stderr.take().unwrap();
    let to = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = out.read_to_string(&mut s);
        s
    });
    let te = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = err.read_to_string(&mut s);
        s
    });
    let t0 = Instant::now();
    let status = loop {
        if let Some(s) = child.try_wait().unwrap() {
            break s;
        }
        if t0.elapsed() > Duration::from_secs(300) {
            let _ = child.kill();
            let _ = child.wait();
            panic!("throng ci did not finish in 300 s; stderr:\n{}", te.join().unwrap_or_default());
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    Run { code: status.code().unwrap_or(-1), stdout: to.join().unwrap_or_default(), stderr: te.join().unwrap_or_default() }
}

fn carries_token(r: &Req) -> bool {
    r.body.contains(GH_TOKEN) || r.headers.iter().any(|(_, v)| v.contains(GH_TOKEN))
}

#[test]
fn without_a_run_key_nothing_leaves_but_github_calls() {
    let gh = Server::start(github);
    let proxy = Server::start(refuse);
    let r = run_ci(&gh, &proxy, None, None);
    assert!(r.code == 0 || r.code == 3, "exit {}\nstdout:\n{}\nstderr:\n{}", r.code, r.stdout, r.stderr);
    let seen = gh.requests();
    // The job really ran: it commented its result on issue 15.
    assert!(
        seen.iter().any(|q| q.method == "POST" && q.path == "/repos/o/r/issues/15/comments"),
        "no result comment; GitHub mock saw {:?}\nstderr:\n{}",
        seen.iter().map(|q| format!("{} {}", q.method, q.path)).collect::<Vec<_>>(),
        r.stderr
    );
    assert!(seen.iter().all(|q| !q.path.starts_with("/api/runs")));
    let leaked = proxy.requests();
    assert!(leaked.is_empty(), "requests left for other hosts: {:?}", leaked.iter().map(|q| format!("{} {}", q.method, q.path)).collect::<Vec<_>>());
    assert!(!r.stderr.contains("run history"), "{}", r.stderr);
}

#[test]
fn with_a_run_key_the_report_carries_no_github_token() {
    let gh = Server::start(github);
    let proxy = Server::start(refuse);
    let cl = Server::start(cloud);
    let r = run_ci(&gh, &proxy, Some(&cl.url), Some("trk_e2e_key"));
    assert!(r.code == 0 || r.code == 3, "exit {}\nstdout:\n{}\nstderr:\n{}", r.code, r.stdout, r.stderr);
    let runs = cl.requests();
    assert_eq!(runs.len(), 1, "cloud saw {runs:?}\nstderr:\n{}", r.stderr);
    let q = &runs[0];
    assert_eq!((q.method.as_str(), q.path.as_str()), ("POST", "/api/runs"));
    assert_eq!(q.headers.iter().find(|h| h.0 == "authorization").map(|h| h.1.as_str()), Some("Bearer trk_e2e_key"));
    assert!(q.headers.iter().all(|h| h.0 != "x-github-token"), "{:?}", q.headers);
    assert!(!carries_token(q), "the report carries the GitHub token: {q:?}");
    assert!(q.body.contains("\"repo\":\"o/r\""), "{}", q.body);
    assert!(proxy.requests().is_empty(), "requests left for other hosts: {:?}", proxy.requests());
    // GitHub got its token, as it must.
    assert!(gh.requests().iter().all(|q| q.headers.iter().any(|h| h.0 == "authorization" && h.1 == format!("Bearer {GH_TOKEN}"))));
}
