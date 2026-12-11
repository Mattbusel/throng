//! The model registry, calibration and verified-cost routing. OpenRouter and
//! Ollama answer from fixture JSON and the models are scripted mock providers:
//! nothing touches the network.

use std::collections::HashMap;
use std::sync::Arc;
use throng_harness::knowledge::Knowledge;
use throng_harness::llm::{build_provider, ChatResponse, ProviderConfig};
use throng_harness::models::calibrate::{calibrate, CalibrateOptions, EngineVerifier, Suite};
use throng_harness::models::router::{append_outcome, read_outcomes, Counter, Outcome, OutcomeTable, Router};
use throng_harness::models::{self, Fetch, Registry, Route, SyncOptions};
use throng_harness::session::config::ModelSpec;
use throng_harness::session::mock::{reply, Scripted};

const OR_V1: &str = include_str!("fixtures/openrouter_models.json");
const OR_V2: &str = include_str!("fixtures/openrouter_models_v2.json");
const TAGS: &str = include_str!("fixtures/ollama_tags.json");

/// url -> body; a missing url is a network failure.
struct Fixture(HashMap<String, String>);

#[async_trait::async_trait]
impl Fetch for Fixture {
    async fn get(&self, url: &str) -> anyhow::Result<String> {
        self.0.get(url).cloned().ok_or_else(|| anyhow::anyhow!("connection refused: {url}"))
    }
}

fn fixture(or: Option<&str>, tags: Option<&str>) -> Fixture {
    let mut m = HashMap::new();
    if let Some(b) = or {
        m.insert("http://fixture/or".to_string(), b.to_string());
    }
    if let Some(b) = tags {
        m.insert("http://fixture/ollama/api/tags".to_string(), b.to_string());
    }
    Fixture(m)
}

fn opts<'a>(f: &'a Fixture, configured: Vec<ModelSpec>, today: &str) -> SyncOptions<'a> {
    SyncOptions { fetch: f, openrouter_url: "http://fixture/or".into(), ollama_url: "http://fixture/ollama".into(), configured, today: today.into() }
}

#[tokio::test]
async fn sync_merges_sources_and_flags_new_and_free() {
    let home = tempfile::tempdir().unwrap();
    let configured = vec![ModelSpec::new("anthropic", "claude-sonnet-4-5")];
    let f = fixture(Some(OR_V1), Some(TAGS));
    let r = models::sync(home.path(), &opts(&f, configured.clone(), "2026-12-01")).await.unwrap();
    assert!(!r.kept_previous);
    assert_eq!(r.openrouter, Some(4));
    assert_eq!(r.ollama, Some(2));
    assert!(r.new.contains(&"acme/zeta-1".to_string()), "{:?}", &r.new[..r.new.len().min(10)]);
    assert!(r.new_free.contains(&"meta-llama/llama-3.3-70b-instruct:free".to_string()));
    assert!(r.new_free.contains(&"ollama/qwen3.5:9b".to_string()), "local models are free");

    let reg = Registry::load(home.path());
    // One OpenRouter id and the direct id are the same model with two routes.
    let sonnet = reg.get("claude-sonnet-4-5").expect("merged entry");
    assert!(sonnet.routes.iter().any(|r| r.provider == "openrouter" && r.model == "anthropic/claude-sonnet-4.5"));
    assert!(sonnet.routes.iter().any(|r| r.provider == "anthropic"));
    assert_eq!(sonnet.context, Some(200_000));
    assert_eq!(sonnet.price_in, Some(3.0));
    assert_eq!(sonnet.price_out, Some(15.0));
    assert_eq!(sonnet.first_seen, "2026-12-01");
    let or_route = sonnet.routes.iter().find(|r| r.provider == "openrouter").unwrap();
    assert_eq!(or_route.cache_read, Some(0.3));
    assert_eq!(or_route.cache_write, Some(3.75));
    // :free variants are $0 and free; the variable-priced router has no price.
    let free = reg.get("meta-llama/llama-3.3-70b-instruct:free").unwrap();
    assert!(free.free);
    assert_eq!((free.price_in, free.price_out), (Some(0.0), Some(0.0)));
    assert!(!reg.get("acme/zeta-1").unwrap().free);
    assert_eq!(reg.get("acme/zeta-1").unwrap().price_in, Some(0.4));
    assert_eq!(reg.get("openrouter/auto").unwrap().price_in, None);
    assert!(reg.get("ollama/qwen3.5:9b").unwrap().free);
    // Direct prices from llm_prices arrive without any OpenRouter entry.
    assert!(r.direct > 0 && reg.get("gpt-4o").map(|e| e.routes.iter().any(|r| r.provider == "openai")).unwrap_or(false));

    // A later sync lists only what is new since, and keeps first_seen.
    let f2 = fixture(Some(OR_V2), None);
    let r2 = models::sync(home.path(), &opts(&f2, configured, "2026-12-08")).await.unwrap();
    assert_eq!(r2.new, vec!["acme/zeta-2".to_string(), "acme/zeta-2:free".to_string()]);
    assert_eq!(r2.new_free, vec!["acme/zeta-2:free".to_string()]);
    assert_eq!(r2.ollama, None, "Ollama not running is fine");
    let reg = Registry::load(home.path());
    assert_eq!(reg.get("acme/zeta-1").unwrap().first_seen, "2026-12-01", "older models stay");
    assert_eq!(reg.get("acme/zeta-2").unwrap().first_seen, "2026-12-08");
    assert_eq!(reg.new_ids, r2.new);
}

#[tokio::test]
async fn failed_fetch_keeps_the_previous_registry() {
    let home = tempfile::tempdir().unwrap();
    let f = fixture(Some(OR_V1), None);
    models::sync(home.path(), &opts(&f, vec![], "2026-12-01")).await.unwrap();
    let before = std::fs::read(Registry::path(home.path())).unwrap();

    let down = fixture(None, None);
    let r = models::sync(home.path(), &opts(&down, vec![], "2026-12-09")).await.unwrap();
    assert!(r.kept_previous);
    assert!(r.errors.iter().any(|e| e.contains("openrouter")));
    assert!(r.new.is_empty());
    assert_eq!(std::fs::read(Registry::path(home.path())).unwrap(), before);

    // Garbage is a failure too.
    let junk = fixture(Some("<html>rate limited</html>"), None);
    assert!(models::sync(home.path(), &opts(&junk, vec![], "2026-12-09")).await.unwrap().kept_previous);
    assert_eq!(std::fs::read(Registry::path(home.path())).unwrap(), before);
}

#[test]
fn openrouter_is_a_preset_provider() {
    let cfg = ProviderConfig {
        kind: "openrouter".into(),
        base_url: None,
        api_key: Some("k".into()),
        model: "meta-llama/llama-3.3-70b-instruct:free".into(),
        concurrency: None,
        rpm: None,
        price_in: None,
        price_out: None,
    };
    let p = build_provider(&cfg).unwrap();
    assert_eq!(p.kind(), "openrouter");
    let preset = throng_harness::llm::preset("openrouter").unwrap();
    assert_eq!(preset.base_url, "https://openrouter.ai/api/v1");
    assert_eq!(preset.key_env, Some("OPENROUTER_API_KEY"));
}

fn route(provider: &str, model: &str, i: f64, o: f64) -> Route {
    Route { provider: provider.into(), model: model.into(), price_in: Some(i), price_out: Some(o), cache_read: None, cache_write: None }
}

fn registry(models: &[(&str, &str, f64, f64)]) -> Registry {
    let mut reg = Registry::default();
    for (id, provider, i, o) in models {
        reg.upsert(id, route(provider, id, *i, *o), None, None, "2026-12-01");
    }
    reg
}

fn reply_(text: &str) -> ChatResponse {
    reply(text)
}

const CLAMP_FIXED: &str = "```rust\npub fn clamp(x: i32, lo: i32, hi: i32) -> i32 {\n    if x < lo {\n        lo\n    } else if x > hi {\n        hi\n    } else {\n        x\n    }\n}\n```";

fn script_model(m: &Scripted, squares: &str, split: &str, filter: &str, clamp: &str) {
    m.script("calibration read-py-squares", vec![reply_(squares)]);
    m.script("calibration read-rs-split", vec![reply_(split)]);
    m.script("calibration read-py-filter", vec![reply_(filter)]);
    m.script("calibration bug-rs-clamp", vec![reply_(clamp)]);
}

fn small_suite() -> Suite {
    Suite::builtin().only(&["read-py-squares", "read-rs-split", "read-py-filter", "bug-rs-clamp"])
}

fn make(r: &Route) -> anyhow::Result<Arc<dyn throng_harness::llm::Provider>> {
    build_provider(&ProviderConfig { kind: r.provider.clone(), base_url: None, api_key: None, model: r.model.clone(), concurrency: None, rpm: None, price_in: None, price_out: None })
}

#[test]
fn the_shipped_suite_has_twelve_tasks() {
    let s = Suite::builtin();
    assert_eq!(s.tasks.len(), 12);
    let n = |k: &str| s.tasks.iter().filter(|t| t.kind == k).count();
    assert_eq!((n("bug"), n("evolve"), n("read")), (6, 3, 3));
    assert!(s.tasks.iter().filter(|t| t.kind == "read").all(|t| t.answer.is_some()));
    assert!(s.tasks.iter().filter(|t| t.kind != "read").all(|t| t.target.is_some() && t.files.len() == 2));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn calibrate_records_outcomes_and_skips_done_pairs() {
    let home = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let reg = registry(&[("mock-cal-good", "mock-cal-good", 2.0, 8.0), ("mock-cal-bad", "mock-cal-bad", 1.0, 4.0)]);
    reg.save(home.path()).unwrap();
    let good = Scripted::register("mock-cal-good");
    good.prompt_tokens.store(1000, std::sync::atomic::Ordering::Relaxed);
    script_model(&good, "30", "3", "The answer is\n12", CLAMP_FIXED);
    let bad = Scripted::register("mock-cal-bad");
    script_model(&bad, "31", "3.", "`12`", "```rust\nfn broken( {\n```");

    let verifier = EngineVerifier::new(data.path());
    let suite = small_suite();
    let o = CalibrateOptions { models: vec!["mock-cal-good".into(), "mock-cal-bad".into()], new_only: false, max_usd: None };
    let rep = calibrate(home.path(), &o, &suite, &make, &|_| true, &verifier).await.unwrap();
    assert!(rep.errors.is_empty(), "{:?}", rep.errors);
    assert_eq!(rep.ran.len(), 8);
    let passed = |m: &str, t: &str| rep.ran.iter().find(|r| r.0 == m && r.1 == t).unwrap().2;
    assert!(passed("mock-cal-good", "read-py-squares") && passed("mock-cal-good", "read-rs-split") && passed("mock-cal-good", "read-py-filter") && passed("mock-cal-good", "bug-rs-clamp"));
    assert!(!passed("mock-cal-bad", "read-py-squares"));
    assert!(passed("mock-cal-bad", "read-rs-split") && passed("mock-cal-bad", "read-py-filter"));
    assert!(!passed("mock-cal-bad", "bug-rs-clamp"), "code that does not build fails verification");

    let out = read_outcomes(home.path());
    assert_eq!(out.len(), 8);
    let g = out.iter().find(|o| o.model == "mock-cal-good" && o.task == "bug-rs-clamp").unwrap();
    assert_eq!((g.kind.as_str(), g.passed, g.tokens, g.source.as_str(), g.suite), ("bug", true, 1050, "calibration", suite.version));
    assert!((g.cost_usd - (1000.0 * 2.0 + 50.0 * 8.0) / 1e6).abs() < 1e-12, "cost from the registry price: {}", g.cost_usd);
    assert!(rep.spent_usd > 0.0);

    // Same suite version: nothing runs again (the scripts are exhausted, so a rerun would fail).
    let again = calibrate(home.path(), &o, &suite, &make, &|_| true, &verifier).await.unwrap();
    assert!(again.ran.is_empty());
    assert_eq!(again.skipped_done, 8);
    assert_eq!(read_outcomes(home.path()).len(), 8);

    // A new suite version calibrates again.
    let mut v2 = suite.clone();
    v2.version += 1;
    script_model(&good, "30", "3", "12", CLAMP_FIXED);
    let o2 = CalibrateOptions { models: vec!["mock-cal-good".into()], ..Default::default() };
    assert_eq!(calibrate(home.path(), &o2, &v2, &make, &|_| true, &verifier).await.unwrap().ran.len(), 4);

    // Unknown ids and unusable routes are reported, not guessed.
    let o3 = CalibrateOptions { models: vec!["nope".into(), "mock-cal-bad".into()], ..Default::default() };
    let r3 = calibrate(home.path(), &o3, &v2, &make, &|_| false, &verifier).await.unwrap();
    assert_eq!(r3.skipped_models.len(), 2);
}

#[tokio::test]
async fn calibrate_new_and_max_usd() {
    let home = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let mut reg = registry(&[("mock-cal-old", "mock-cal-old", 1.0, 1.0), ("mock-cal-new", "mock-cal-new", 100.0, 100.0)]);
    reg.new_ids = vec!["mock-cal-new".into()];
    reg.save(home.path()).unwrap();
    let old = Scripted::register("mock-cal-old");
    old.script("calibration", vec![reply("30")]);
    let new = Scripted::register("mock-cal-new");
    new.prompt_tokens.store(1_000_000, std::sync::atomic::Ordering::Relaxed);
    new.script("calibration", vec![reply("30")]);
    let verifier = EngineVerifier::new(data.path());
    let suite = Suite::builtin().only(&["read-py-squares", "read-rs-split"]);

    // --new runs only the models the last sync found; --max-usd stops after the one that overspent.
    let o = CalibrateOptions { models: vec![], new_only: true, max_usd: Some(0.1) };
    let r = calibrate(home.path(), &o, &suite, &make, &|_| true, &verifier).await.unwrap();
    assert!(r.ran.is_empty() && r.stopped_by_budget, "a $0.15 task does not fit in $0.1: {:?}", r.ran);
    assert!(read_outcomes(home.path()).is_empty());
    let r = calibrate(home.path(), &CalibrateOptions { new_only: true, max_usd: Some(5.0), ..Default::default() }, &suite, &make, &|_| true, &verifier).await.unwrap();
    assert_eq!(r.ran.len(), 1, "one task fits, the second would pass the cap");
    assert!(r.stopped_by_budget);
    assert!(r.ran.iter().all(|x| x.0 == "mock-cal-new"));
    assert!(calibrate(home.path(), &CalibrateOptions::default(), &suite, &make, &|_| true, &verifier).await.is_err(), "needs --models or --new");
}

fn outcome(model: &str, kind: &str, passed: bool, source: &str) -> Outcome {
    Outcome {
        ts_ms: 1,
        model: model.into(),
        route: format!("{model}/{model}"),
        kind: kind.into(),
        task: "t".into(),
        suite: 1,
        passed,
        tokens: 10_000,
        cost_usd: 0.0,
        latency_ms: 5,
        source: source.into(),
    }
}

fn table(rows: &[(&str, &str, u64, u64, bool)]) -> OutcomeTable {
    let mut t = OutcomeTable::default();
    for (model, kind, attempts, passes, established) in rows {
        t.add(kind, model, Counter { attempts: *attempts, passes: *passes, tokens: 10_000 * attempts, cost_usd: 0.0, established: *established });
    }
    t
}

#[test]
fn pick_prefers_cheaper_at_equal_pass_rate() {
    let reg = registry(&[("big", "mock-a", 3.0, 15.0), ("small", "mock-b", 0.5, 2.0)]);
    let t = table(&[("big", "bug", 10, 10, true), ("small", "bug", 10, 10, true)]);
    let r = Router::new(reg, t);
    let p = r.pick("bug", None, None).unwrap();
    assert_eq!(p.id, "small");
    assert_eq!(p.route.label(), "mock-b/small");
    assert!(p.cost_per_pass < r.cost_per_pass_overall("big").unwrap());
    // max_rung 0 is the bottom rung; a budget below the cheap model's attempt cost leaves nothing.
    assert_eq!(r.pick("bug", Some(0), None).unwrap().id, "small");
    assert!(r.pick("bug", None, Some(1e-9)).is_none());
    assert_eq!(r.rungs("bug"), vec!["small", "big"]);
}

#[test]
fn pick_avoids_a_cheap_model_that_fails() {
    let reg = registry(&[("big", "mock-a", 3.0, 15.0), ("small", "mock-b", 0.5, 2.0)]);
    let t = table(&[("big", "bug", 10, 10, true), ("small", "bug", 10, 0, true)]);
    let r = Router::new(reg, t);
    assert_eq!(r.pick("bug", None, None).unwrap().id, "big");
    // The cheap model passing most of the time wins.
    let reg = registry(&[("big", "mock-a", 3.0, 15.0), ("small", "mock-b", 0.5, 2.0)]);
    let r = Router::new(reg, table(&[("big", "bug", 10, 10, true), ("small", "bug", 10, 9, true)]));
    assert_eq!(r.pick("bug", None, None).unwrap().id, "small");
    // A kind with no outcomes borrows the bug table; with nothing at all there is no pick.
    assert_eq!(r.pick("refactor", None, None).unwrap().id, "small");
    assert!(Router::new(Registry::default(), OutcomeTable::default()).pick("bug", None, None).is_none());
}

#[test]
fn new_model_enters_routing_only_after_calibration_beats_a_rung() {
    let reg = registry(&[("big", "mock-a", 3.0, 15.0), ("newbie", "mock-n", 2.0, 8.0)]);
    // Synced but never calibrated: not a candidate, however cheap.
    let r = Router::new(reg.clone(), table(&[("big", "bug", 10, 10, true)]));
    assert_eq!(r.pick("bug", None, None).unwrap().id, "big");
    assert!(!r.admitted("bug", "newbie"));
    // Calibrated but failing: still out.
    let r = Router::new(reg.clone(), table(&[("big", "bug", 10, 10, true), ("newbie", "bug", 6, 1, false)]));
    assert_eq!(r.pick("bug", None, None).unwrap().id, "big");
    assert!(!r.admitted("bug", "newbie"));
    // Too few calibration runs to trust: out.
    let r = Router::new(reg.clone(), table(&[("big", "bug", 10, 10, true), ("newbie", "bug", 2, 2, false)]));
    assert!(!r.admitted("bug", "newbie"));
    // Calibrated, passing and cheaper per verified pass: in, and picked.
    let r = Router::new(reg.clone(), table(&[("big", "bug", 10, 10, true), ("newbie", "bug", 6, 6, false)]));
    assert!(r.admitted("bug", "newbie"));
    assert_eq!(r.pick("bug", None, None).unwrap().id, "newbie");
    // Passing but pricier than the existing rung: it never beats it.
    let reg2 = registry(&[("cheap", "mock-a", 0.3, 1.0), ("newbie", "mock-n", 20.0, 80.0)]);
    let r = Router::new(reg2, table(&[("cheap", "bug", 10, 10, true), ("newbie", "bug", 6, 6, false)]));
    assert!(!r.admitted("bug", "newbie"));
    assert_eq!(r.pick("bug", None, None).unwrap().id, "cheap");
    // Per kind: beating the rung on "bug" does not admit it for "evolve" when it lost there.
    let r = Router::new(reg, table(&[("big", "bug", 10, 10, true), ("big", "evolve", 10, 10, true), ("newbie", "bug", 6, 6, false), ("newbie", "evolve", 6, 0, false)]));
    assert_eq!(r.pick("bug", None, None).unwrap().id, "newbie");
    assert_eq!(r.pick("evolve", None, None).unwrap().id, "big");
    assert_eq!(r.picked_kinds("newbie"), vec!["bug".to_string()]);
}

#[test]
fn table_merges_outcomes_and_project_ladders() {
    let home = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    let reg = registry(&[("big", "mock-a", 3.0, 15.0), ("small", "mock-b", 0.5, 2.0)]);
    for p in [true, true, false] {
        append_outcome(home.path(), &outcome("small", "bug", p, "calibration")).unwrap();
    }
    // A project ladder records by `provider/model` label; the registry maps it to the id.
    let k = Knowledge::open(data.path(), repo.path());
    k.note_model("bug", "mock-a/big", true, 12_000, 0.05);
    k.note_model("bug", "mock-a/big", true, 9_000, 0.04);
    k.note_model("bug", "mock-b/small", false, 5_000, 0.001);
    let t = OutcomeTable::load(home.path(), data.path(), &reg);
    let big = t.get("bug", "big").unwrap();
    assert_eq!((big.attempts, big.passes, big.established), (2, 2, true));
    let small = t.get("bug", "small").unwrap();
    assert_eq!((small.attempts, small.passes), (4, 2));
    assert!(small.established, "ladder evidence is real work");
    let r = Router::load(home.path(), data.path());
    assert!(r.registry.models.is_empty(), "no registry saved there");
    let (a, b) = Router::new(reg, t).bandit_prior("bug", "big");
    assert!(a > b);
    // Which rung a ladder of labels starts on, by global verified cost.
    let reg = registry(&[("big", "mock-a", 3.0, 15.0), ("small", "mock-b", 0.5, 2.0)]);
    let r = Router::new(reg, table(&[("big", "bug", 10, 10, true), ("small", "bug", 10, 10, true)]));
    let labels = vec!["mock-b/small".to_string(), "mock-a/big".to_string()];
    assert_eq!(r.start_rung(&labels, "bug"), Some(0));
    assert_eq!(r.start_rung(&["mock-z/unknown".to_string()], "bug"), None);
}
