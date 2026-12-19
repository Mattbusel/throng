//! `throng mcp` on the wire: protocol 2026-07-28 (per-request `_meta`
//! version, `server/discover`, `UnsupportedProtocolVersion`, result fields),
//! the 2025-06-18 `initialize` handshake still working, version negotiation,
//! the verify and swarm prompts, and `notifications/cancelled`.

use serde_json::{json, Value};
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout};

const MODERN: &str = "2026-07-28";

struct Server {
    child: Child,
    stdin: ChildStdin,
    out: Lines<BufReader<ChildStdout>>,
    _home: tempfile::TempDir,
}

impl Server {
    fn start() -> Server {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(home.path().join("config.toml"), "").unwrap();
        let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_throng"))
            .args(["--data-dir", &home.path().join("data").display().to_string(), "mcp"])
            .env("THRONG_HOME", home.path())
            .env("THRONG_CONFIG", home.path().join("config.toml"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let out = BufReader::new(child.stdout.take().unwrap()).lines();
        Server { child, stdin, out, _home: home }
    }

    async fn send(&mut self, msg: Value) {
        self.stdin.write_all(format!("{msg}\n").as_bytes()).await.unwrap();
        self.stdin.flush().await.unwrap();
    }

    /// The next message from the server, or None after `wait`.
    async fn next(&mut self, wait: Duration) -> Option<Value> {
        match tokio::time::timeout(wait, self.out.next_line()).await {
            Ok(Ok(Some(l))) => Some(serde_json::from_str(&l).unwrap()),
            _ => None,
        }
    }

    async fn call(&mut self, id: u64, method: &str, params: Value) -> Value {
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})).await;
        loop {
            let m = self.next(Duration::from_secs(60)).await.unwrap_or_else(|| panic!("no reply to {method}"));
            if m["id"] == json!(id) {
                return m;
            }
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.start_kill();
    }
}

fn modern(extra: Value) -> Value {
    let mut p = json!({"_meta": {
        "io.modelcontextprotocol/protocolVersion": MODERN,
        "io.modelcontextprotocol/clientCapabilities": {},
        "io.modelcontextprotocol/clientInfo": {"name": "throng-test", "version": "1"}
    }});
    if let (Some(o), Some(e)) = (p.as_object_mut(), extra.as_object()) {
        for (k, v) in e {
            o.insert(k.clone(), v.clone());
        }
    }
    p
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn protocol_2026_07_28_is_served_statelessly() {
    let mut s = Server::start();
    // server/discover, with no initialize before it.
    let d = s.call(1, "server/discover", modern(json!({}))).await;
    let r = &d["result"];
    assert_eq!(r["resultType"], "complete", "{d}");
    let versions = r["supportedVersions"].as_array().unwrap();
    assert!(versions.contains(&json!(MODERN)) && versions.contains(&json!("2025-06-18")), "{d}");
    assert!(r["capabilities"]["tools"].is_object() && r["capabilities"]["prompts"].is_object(), "{d}");
    assert_eq!(r["_meta"]["io.modelcontextprotocol/serverInfo"]["name"], "throng");
    assert!(r["ttlMs"].as_u64().unwrap() > 0 && r["cacheScope"].is_string(), "{d}");

    // tools/list in the stateless revision: result type, server info, cache hints.
    let t = s.call(2, "tools/list", modern(json!({}))).await;
    assert_eq!(t["result"]["resultType"], "complete", "{t}");
    assert!(t["result"]["ttlMs"].is_u64() && t["result"]["cacheScope"] == "public", "{t}");
    assert!(t["result"]["tools"].as_array().unwrap().iter().any(|x| x["name"] == "throng_verify"));
    assert_eq!(t["result"]["_meta"]["io.modelcontextprotocol/serverInfo"]["name"], "throng");

    // tools/call answers with resultType too.
    let c = s.call(3, "tools/call", modern(json!({"name": "throng_forged", "arguments": {}}))).await;
    assert_eq!(c["result"]["resultType"], "complete", "{c}");

    // An unknown version: UnsupportedProtocolVersion with the supported list.
    let mut bad = modern(json!({}));
    bad["_meta"]["io.modelcontextprotocol/protocolVersion"] = json!("1900-01-01");
    let e = s.call(4, "tools/list", bad).await;
    assert_eq!(e["error"]["code"], -32022, "{e}");
    assert_eq!(e["error"]["data"]["requested"], "1900-01-01");
    assert!(e["error"]["data"]["supported"].as_array().unwrap().contains(&json!(MODERN)), "{e}");

    // The stateless revision requires client capabilities on every request.
    let e = s.call(5, "tools/list", json!({"_meta": {"io.modelcontextprotocol/protocolVersion": MODERN}})).await;
    assert_eq!(e["error"]["code"], -32602, "{e}");

    // Prompts: verify and swarm.
    let p = s.call(6, "prompts/list", modern(json!({}))).await;
    let names: Vec<&str> = p["result"]["prompts"].as_array().unwrap().iter().filter_map(|x| x["name"].as_str()).collect();
    assert_eq!(names, vec!["verify", "swarm"], "{p}");
    let g = s.call(7, "prompts/get", modern(json!({"name": "swarm", "arguments": {"goal": "make the tests pass"}}))).await;
    let text = g["result"]["messages"][0]["content"]["text"].as_str().unwrap();
    assert!(text.contains("throng_swarm") && text.contains("make the tests pass"), "{g}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn handshake_revisions_still_work_and_negotiate() {
    let mut s = Server::start();
    let i = s.call(1, "initialize", json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}})).await;
    assert_eq!(i["result"]["protocolVersion"], "2025-06-18", "{i}");
    assert!(i["result"]["capabilities"]["tools"].is_object());
    assert_eq!(i["result"]["serverInfo"]["name"], "throng");
    s.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"})).await;
    // Handshake-era results keep their old shape.
    let t = s.call(2, "tools/list", json!({})).await;
    assert!(t["result"]["tools"].as_array().unwrap().len() >= 10, "{t}");
    assert!(t["result"].get("resultType").is_none(), "{t}");
    let p = s.call(3, "ping", json!({})).await;
    assert_eq!(p["result"], json!({}));
    // An unknown handshake version gets the newest handshake revision.
    let u = s.call(4, "initialize", json!({"protocolVersion": "2099-01-01", "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}})).await;
    assert_eq!(u["result"]["protocolVersion"], "2025-06-18", "{u}");
    let o = s.call(5, "initialize", json!({"protocolVersion": "2024-11-05", "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}})).await;
    assert_eq!(o["result"]["protocolVersion"], "2024-11-05", "{o}");
    // 2026-07-28 has no handshake: `initialize` selects handshake semantics, so it negotiates a handshake revision.
    let m = s.call(6, "initialize", json!({"protocolVersion": MODERN, "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}})).await;
    assert_eq!(m["result"]["protocolVersion"], "2025-06-18", "{m}");
}

fn slow_repo(root: &Path) {
    let check = if cfg!(windows) { "ping -n 30 127.0.0.1 >NUL" } else { "sleep 30" };
    std::fs::write(root.join("throng.toml"), format!("[check.test]\nrun = \"{check}\"\ninputs = [\"a.txt\"]\n")).unwrap();
    std::fs::write(root.join("a.txt"), "a\n").unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelled_requests_never_answer() {
    let repo = tempfile::tempdir().unwrap();
    slow_repo(repo.path());
    let mut s = Server::start();
    s.send(json!({"jsonrpc": "2.0", "id": 10, "method": "tools/call", "params": modern(json!({"name": "throng_verify", "arguments": {"repo": repo.path().display().to_string()}}))})).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    s.send(json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 10, "reason": "test"}})).await;
    // The server keeps serving; the cancelled request never gets a reply.
    s.send(json!({"jsonrpc": "2.0", "id": 11, "method": "server/discover", "params": modern(json!({}))})).await;
    let mut served = false;
    while let Some(m) = s.next(Duration::from_secs(4)).await {
        assert_ne!(m["id"], json!(10), "a cancelled request was answered: {m}");
        if m["id"] == json!(11) {
            assert_eq!(m["result"]["resultType"], "complete", "{m}");
            served = true;
        }
    }
    assert!(served, "server/discover after the cancel got no reply");
}

/// upgrade F3: `throng_verify` on a repository with no check (a Python suite
/// of more than 50 test files) reports why, with an unchecked verdict, never
/// a failing check.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn verify_with_no_check_is_unchecked_and_says_why() {
    let repo = tempfile::tempdir().unwrap();
    std::fs::write(repo.path().join("setup.py"), "from setuptools import setup\nsetup(name='big')\n").unwrap();
    std::fs::create_dir_all(repo.path().join("tests")).unwrap();
    for i in 0..51 {
        std::fs::write(repo.path().join("tests").join(format!("test_{i}.py")), "def test_ok():\n    assert True\n").unwrap();
    }
    let mut s = Server::start();
    let r = s.call(1, "tools/call", modern(json!({"name": "throng_verify", "arguments": {"repo": repo.path().display().to_string()}}))).await;
    let res = &r["result"];
    assert_ne!(res["isError"], true, "{r}");
    let text = res["content"][0]["text"].as_str().unwrap_or("");
    assert!(text.contains("no check: the suite is too large to run on every change; set [check.test] in throng.toml"), "{r}");
    let v = &res["structuredContent"]["verdict"];
    assert_eq!(v["outcome"], "no_change", "a clean tree: {v}");
    assert_eq!(v["checks"]["ran"], false, "{v}");
    assert!(v["note"].as_str().unwrap_or("").starts_with("no check: the suite is too large"), "{v}");
}
