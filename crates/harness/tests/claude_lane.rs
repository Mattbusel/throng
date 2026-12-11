//! The claude-code model lane: request rendering, result parsing, error
//! classes and pricing. No Claude Code process is started here.

use throng_harness::llm::claude_lane::{canonical_model, classify, parse_result, render, ClaudeCodeLane};
use throng_harness::llm::{ChatRequest, Message, Provider, Role};

fn msg(role: Role, content: &str) -> Message {
    Message { role, content: content.into(), ..serde_json::from_str(r#"{"role":"user","content":""}"#).unwrap() }
}

fn req(messages: Vec<Message>) -> ChatRequest {
    ChatRequest { model: "haiku".into(), messages, tools: vec![], native_tools: false, temperature: None, seed: None, max_tokens: 1024, num_ctx: None }
}

#[test]
fn single_user_message_is_sent_as_is_with_system_separate() {
    let (sys, body) = render(&req(vec![msg(Role::System, "be terse"), msg(Role::System, "problem P"), msg(Role::User, "mutate this")]));
    assert_eq!(sys, "be terse\n\nproblem P");
    assert_eq!(body, "mutate this");
}

#[test]
fn conversation_is_written_out_ending_with_the_last_turn() {
    let (_, body) = render(&req(vec![msg(Role::User, "read a.rs"), msg(Role::Assistant, "calling read"), msg(Role::Tool, "fn main() {}"), msg(Role::User, "now fix it")]));
    let (a, b, c, d) =
        (body.find("[User]\nread a.rs").unwrap(), body.find("[Assistant]\ncalling read").unwrap(), body.find("[Tool result]\nfn main() {}").unwrap(), body.find("[User]\nnow fix it").unwrap());
    assert!(a < b && b < c && c < d);
}

#[test]
fn parses_text_and_usage_from_claude_json() {
    let out = "some banner\n{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"pong\",\"total_cost_usd\":0.0012,\"usage\":{\"input_tokens\":2,\"cache_creation_input_tokens\":5834,\"cache_read_input_tokens\":7,\"output_tokens\":4}}\n";
    let (text, u) = parse_result(out).unwrap();
    assert_eq!(text, "pong");
    assert_eq!((u.input_tokens, u.output_tokens, u.cache_read_tokens, u.cache_write_tokens), (2, 4, 7, 5834));
}

#[test]
fn error_results_are_classified() {
    let limit = parse_result(r#"{"type":"result","subtype":"success","is_error":true,"result":"Claude AI usage limit reached|1765450800"}"#).unwrap_err();
    assert!(!limit.retryable, "usage limits are not retried");
    let busy = classify("API Error: 529 overloaded");
    assert!(busy.retryable && busy.retry_after_ms.is_some());
    assert!(classify("Invalid API key · Please run /login").auth);
    assert!(parse_result("not json at all").is_err());
}

#[test]
fn aliases_map_to_model_ids_for_pricing() {
    assert_eq!(canonical_model("haiku"), "claude-haiku-5-5");
    assert_eq!(canonical_model("sonnet"), "claude-sonnet-5-5");
    assert_eq!(canonical_model("claude-opus-5-5"), "claude-opus-5-5");
    assert!(ClaudeCodeLane.model_price("definitely-not-a-model").is_none());
}

/// Live: one real call through the user's Claude Code login. Run with
/// `THRONG_LIVE_CLAUDE=1 cargo test -p throng-harness --test claude_lane live -- --ignored`.
#[tokio::test]
#[ignore]
async fn live_call_through_claude_code() {
    if std::env::var("THRONG_LIVE_CLAUDE").is_err() {
        return;
    }
    let r = req(vec![msg(Role::System, "Answer with one word."), msg(Role::User, "What is the capital of France?")]);
    let resp = ClaudeCodeLane.chat(&r, &|_| {}).await.expect("call");
    assert!(resp.text.to_lowercase().contains("paris"), "got {:?}", resp.text);
    assert!(resp.usage.output_tokens > 0);
    let price = ClaudeCodeLane.model_price("haiku");
    eprintln!("text={:?} usage={:?} price={:?} ms={}", resp.text, resp.usage, price, resp.total_ms);
}
