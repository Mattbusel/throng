//! MCP client: stdio and streamable HTTP round trips against a fake server
//! implemented here, config parsing, naming, errors, and the permission
//! prompt in a session.

use serde_json::{json, Value};
use std::path::Path;
use std::sync::Arc;
use throng_engine::{Engine, EngineConfig};
use throng_harness::llm::sched::LlmScheduler;
use throng_harness::mcp_client::*;
use throng_harness::session::config::Config;
use throng_harness::session::mock::{call, reply, Scripted};
use throng_harness::session::{Mode, Session, SessionEvent, SessionOptions};

// ---------- the fake server ----------

fn handle(method: &str, params: &Value) -> Option<Value> {
    Some(match method {
        "initialize" => json!({"protocolVersion": PROTOCOL_VERSION, "capabilities": {"tools": {}}, "serverInfo": {"name": "fake", "version": "1"}}),
        "tools/list" => json!({"tools": [
            {"name": "echo", "description": "Echo text", "inputSchema": {"type": "object", "properties": {"text": {"type": "string"}}, "required": ["text"]}},
            {"name": "boom", "description": "Always fails", "inputSchema": {"type": "object", "properties": {}}}
        ]}),
        "tools/call" => match params["name"].as_str() {
            Some("echo") => json!({"content": [{"type": "text", "text": format!("echo: {}", params["arguments"]["text"].as_str().unwrap_or(""))}, {"type": "text", "text": "second"}]}),
            _ => json!({"isError": true, "content": [{"type": "text", "text": "it broke"}]}),
        },
        _ => return None,
    })
}

fn rpc_reply(msg: &Value) -> Option<Value> {
    let id = msg.get("id")?.clone();
    let method = msg["method"].as_str()?;
    Some(match handle(method, &msg["params"]) {
        Some(r) => json!({"jsonrpc": "2.0", "id": id, "result": r}),
        None => json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": "nope"}}),
    })
}

/// Child-process entry: when MCP_FAKE_SERVER is set, this "test" is the stdio server.
#[test]
fn fake_stdio_server_entry() {
    if std::env::var("MCP_FAKE_SERVER").is_err() {
        return;
    }
    use std::io::{BufRead, Write};
    let stdin = std::io::stdin();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        let Ok(msg) = serde_json::from_str::<Value>(&line) else { continue };
        if let Some(r) = rpc_reply(&msg) {
            let mut out = std::io::stdout().lock();
            writeln!(out, "
{r}").unwrap();
            out.flush().unwrap();
        }
    }
    std::process::exit(0);
}

fn stdio_cfg() -> McpServerConfig {
    McpServerConfig::Stdio {
        command: std::env::current_exe().unwrap().to_string_lossy().to_string(),
        args: vec!["--exact".into(), "fake_stdio_server_entry".into(), "--nocapture".into(), "--test-threads=1".into()],
        env: [("MCP_FAKE_SERVER".to_string(), "1".to_string())].into_iter().collect(),
    }
}

struct HttpFake {
    url: String,
    /// Mcp-Session-Id values seen on requests, in order ("" when absent).
    seen: Arc<parking_lot::Mutex<Vec<String>>>,
}

async fn http_fake(sse: bool) -> HttpFake {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", l.local_addr().unwrap());
    let seen = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let s2 = seen.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = l.accept().await else { break };
            let seen = s2.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                let (head, body) = loop {
                    let n = sock.read(&mut tmp).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&buf[..p]).to_string();
                        let len: usize = head.lines().find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse().unwrap())).unwrap_or(0);
                        while buf.len() < p + 4 + len {
                            let n = sock.read(&mut tmp).await.unwrap_or(0);
                            if n == 0 {
                                return;
                            }
                            buf.extend_from_slice(&tmp[..n]);
                        }
                        break (head, buf[p + 4..p + 4 + len].to_vec());
                    }
                };
                let sess = head.lines().find_map(|l| l.to_ascii_lowercase().strip_prefix("mcp-session-id:").map(|v| v.trim().to_string())).unwrap_or_default();
                seen.lock().push(sess);
                let msg: Value = serde_json::from_slice(&body).unwrap();
                let resp = match rpc_reply(&msg) {
                    None => "HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string(),
                    Some(r) => {
                        let extra = if msg["method"] == "initialize" { "Mcp-Session-Id: sess-1\r\n" } else { "" };
                        if sse && msg["method"] == "tools/call" {
                            let b = format!("event: message\r\ndata: {{\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\",\"params\":{{}}}}\r\n\r\nevent: message\r\ndata: {r}\r\n\r\n");
                            format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{b}", b.len())
                        } else {
                            let b = r.to_string();
                            format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{b}", b.len())
                        }
                    }
                };
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.shutdown().await;
            });
        }
    });
    HttpFake { url, seen }
}

async fn round_trip(cfg: McpServerConfig) {
    let c = McpClient::connect(&cfg).await.unwrap();
    let tools = c.list_tools().await.unwrap();
    assert_eq!(tools.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["echo", "boom"]);
    assert_eq!(tools[0].schema["required"][0], "text");
    let r = c.call_tool("echo", json!({"text": "hi"})).await.unwrap();
    assert!(!r.is_error);
    assert_eq!(r.text, "echo: hi\nsecond");
    let r = c.call_tool("boom", json!({})).await.unwrap();
    assert!(r.is_error);
    assert_eq!(r.text, "it broke");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stdio_round_trip() {
    round_trip(stdio_cfg()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_round_trip_json_and_sse_carry_session_id() {
    for sse in [false, true] {
        let f = http_fake(sse).await;
        round_trip(McpServerConfig::Http { url: f.url.clone(), headers: Default::default() }).await;
        let seen = f.seen.lock().clone();
        assert_eq!(seen[0], "", "initialize carries no session");
        assert!(seen[1..].iter().all(|s| s == "sess-1"), "{seen:?}");
    }
}

// ---------- config ----------

#[test]
fn config_parsing_env_expansion_and_precedence() {
    std::env::set_var("THRONG_MCP_TEST_TOKEN", "s3cret");
    let m = parse_config(
        r#"{"mcpServers": {
            "fs": {"command": "npx", "args": ["-y", "srv", "${THRONG_MCP_TEST_TOKEN}"], "env": {"K": "${THRONG_MCP_TEST_TOKEN}", "U": "${THRONG_MCP_UNSET_X:-dflt}"}},
            "web": {"url": "https://x.test/mcp", "headers": {"Authorization": "Bearer ${THRONG_MCP_TEST_TOKEN}"}},
            "off": {"command": "x", "disabled": true}
        }}"#,
    )
    .unwrap();
    assert_eq!(m.len(), 2);
    match &m["fs"] {
        McpServerConfig::Stdio { command, args, env } => {
            assert_eq!(command, "npx");
            assert_eq!(args, &["-y", "srv", "s3cret"]);
            assert_eq!(env["K"], "s3cret");
            assert_eq!(env["U"], "dflt");
        }
        o => panic!("{o:?}"),
    }
    assert_eq!(m["web"], McpServerConfig::Http { url: "https://x.test/mcp".into(), headers: [("Authorization".to_string(), "Bearer s3cret".to_string())].into() });
    assert_eq!(expand_env_with("a${X}b${Y:-d}${", &|k| (k == "X").then(|| "1".to_string())), "a1bd${");

    let repo = tempfile::tempdir().unwrap();
    let user = tempfile::tempdir().unwrap();
    std::fs::write(user.path().join("mcp.json"), r#"{"mcpServers":{"a":{"command":"user-a"},"u":{"command":"only-user"}}}"#).unwrap();
    std::fs::write(repo.path().join(".mcp.json"), r#"{"mcpServers":{"a":{"command":"repo-a"},"b":{"command":"repo-b"}}}"#).unwrap();
    std::fs::create_dir_all(repo.path().join(".throng")).unwrap();
    std::fs::write(repo.path().join(".throng/mcp.json"), r#"{"mcpServers":{"b":{"url":"http://h/mcp"}}}"#).unwrap();
    let all = load_config_from(repo.path(), user.path());
    assert_eq!(all.keys().collect::<Vec<_>>(), ["a", "b", "u"]);
    assert!(matches!(&all["a"], McpServerConfig::Stdio { command, .. } if command == "repo-a"));
    assert!(matches!(&all["b"], McpServerConfig::Http { .. }));
}

#[test]
fn tool_naming() {
    assert_eq!(tool_name("fs", "read"), "mcp__fs__read");
    assert_eq!(tool_name("my server", "do.it"), "mcp__my_server__do_it");
    assert!(is_mcp_tool("mcp__a__b") && !is_mcp_tool("run"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hub_exposes_namespaced_tools_and_surfaces_errors() {
    let mut servers = std::collections::BTreeMap::new();
    servers.insert("fake".to_string(), stdio_cfg());
    let hub = McpHub::new(servers);
    assert!(!hub.list()[0].started, "lazy");
    let specs = hub.specs().await;
    assert_eq!(specs.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["mcp__fake__echo", "mcp__fake__boom"]);
    assert_eq!(specs[0].parameters["required"][0], "text");
    assert!(hub.list()[0].started);
    assert_eq!(hub.call("mcp__fake__echo", json!({"text": "x"})).await, (true, "echo: x\nsecond".to_string()));
    assert_eq!(hub.call("mcp__fake__boom", json!({})).await, (false, "it broke".to_string()));
    assert!(!hub.call("mcp__fake__nope", json!({})).await.0);
    hub.shutdown().await;
    assert!(!hub.list()[0].started);
}

// ---------- session ----------

fn write(root: &Path, rel: &str, s: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, s).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ask_mode_prompts_once_per_mcp_tool_and_denial_blocks() {
    let repo = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    write(repo.path(), "a.txt", "x\n");
    let check = if cfg!(windows) { "findstr /C:x a.txt" } else { "grep -q x a.txt" };
    write(repo.path(), "throng.toml", &format!("[check.test]\nrun = \"{check}\"\ninputs = [\"a.txt\"]\n"));
    let exe = std::env::current_exe().unwrap().to_string_lossy().to_string();
    let mcp = json!({"mcpServers": {"fake": {"command": exe, "args": ["--exact", "fake_stdio_server_entry", "--nocapture", "--test-threads=1"], "env": {"MCP_FAKE_SERVER": "${THRONG_MCP_FLAG:-1}"}}}});
    write(repo.path(), ".mcp.json", &mcp.to_string());

    let m = Scripted::register("mock-mcp");
    m.script(
        "You are throng",
        vec![
            call("mcp__fake__echo", json!({"text": "one"})),
            call("mcp__fake__echo", json!({"text": "two"})),
            call("mcp__fake__boom", json!({})),
            reply("done"),
        ],
    );
    let mut cfg = EngineConfig::default_in(data.path().to_path_buf());
    cfg.slots_per_project = 2;
    let engine = Engine::new(cfg);
    let config = Config::parse("[models]\nlead = \"mock-mcp/lead\"\nworker = \"mock-mcp/worker\"\n").unwrap();
    let o = SessionOptions {
        repo: repo.path().to_path_buf(),
        data_dir: data.path().to_path_buf(),
        config,
        mode: Some(Mode::Ask),
        model: None,
        resume: None,
        interactive: true,
        auto_approve: false,
        budget_usd: None,
    };
    let s = Session::open(o, engine, Arc::new(LlmScheduler::new())).await.unwrap();
    let mut rx = s.subscribe();
    let (s2, asked) = (s.clone(), Arc::new(parking_lot::Mutex::new(Vec::<String>::new())));
    let a2 = asked.clone();
    tokio::spawn(async move {
        while let Ok(ev) = rx.recv().await {
            if let SessionEvent::Permission { id, detail, .. } = ev {
                let always = detail.starts_with("mcp__fake__echo");
                a2.lock().push(detail);
                s2.answer(&id, if always { "always" } else { "n" });
            }
        }
    });
    let events = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let (mut rx2, e2) = (s.subscribe(), events.clone());
    tokio::spawn(async move {
        while let Ok(e) = rx2.recv().await {
            e2.lock().push(e);
        }
    });
    s.send("use the tools").await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    let asked = asked.lock().clone();
    assert_eq!(asked.len(), 2, "echo asks once (always), boom asks once: {asked:?}");
    assert!(asked[0].starts_with("mcp__fake__echo") && asked[1].starts_with("mcp__fake__boom"));
    let results: Vec<(String, Option<bool>, String)> = events
        .lock()
        .iter()
        .filter_map(|e| match e {
            SessionEvent::Tool { phase, name, ok, output, .. } if phase == "end" => Some((name.clone(), *ok, output.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(results.len(), 3, "{results:?}");
    assert_eq!(results[0], ("mcp__fake__echo".into(), Some(true), "echo: one\nsecond".into()));
    assert_eq!(results[1].2, "echo: two\nsecond");
    assert_eq!(results[2].1, Some(false));
    assert!(results[2].2.contains("declined"), "{}", results[2].2);
    // The tools were offered to the model under their namespaced names.
    let first = m.requests.lock()[0].clone();
    assert!(first.tools.iter().any(|t| t.name == "mcp__fake__echo"));
    s.close_mcp().await;
}
