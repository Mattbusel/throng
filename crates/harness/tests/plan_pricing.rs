//! Plan-lane pricing: Claude Code calls on a Claude plan are priced at their
//! list-price equivalent (Claude Code's own `total_cost_usd`, else the API
//! list price of the model behind the alias) and billed to the plan, so the
//! session ledger never shows them as unpriced $0.
//!
//! The fixture `claude_p_haiku.json` follows the documented shape of
//! `claude -p --output-format json`. Its usage (in 6, out 998, cache write
//! 4,003, cache read 1,944, model haiku) is a measured haiku-lane fix;
//! `total_cost_usd` is that usage at Haiku 5.5 list prices with 1-hour cache
//! writes, the rate Claude Code's own reported costs reconcile with.

use serde_json::{json, Value};
use std::path::Path;
use std::sync::Arc;
use throng_engine::{Engine, EngineConfig};
use throng_harness::llm::claude_lane::{parse_result, reported_cost};
use throng_harness::llm::sched::LlmScheduler;
use throng_harness::llm::ChatResponse;
use throng_harness::session::config::Config;
use throng_harness::session::cost::{billed_to, billed_to_in, price_call_reported};
use throng_harness::session::mock::{reply, Scripted};
use throng_harness::session::verdict::Outcome;
use throng_harness::session::{Mode, Session, SessionOptions};

fn fixture() -> String {
    std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/claude_p_haiku.json")).unwrap()
}

#[test]
fn reported_total_cost_prices_the_call_within_two_percent() {
    let out = fixture();
    let (_, u) = parse_result(&out).unwrap();
    assert_eq!((u.input_tokens, u.output_tokens, u.cache_write_tokens, u.cache_read_tokens), (6, 998, 4003, 1944));
    let reported = reported_cost(&out).expect("fixture has total_cost_usd");
    let usd = price_call_reported("claude-code", "haiku", &u, None, Some(reported)).expect("priced");
    assert!((usd - reported).abs() / reported <= 0.02, "priced {usd}, Claude Code reported {reported}");
    assert_eq!(billed_to_in("claude-code", &|_| None), "claude-plan");
}

/// Without `total_cost_usd`, the list-price fallback prices cache writes at
/// the 1-hour rate, so it reconciles with what Claude Code reports for the
/// same usage ($0.00131964; at 5-minute rates it would be $0.00102).
#[test]
fn without_total_cost_the_haiku_list_price_reconciles_with_claude_codes_own() {
    let full = fixture();
    let reported = reported_cost(&full).expect("fixture has total_cost_usd");
    let mut v: Value = serde_json::from_str(&full).unwrap();
    v.as_object_mut().unwrap().remove("total_cost_usd");
    let out = v.to_string();
    assert!(reported_cost(&out).is_none());
    let (_, u) = parse_result(&out).unwrap();
    for model in ["haiku", "haiku@low", "claude-haiku-5-5"] {
        let usd = price_call_reported("claude-code", model, &u, None, None).expect("list price");
        assert!((usd - reported).abs() / reported <= 0.02, "{model}: list {usd}, Claude Code reported {reported}");
    }
    // The lane's own price row (budget accounting) uses the same 1-hour cache-write rate.
    use throng_harness::llm::Provider;
    let p = throng_harness::llm::claude_lane::ClaudeCodeLane.model_price("haiku").expect("haiku is priced");
    assert!((p.cache_write.unwrap() - 2.0 * p.input).abs() < 1e-12, "1-hour writes are 2x input: {p:?}");
}

/// A scripted `claude-code` lead: the ledger prices every call, takes the
/// lane's reported cost when there is one, and the verdict says the plan pays.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn scripted_claude_code_run_leaves_nothing_unpriced() {
    let repo = tempfile::tempdir().unwrap();
    std::fs::write(repo.path().join("notes.md"), "# notes\n").unwrap();
    let data = tempfile::tempdir().unwrap();
    let mut cfg = EngineConfig::default_in(data.path().to_path_buf());
    cfg.slots_per_project = 1;
    let engine = Engine::new(cfg);
    let sched = Arc::new(LlmScheduler::new());
    // Stands in for the claude-code lane: no Claude Code process starts.
    let m = Scripted::register("claude-code");
    m.script("", vec![ChatResponse { raw: Some(json!({"total_cost_usd": 0.0042})), ..reply("The notes file has one heading.") }, reply("Nothing else to add.")]);
    let config = Config::parse("[models]\nlead = \"claude-code/haiku\"\n").unwrap();
    let o = SessionOptions {
        repo: repo.path().to_path_buf(),
        data_dir: data.path().to_path_buf(),
        config,
        mode: Some(Mode::Ask),
        model: None,
        resume: None,
        interactive: false,
        auto_approve: false,
        budget_usd: None,
    };
    let s = Session::open(o, engine, sched).await.unwrap();
    let first = s.send("what is in notes.md?").await.unwrap();
    let second = s.send("anything else?").await.unwrap();
    let l = s.ledger();
    assert!(!l.unpriced.keys().any(|k| k.starts_with("claude-code/")), "unpriced: {:?}", l.unpriced);
    let by = &l.by_model["claude-code/haiku"];
    assert_eq!(by.calls, 2);
    // The first call carries Claude Code's reported cost; the second is priced at list.
    let v1 = first.verdict.expect("verdict");
    assert!((v1.cost.usd_list_equivalent - 0.0042).abs() < 1e-12, "{:?}", v1.cost);
    let v2 = second.verdict.expect("verdict");
    assert!(v2.cost.usd_list_equivalent > 0.0 && v2.cost.usd_list_equivalent < 0.0042, "{:?}", v2.cost);
    assert!((l.usd() - (v1.cost.usd_list_equivalent + v2.cost.usd_list_equivalent)).abs() < 1e-12);
    // The plan pays unless Claude Code would bill an API key, a token, a
    // cloud provider or a profile from this environment instead.
    let plan = billed_to("claude-code");
    for v in [&v1, &v2] {
        assert_eq!(v.cost.billed_to, plan);
        assert_eq!(v.outcome, Outcome::Answered);
        assert!(v.cost.tokens_in > 0 && v.cost.tokens_out > 0);
    }
    if plan == "claude-plan" {
        assert!(v1.cost.label().contains("list-price equivalent, billed to your Claude plan"), "{}", v1.cost.label());
    }
    let st = s.status();
    assert_eq!(st.billed_to, plan);
    assert_eq!(st.tokens, l.total.tokens());
}
