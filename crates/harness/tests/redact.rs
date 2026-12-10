//! Secret redaction: shapes, env values, stability, and the transcript path.

use serde_json::json;
use std::sync::{Arc, Once};
use throng_engine::{Engine, EngineConfig};
use throng_harness::llm::sched::LlmScheduler;
use throng_harness::redact::{patch_warning, redact};
use throng_harness::session::config::Config;
use throng_harness::session::mock::{call, reply, Scripted};
use throng_harness::session::{Mode, Session, SessionOptions};

const ENV_SECRET: &str = "zq9-envsecret-value-1234";
static INIT: Once = Once::new();

fn init() {
    INIT.call_once(|| {
        std::env::set_var("THRONG_TEST_API_TOKEN", ENV_SECRET);
        std::env::set_var("THRONG_TEST_SHORT_KEY", "short");
        let _ = redact("warm up the env set 12345678");
    });
}

fn masked(input: &str, label: &str) {
    init();
    let out = redact(input);
    assert!(out.contains(&format!("[redacted:{label}]")), "{input} -> {out}");
}

#[test]
fn every_key_shape_is_masked() {
    masked("key sk-ant-api03-abcdefghijklmnop1234", "anthropic-key");
    masked("key sk-abcdefghijklmnopqrstuvwx1234", "openai-key");
    masked("key sk-proj-abcdefghijklmnopqrstuvwx_1234", "openai-key");
    masked("t ghp_abcdefghijklmnopqrstuvwxyz0123456789", "github-token");
    masked("t gho_abcdefghijklmnopqrstuvwxyz0123456789", "github-token");
    masked("t ghs_abcdefghijklmnopqrstuvwxyz0123456789", "github-token");
    masked("t github_pat_11ABCDEFG0abcdefghijkl_mnopqrstuvwxyz", "github-token");
    masked("id AKIAIOSFODNN7EXAMPLE here", "aws-key");
    masked("k AIzaSyA1234567890abcdefghijklmnopqrstuvw", "google-key");
    masked("k sk_live_abcdefghij1234567890", "stripe-key");
    masked("k rk_live_abcdefghij1234567890", "stripe-key");
    masked("k sk_test_abcdefghij1234567890", "stripe-key");
    masked("t xoxb-1234567890-abcdefghij", "slack-token");
    masked("t xoxa-1234567890-abcdefghij", "slack-token");
    masked("t xoxp-1234567890-abcdefghij", "slack-token");
    masked("-----BEGIN RSA PRIVATE KEY-----\nMIIabc\ndef\n-----END RSA PRIVATE KEY-----\nafter", "private-key");
    masked("Authorization: Bearer abcdef1234567890abcdef", "bearer-token");
    masked("password = hunter2hunter2", "secret");
    masked(r#"{"api_key": "abcdefgh12345"}"#, "secret");
    masked("client_secret: 'abcdefghijkl'", "secret");
    assert!(!redact("-----BEGIN PRIVATE KEY-----\nMIIabc\n-----END PRIVATE KEY-----").contains("MIIabc"));
    assert!(redact("Authorization: Bearer abcdef1234567890abcdef").starts_with("Authorization: Bearer [red"));
}

#[test]
fn env_values_are_masked() {
    init();
    let input = format!("the value is {ENV_SECRET} ok");
    let out = redact(&input);
    assert!(!out.contains(ENV_SECRET), "{out}");
    // Short values are not treated as secrets.
    assert_eq!(redact("my short value is short ok"), "my short value is short ok");
}

#[test]
fn normal_code_is_untouched() {
    init();
    for s in [
        "let token = next_token();",
        "fn parse_token(tokens: &[Token]) -> Option<Token> { None }",
        "max_tokens: 4096,",
        "let password = \"\";",
        "token = \"abc\"",
        "const SECRET_LEN: usize = 32;",
        "the sk-learn library and a task-list",
        "token_count = 12345678",
        "if token == other_token {",
        "let key = value;",
    ] {
        let out = redact(s);
        assert!(matches!(out, std::borrow::Cow::Borrowed(_)) && out == s, "changed: {s} -> {out}");
    }
}

#[test]
fn markers_are_stable() {
    init();
    let a = redact("a sk-ant-api03-abcdefghijklmnop1234 b");
    let b = redact("a sk-ant-api03-zzzzzzzzzzzzzzzzzzzz b");
    assert_eq!(a, b);
    assert_eq!(a, "a [redacted:anthropic-key] b");
    assert_eq!(redact(&a), a);
}

#[test]
fn patch_warning_fires() {
    let patch = "--- a/x.env\n+++ b/x.env\n@@ -0,0 +1 @@\n+KEY=ghp_abcdefghijklmnopqrstuvwxyz0123456789\n";
    let w = patch_warning(patch).unwrap();
    assert!(w.contains("x.env"));
    assert!(patch_warning("+++ b/a.rs\n+let x = 1;\n").is_none());
    // Removing a key is not adding one.
    assert!(patch_warning("+++ b/a.rs\n-ghp_abcdefghijklmnopqrstuvwxyz0123456789\n").is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tool_output_reaches_transcript_masked() {
    init();
    let repo = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    std::fs::write(repo.path().join("creds.txt"), "ANTHROPIC=sk-ant-api03-abcdefghijklmnop1234\n").unwrap();
    std::fs::write(repo.path().join("throng.toml"), "[check.test]\nrun = \"echo ok\"\ninputs = [\"creds.txt\"]\n").unwrap();
    let engine = Engine::new(EngineConfig::default_in(data.path().to_path_buf()));
    let m = Scripted::register("mock-redact");
    m.script("You are throng", vec![call("read_file", json!({"path": "creds.txt"})), reply("done")]);
    let config = Config::parse("[models]\nlead = \"mock-redact/lead\"\nworker = \"mock-redact/worker\"\n").unwrap();
    let o = SessionOptions {
        repo: repo.path().to_path_buf(),
        data_dir: data.path().to_path_buf(),
        config,
        mode: Some(Mode::Verified),
        model: None,
        resume: None,
        interactive: false,
        auto_approve: false,
        budget_usd: None,
    };
    let s = Session::open(o, engine, Arc::new(LlmScheduler::new())).await.unwrap();
    s.send("read it").await.unwrap();
    let reqs = m.requests.lock();
    let all: String = reqs.iter().flat_map(|r| r.messages.iter().map(|m| m.content.clone())).collect::<Vec<_>>().join("\n");
    assert!(all.contains("[redacted:anthropic-key]"), "{all}");
    assert!(!all.contains("abcdefghijklmnop1234"));
    let mut files = std::fs::read_dir(data.path().join("sessions")).unwrap().flatten();
    let text = std::fs::read_to_string(files.next().unwrap().path()).unwrap();
    assert!(!text.contains("abcdefghijklmnop1234"), "{text}");
    // The user's file is untouched.
    assert!(std::fs::read_to_string(repo.path().join("creds.txt")).unwrap().contains("abcdefghijklmnop1234"));
}
