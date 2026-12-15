//! The coordinator's own model work (research jobs) on compatible servers:
//! an OpenAI-compatible chat completions endpoint as the planner, and an
//! Anthropic-compatible endpoint (llama.cpp) that has no server-side web
//! search. Both run against a scripted local model server.

use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use throng_router::config::Config;
use throng_router::jobs::JobState;
use throng_swarmnet::proto::JobSpec;

/// Serves the scripted replies in order; records every request body.
fn model_server(replies: Vec<Value>) -> (String, Arc<Mutex<Vec<Value>>>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap().to_string();
    let seen = Arc::new(Mutex::new(vec![]));
    let s2 = seen.clone();
    std::thread::spawn(move || {
        for reply in replies {
            let (mut s, _) = l.accept().unwrap();
            let mut buf = vec![];
            let mut tmp = [0u8; 65536];
            loop {
                let n = s.read(&mut tmp).unwrap();
                buf.extend_from_slice(&tmp[..n]);
                let t = String::from_utf8_lossy(&buf).into_owned();
                if let Some((h, b)) = t.split_once("\r\n\r\n") {
                    let len = h.lines().find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap())).unwrap_or(0);
                    if b.len() >= len {
                        let path = h.split_whitespace().nth(1).unwrap_or("").to_string();
                        let mut v: Value = serde_json::from_str(b).unwrap_or(Value::Null);
                        v["_path"] = json!(path);
                        s2.lock().unwrap().push(v);
                        break;
                    }
                }
                if n == 0 {
                    break;
                }
            }
            let body = reply.to_string();
            write!(s, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        }
    });
    (addr, seen)
}

fn start(planner: &str, base: &str) -> Arc<throng_router::core::Core> {
    let dir = std::env::temp_dir().join(format!("throng-router-prov-{}", throng_swarmnet::random_id()));
    std::fs::create_dir_all(&dir).unwrap();
    let key = dir.join("model.key");
    std::fs::write(&key, "local\n").unwrap();
    let mut cfg = Config {
        name: "prov".into(),
        state_dir: dir,
        listen: "127.0.0.1:0".into(),
        api_listen: "127.0.0.1:0".into(),
        mdns: false,
        planner_model: planner.into(),
        anthropic_key_file: key.display().to_string(),
        openai_key_file: key.display().to_string(),
        anthropic_base_url: format!("http://{base}"),
        openai_base_url: format!("http://{base}/v1"),
        ..Default::default()
    };
    cfg.prices.insert("local-model".into(), (0.0, 0.0));
    throng_router::start(cfg).unwrap()
}

fn wait_done(core: &Arc<throng_router::core::Core>, id: &str) -> throng_router::jobs::Job {
    let t = Instant::now();
    loop {
        let j = core.jobs.lock().unwrap().map.get(id).cloned().unwrap();
        if !j.state.active() {
            return j;
        }
        assert!(t.elapsed() < Duration::from_secs(30), "job still {:?}", j.state);
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn openai_compatible_planner_runs_research_with_fetch_tool_calls() {
    let (addr, seen) = model_server(vec![
        json!({"choices": [{"message": {"role": "assistant", "content": null, "tool_calls": [{"id": "c1", "type": "function", "function": {"name": "fetch_url", "arguments": "{\"url\":\"http://127.0.0.1:9/private\"}"}}]}, "finish_reason": "tool_calls"}], "usage": {"prompt_tokens": 10, "completion_tokens": 5}}),
        json!({"choices": [{"message": {"role": "assistant", "content": "# Report\nok"}, "finish_reason": "stop"}], "usage": {"prompt_tokens": 20, "completion_tokens": 5}}),
    ]);
    let core = start("openai/local-model", &addr);
    let id = throng_router::jobs::submit(&core, JobSpec { kind: "research".into(), goal: "find it".into(), ..Default::default() }, "test").unwrap();
    let j = wait_done(&core, &id);
    assert_eq!(j.state, JobState::Done, "{:?} {:?}", j.error, j.log);
    assert_eq!(j.report.as_deref(), Some("# Report\nok"));
    let reqs = seen.lock().unwrap().clone();
    assert_eq!(reqs[0]["_path"], "/v1/chat/completions");
    assert_eq!(reqs[0]["model"], "local-model");
    assert_eq!(reqs[0]["tools"][0]["function"]["name"], "fetch_url");
    // the private URL was refused by the SSRF guard and the refusal went back as the tool's answer
    let tool_msg = reqs[1]["messages"].as_array().unwrap().iter().find(|m| m["role"] == "tool").unwrap().clone();
    assert_eq!(tool_msg["tool_call_id"], "c1");
    assert!(tool_msg["content"].as_str().unwrap().contains("fetch failed"));
    assert_eq!(j.spent_usd, 0.0);
}

#[test]
fn anthropic_compatible_server_gets_no_server_search_and_unknown_tools_are_answered() {
    let (addr, seen) = model_server(vec![
        json!({"content": [{"type": "tool_use", "id": "t1", "name": "web_search", "input": {"query": "x402 pricing"}}], "stop_reason": "tool_use", "usage": {"input_tokens": 10, "output_tokens": 3}}),
        json!({"content": [{"type": "text", "text": "done"}], "stop_reason": "end_turn", "usage": {"input_tokens": 10, "output_tokens": 3}}),
    ]);
    let core = start("anthropic/local-model", &addr);
    let id = throng_router::jobs::submit(&core, JobSpec { kind: "research".into(), goal: "g".repeat(20_000), ..Default::default() }, "test").unwrap();
    let j = wait_done(&core, &id);
    assert_eq!(j.state, JobState::Done, "{:?}", j.error);
    let reqs = seen.lock().unwrap().clone();
    let tools: Vec<String> = reqs[0]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap().to_string()).collect();
    assert_eq!(tools, vec!["fetch_url"], "no server-side web_search on a compatible server");
    let res = &reqs[1]["messages"][2]["content"][0];
    assert_eq!(res["tool_use_id"], "t1");
    assert_eq!(res["is_error"], true);
    assert!(res["content"].as_str().unwrap().contains("web_search is not available"));
    assert!(j.log.iter().all(|l| !l.contains("fetch refused :")), "no empty-URL fetches: {:?}", j.log);
    // goals longer than the old 8000-byte limit are accepted; the hard limit holds
    assert!(throng_router::jobs::submit(&core, JobSpec { kind: "research".into(), goal: "g".repeat(throng_router::jobs::MAX_GOAL + 1), ..Default::default() }, "test").is_err());
}

/// Serves the scripted replies (status, body) in order on `l`.
fn serve_on(l: TcpListener, replies: Vec<(u16, Value)>) {
    std::thread::spawn(move || {
        for (code, reply) in replies {
            let (mut s, _) = l.accept().unwrap();
            let mut buf = vec![];
            let mut tmp = [0u8; 65536];
            loop {
                let n = s.read(&mut tmp).unwrap();
                buf.extend_from_slice(&tmp[..n]);
                let t = String::from_utf8_lossy(&buf).into_owned();
                if let Some((h, b)) = t.split_once("\r\n\r\n") {
                    let len = h.lines().find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap())).unwrap_or(0);
                    if b.len() >= len {
                        break;
                    }
                }
                if n == 0 {
                    break;
                }
            }
            let body = reply.to_string();
            write!(s, "HTTP/1.1 {code} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        }
    });
}

fn start_retrying(base: &str) -> Arc<throng_router::core::Core> {
    let dir = std::env::temp_dir().join(format!("throng-router-retry-{}", throng_swarmnet::random_id()));
    std::fs::create_dir_all(&dir).unwrap();
    let key = dir.join("model.key");
    std::fs::write(&key, "local\n").unwrap();
    let mut cfg = Config {
        name: "retry".into(),
        state_dir: dir,
        listen: "127.0.0.1:0".into(),
        api_listen: "127.0.0.1:0".into(),
        mdns: false,
        planner_model: "openai/local-model".into(),
        openai_key_file: key.display().to_string(),
        openai_base_url: format!("http://{base}/v1"),
        model_call_tries: 1,
        job_retries: 3,
        retry_base_s: 1,
        retry_max_s: 2,
        ..Default::default()
    };
    cfg.prices.insert("local-model".into(), (0.0, 0.0));
    throng_router::start(cfg).unwrap()
}

#[test]
fn research_retries_after_a_transient_failure_and_then_succeeds() {
    // the model server is not up yet: connection refused (transient)
    let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let addr = format!("127.0.0.1:{port}");
    let core = start_retrying(&addr);
    let id = throng_router::jobs::submit(&core, JobSpec { kind: "research".into(), goal: "g".into(), ..Default::default() }, "test").unwrap();
    let t = Instant::now();
    loop {
        let j = core.jobs.lock().unwrap().map.get(&id).cloned().unwrap();
        if j.retries >= 1 {
            assert_eq!(j.state, JobState::Queued, "back in the queue, not failed");
            assert!(j.log.iter().any(|l| l.contains("transient failure") && l.contains("retry 1/3")), "{:?}", j.log);
            break;
        }
        assert!(!matches!(j.state, JobState::Failed), "failed instead of retrying: {:?}", j.error);
        assert!(t.elapsed() < Duration::from_secs(20));
        std::thread::sleep(Duration::from_millis(20));
    }
    // the server wakes up: first a 503 (model loading, retried), then the answer
    serve_on(
        TcpListener::bind(&addr).unwrap(),
        vec![(503, json!({"error": {"message": "Loading model"}})), (200, json!({"choices": [{"message": {"role": "assistant", "content": "ok"}, "finish_reason": "stop"}]}))],
    );
    let j = wait_done(&core, &id);
    assert_eq!(j.state, JobState::Done, "{:?} {:?}", j.error, j.log);
    assert!(j.retries >= 2, "{}", j.retries);
    assert_eq!(j.error, None);
}

#[test]
fn permanent_failures_are_not_retried() {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap().to_string();
    serve_on(l, vec![(400, json!({"error": {"message": "bad request"}}))]);
    let core = start_retrying(&addr);
    let id = throng_router::jobs::submit(&core, JobSpec { kind: "research".into(), goal: "g".into(), ..Default::default() }, "test").unwrap();
    let j = wait_done(&core, &id);
    assert_eq!(j.state, JobState::Failed);
    assert_eq!(j.retries, 0);
}
