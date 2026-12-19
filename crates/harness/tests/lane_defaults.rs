//! The Claude-plan lane and the session defaults (0.6.0 R2/V8):
//! - the claude-code lane is a text-protocol lane: the session puts its tool
//!   list and call format in the prompt (0.5.20 left them out, and Sonnet
//!   answered that it had no tools), and Claude Code gets an empty tool
//!   allowlist, never a deny list;
//! - context windows, the provider `throng run` picks, and default model ids.
//! No model is called: the session test uses a scripted text-protocol lane.

use std::sync::Arc;
use throng_engine::{Engine, EngineConfig};
use throng_harness::llm::claude_lane::{lane_args, ClaudeCodeLane};
use throng_harness::llm::sched::LlmScheduler;
use throng_harness::llm::{pricing, Provider};
use throng_harness::session::config::{default_model, resolve_provider, Config, LocalProviders};
use throng_harness::session::cost::context_window;
use throng_harness::session::mock::{reply, Scripted};
use throng_harness::session::verdict::Outcome;
use throng_harness::session::{Mode, Session, SessionOptions};

#[test]
fn the_claude_code_lane_is_a_text_protocol_lane_with_an_empty_tool_allowlist() {
    assert!(ClaudeCodeLane.text_tools());
    assert!(throng_harness::llm::text_tools_kind("claude-code"));
    assert!(!throng_harness::llm::text_tools_kind("anthropic"));
    let a = lane_args("sonnet", Some("high"), "SYSTEM", "{}");
    let at = |flag: &str| a.iter().position(|x| x == flag).unwrap_or_else(|| panic!("{flag} missing: {a:?}"));
    assert_eq!(a[at("--tools") + 1], "", "an allowlist with nothing on it");
    assert_eq!(a[at("--max-turns") + 1], "1");
    assert_eq!(a[at("--system-prompt") + 1], "SYSTEM");
    assert_eq!(a[at("--effort") + 1], "high");
    for deny in ["--disallowedTools", "--disallowed-tools", "--allowedTools", "--allowed-tools", "--dangerously-skip-permissions", "--mcp-config"] {
        assert!(!a.iter().any(|x| x == deny), "{deny} in {a:?}");
    }
}

#[test]
fn claude_code_aliases_have_a_200k_context_window() {
    for m in ["sonnet", "haiku", "opus", "fable", "haiku@high"] {
        assert_eq!(context_window("claude-code", m, None), 200_000, "{m}");
    }
    assert_eq!(context_window("anthropic", "claude-opus-5", None), 200_000);
}

#[test]
fn run_resolves_auto_the_way_a_bare_throng_does() {
    let none = |_: &str| -> Option<String> { None };
    let signed_in = LocalProviders { claude_code: true, ollama: true, ..Default::default() };
    assert_eq!(resolve_provider("auto", &none, signed_in), "claude-code");
    assert_eq!(resolve_provider("", &none, signed_in), "claude-code");
    assert_eq!(resolve_provider("auto", &none, LocalProviders { claude_code: false, ollama: true, ..Default::default() }), "ollama");
    assert_eq!(resolve_provider("auto", &none, LocalProviders::default()), "ollama");
    assert_eq!(resolve_provider("Anthropic", &none, signed_in), "anthropic");
}

#[test]
fn default_models_are_current_priced_ids() {
    assert_eq!(default_model("claude-code"), "haiku", "the measured Claude-plan default (bench/results/lane-pilot-0.6.md)");
    for kind in ["openai", "gemini", "anthropic", "openrouter", "groq", "deepseek", "xai", "mistral", "together", "fireworks"] {
        let m = default_model(kind);
        assert!(pricing::price_for(kind, m).is_some(), "{kind}/{m} has no llm-prices row");
    }
    assert!(ClaudeCodeLane.model_price(default_model("claude-code")).is_some());
}

/// A scripted lane standing in for claude-code: the lead's system prompt must
/// carry the tool list and call format, calls written as text must run, and
/// the turn's final message must hold no call markup.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_text_protocol_lead_gets_the_tool_protocol_and_its_text_calls_run() {
    let repo = tempfile::tempdir().unwrap();
    std::fs::write(repo.path().join("notes.md"), "# notes\nold line\n").unwrap();
    let data = tempfile::tempdir().unwrap();
    let mut cfg = EngineConfig::default_in(data.path().to_path_buf());
    cfg.slots_per_project = 1;
    let engine = Engine::new(cfg);
    let sched = Arc::new(LlmScheduler::new());
    let m = Scripted::register("mock-textlane");
    m.text_tools.store(true, std::sync::atomic::Ordering::Relaxed);
    let call =
        "Editing.\n<invoke name=\"edit_file\">\n<parameter name=\"path\">notes.md</parameter>\n<parameter name=\"old\">old line</parameter>\n<parameter name=\"new\">new line</parameter>\n</invoke>";
    m.script("", vec![reply(call), reply("Changed notes.md.")]);
    let config = Config::parse("[models]\nlead = \"mock-textlane/lead\"\n").unwrap();
    let o = SessionOptions {
        repo: repo.path().to_path_buf(),
        data_dir: data.path().to_path_buf(),
        config,
        mode: Some(Mode::Ask),
        model: None,
        resume: None,
        interactive: false,
        auto_approve: true,
        budget_usd: None,
    };
    let s = Session::open(o, engine, sched).await.unwrap();
    let out = s.send("change the old line").await.unwrap();
    let reqs = m.requests.lock().clone();
    assert!(!reqs.is_empty());
    let system = &reqs[0].messages[0].content;
    assert!(!reqs[0].native_tools, "a text-protocol lane is never asked for native calls");
    assert!(system.contains("To use a tool, write a block"), "the call format is in the prompt");
    for t in ["read_file(", "edit_file(", "check("] {
        assert!(system.contains(t), "the tool list names {t}");
    }
    assert!(s.workspace().read("notes.md").map(|b| String::from_utf8_lossy(&b).contains("new line")).unwrap_or(false), "the text call ran");
    assert_eq!(out.text, "Changed notes.md.");
    assert!(!out.text.contains('<'));
    assert!(out.verdict.is_some_and(|v| v.outcome != Outcome::Error));
}

/// A text-protocol lane cannot carry native calls, so a `native_tools = true`
/// setting (or a swarm's native choice made for another role's model) must not
/// take the tool list out of its prompt: that is the 0.5.20 "no tools" failure.
#[test]
fn a_text_protocol_lane_is_never_native() {
    use throng_harness::llm::native_tools_for;
    assert!(!native_tools_for("claude-code", Some(true), true), "a setting cannot make the claude-code lane native");
    assert!(!native_tools_for("claude-code", None, true));
    assert!(native_tools_for("anthropic", None, true));
    assert!(!native_tools_for("anthropic", Some(false), true));
    assert!(native_tools_for("ollama", Some(true), false));
    assert!(!native_tools_for("ollama", None, false));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn native_tools_true_does_not_take_the_tool_list_from_a_text_lane() {
    let repo = tempfile::tempdir().unwrap();
    std::fs::write(repo.path().join("notes.md"), "# notes\nold line\n").unwrap();
    let data = tempfile::tempdir().unwrap();
    let mut cfg = EngineConfig::default_in(data.path().to_path_buf());
    cfg.slots_per_project = 1;
    let engine = Engine::new(cfg);
    let sched = Arc::new(LlmScheduler::new());
    let m = Scripted::register("mock-textlane-native");
    m.text_tools.store(true, std::sync::atomic::Ordering::Relaxed);
    m.script("", vec![reply("Nothing to change.")]);
    let config = Config::parse("[models]\nlead = \"mock-textlane-native/lead\"\n\n[providers.mock-textlane-native]\nnative_tools = true\n").unwrap();
    let o = SessionOptions {
        repo: repo.path().to_path_buf(),
        data_dir: data.path().to_path_buf(),
        config,
        mode: Some(Mode::Ask),
        model: None,
        resume: None,
        interactive: false,
        auto_approve: true,
        budget_usd: None,
    };
    let s = Session::open(o, engine, sched).await.unwrap();
    s.send("what is in notes.md?").await.unwrap();
    let reqs = m.requests.lock().clone();
    assert!(!reqs.is_empty());
    assert!(!reqs[0].native_tools, "native_tools = true cannot make a text-protocol lane native");
    assert!(reqs[0].messages[0].content.contains("To use a tool, write a block"), "the call format stays in the prompt");
}
