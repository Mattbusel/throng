//! `throng ci --proof`: the independent proof gate in CI is opt-in.
//!
//! The real binary runs a whole `throng ci` job against a mock GitHub API with
//! a scripted model (`THRONG_TEST_SCRIPT`), on a Python repository whose
//! `add` subtracts. The swarm's worker makes a wrong fix that the one
//! existing test accepts. Without `--proof` the job pushes it as verified
//! (exit 0) and never calls the examiner. With `--proof` the examiner's kept
//! test fails on the change: not verified, exit 3, nothing pushed.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const GH_TOKEN: &str = "ghs_proofE2eToken";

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

fn git(dir: &Path, args: &[&str]) {
    let o = Command::new("git").current_dir(dir).args(args).output().expect("git");
    assert!(o.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&o.stderr));
}

fn pytest_available() -> bool {
    Command::new("python").args(["-m", "pytest", "--version"]).output().map(|o| o.status.success()).unwrap_or(false)
}

struct Run {
    code: i32,
    summary: serde_json::Value,
    stderr: String,
    remote_branches: String,
}

/// One `throng ci` dispatch for issue 15 on a fresh Python repository; the
/// worker replaces `return a - b` with `return <fix>`.
fn run_ci(gh: &Server, proof: bool, fix: &str) -> Run {
    let t = tempfile::tempdir().unwrap();
    let ws = t.path().join("ws");
    let remote = t.path().join("remote.git");
    std::fs::create_dir_all(ws.join(".github")).unwrap();
    std::fs::create_dir_all(ws.join("tests")).unwrap();
    git(t.path(), &["init", "-q", "--bare", remote.to_str().unwrap()]);
    git(&ws, &["init", "-q", "-b", "main"]);
    git(&ws, &["config", "user.email", "t@example.com"]);
    git(&ws, &["config", "user.name", "t"]);
    git(&ws, &["config", "commit.gpgsign", "false"]);
    git(&ws, &["config", "core.autocrlf", "false"]);
    std::fs::write(ws.join("pytest.ini"), "[pytest]\n").unwrap();
    std::fs::write(ws.join("calc.py"), "def add(a, b):\n    return a - b\n").unwrap();
    std::fs::write(ws.join("tests/test_calc.py"), "from calc import add\n\n\ndef test_add_zero():\n    assert add(2, 0) == 2\n").unwrap();
    std::fs::write(ws.join(".github/throng.toml"), "provider = \"mock-ci-proof\"\nmodel = \"m\"\nagents = 1\nmax_steps = 4\nminutes = 3\nbudget_usd = 1.0\n").unwrap();
    git(&ws, &["add", "-A"]);
    git(&ws, &["commit", "-q", "-m", "init"]);
    git(&ws, &["push", "-q", remote.to_str().unwrap(), "main:refs/heads/main"]);
    let script = t.path().join("script.json");
    let s = serde_json::json!({"kind": "mock-ci-proof", "scripts": [
        {"match": "You are the examiner", "replies": [{"text": "<file path=\"tests/test_throng_proof_0.py\">\nfrom calc import add\n\n\ndef test_sum():\n    assert add(2, 3) == 5\n</file>\n"}]},
        {"match": "agent w-0", "replies": [
            {"text": "", "calls": [{"name": "edit_file", "args": {"path": "calc.py", "old": "return a - b", "new": format!("return {fix}")}}]},
            {"text": "", "calls": [{"name": "finish", "args": {"summary": "fixed add"}}]}
        ]},
        {"match": "", "replies": [{"text": "Nothing to add."}, {"text": "Nothing to add."}, {"text": "Nothing to add."}]}
    ]});
    std::fs::write(&script, s.to_string()).unwrap();
    let ev = t.path().join("event.json");
    std::fs::write(&ev, r#"{"inputs":{"goal":"add(a, b) in calc.py must return the sum a + b.","issue":"15"},"repository":{"full_name":"o/r","default_branch":"main"}}"#).unwrap();
    let home = t.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let cfg = home.join("config.toml");
    std::fs::write(&cfg, "").unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_throng"));
    for (k, _) in std::env::vars_os() {
        let k = k.to_string_lossy().to_string();
        let u = k.to_ascii_uppercase();
        if u.starts_with("GITHUB_") || u.starts_with("THRONG_") || u.starts_with("ACTIONS_") || u.ends_with("_API_KEY") || u == "CLAUDE_CODE_OAUTH_TOKEN" || u == "GH_TOKEN" {
            cmd.env_remove(&k);
        }
    }
    cmd.env("GITHUB_TOKEN", GH_TOKEN).env("THRONG_TEST_SCRIPT", &script).env("THRONG_HOME", &home).env("THRONG_CONFIG", &cfg).env("THRONG_GC", "off");
    cmd.arg("--data-dir").arg(t.path().join("data")).arg("ci");
    cmd.arg("--event-path").arg(&ev).args(["--event-name", "workflow_dispatch", "--repository", "o/r"]);
    cmd.arg("--workspace").arg(&ws).arg("--api-url").arg(&gh.url).arg("--push-url").arg(&remote);
    if proof {
        cmd.arg("--proof");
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
    let stdout = to.join().unwrap_or_default();
    let stderr = te.join().unwrap_or_default();
    let summary = serde_json::Deserializer::from_str(&stdout)
        .into_iter::<serde_json::Value>()
        .filter_map(|v| v.ok())
        .filter(|v| v.get("verdict").is_some())
        .last()
        .unwrap_or_else(|| panic!("no summary\nstdout:\n{stdout}\nstderr:\n{stderr}"));
    let o = Command::new("git").args(["--git-dir", remote.to_str().unwrap(), "branch", "--list"]).output().unwrap();
    Run { code: status.code().unwrap_or(-1), summary, stderr, remote_branches: String::from_utf8_lossy(&o.stdout).to_string() }
}

fn proof_gate(v: &serde_json::Value) -> Option<String> {
    v["gates"].as_array()?.iter().find(|g| g["name"] == "proof").and_then(|g| g["status"].as_str()).map(String::from)
}

#[test]
fn ci_proof_is_off_by_default_and_catches_the_wrong_fix_when_on() {
    if !pytest_available() {
        assert!(std::env::var_os("CI").is_none(), "CI must have python -m pytest");
        println!("skipped: python -m pytest is not available");
        return;
    }
    // Default: the existing test accepts the wrong fix; no examiner, no proof gate.
    let gh = Server::start(github);
    let r = run_ci(&gh, false, "abs(a - b)");
    let v = &r.summary["verdict"];
    assert_eq!((r.code, v["outcome"].as_str()), (0, Some("verified_change")), "{}\n{}", r.summary, r.stderr);
    assert_eq!(proof_gate(v), None, "{v}");
    assert!(!r.stderr.contains("proof:"), "{}", r.stderr);
    assert!(r.remote_branches.contains("throng/"), "the verified change was pushed: {}", r.remote_branches);

    // --proof: the examiner's test fails on the change. Not verified, exit 3, nothing pushed.
    let gh = Server::start(github);
    let r = run_ci(&gh, true, "abs(a - b)");
    let v = &r.summary["verdict"];
    assert_eq!((r.code, v["outcome"].as_str()), (3, Some("not_verified")), "{}\n{}", r.summary, r.stderr);
    assert_eq!(proof_gate(v).as_deref(), Some("fail"), "{v}");
    assert_eq!(v["proof"]["candidate_failures"], serde_json::json!(["tests/test_throng_proof_0.py::test_sum"]), "{v}");
    assert_eq!(v["proof"]["examiner_model"], "mock-ci-proof/m");
    assert_eq!(r.summary["verified"], false);
    assert!(!r.remote_branches.contains("throng/"), "nothing is pushed: {}", r.remote_branches);
    let comment = gh.requests().into_iter().find(|q| q.method == "POST" && q.path == "/repos/o/r/issues/15/comments").expect("a result comment");
    assert!(comment.body.contains("independent acceptance test"), "{}", comment.body);

    // --proof and the right fix: the kept test (it fails on the checked-out
    // code) passes on the result branch. Verified with evidence proof, pushed.
    let gh = Server::start(github);
    let r = run_ci(&gh, true, "a + b");
    let v = &r.summary["verdict"];
    assert_eq!((r.code, v["outcome"].as_str(), v["evidence"].as_str()), (0, Some("verified_change"), Some("proof")), "{}\n{}", r.summary, r.stderr);
    assert_eq!(proof_gate(v).as_deref(), Some("pass"), "{v}");
    assert_eq!(v["proof"]["kept"], serde_json::json!([{"name": "test_sum", "file": "tests/test_throng_proof_0.py"}]), "{v}");
    assert!(r.remote_branches.contains("throng/"), "the proven change was pushed: {}", r.remote_branches);
}
