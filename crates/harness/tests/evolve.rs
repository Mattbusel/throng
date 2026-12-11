//! `throng evolve` end to end: a scripted model proposes SEARCH/REPLACE
//! edits to a tiny program whose score is a number it prints, and the
//! evaluator runs through the engine.

use parking_lot::Mutex;
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use throng_engine::{Engine, EngineConfig};
use throng_harness::evolve::{self, ledger, EvolveConfig, Limits};
use throng_harness::llm::sched::LlmScheduler;
use throng_harness::llm::{register_provider, ChatRequest, ChatResponse, Delta, Provider, ProviderConfig, ProviderError, Usage};

type Behave = Box<dyn Fn(&str, u64, u64) -> String + Send + Sync>;

/// A provider whose reply is a function of (model, call number, the parent's `value`).
struct Evo {
    kind: String,
    n: AtomicU64,
    reqs: Mutex<Vec<ChatRequest>>,
    behave: Behave,
}

#[async_trait::async_trait]
impl Provider for Evo {
    fn id(&self) -> &str {
        &self.kind
    }
    fn kind(&self) -> &str {
        &self.kind
    }
    fn price(&self, _m: &str) -> Option<(f64, f64)> {
        None
    }
    async fn chat(&self, req: &ChatRequest, _d: Delta<'_>) -> Result<ChatResponse, ProviderError> {
        self.reqs.lock().push(req.clone());
        let n = self.n.fetch_add(1, Ordering::SeqCst);
        let user = &req.messages.last().unwrap().content;
        let at = user.find("# Parent:").unwrap_or(0);
        let rest = &user[at..];
        let v = rest.find("value = ").map(|i| rest[i + 8..].chars().take_while(|c| c.is_ascii_digit()).collect::<String>().parse().unwrap_or(0)).unwrap_or(0);
        let text = (self.behave)(&req.model, n, v);
        Ok(ChatResponse { text, usage: Usage { input_tokens: 100, output_tokens: 50, ..Default::default() }, stop: "end_turn".into(), ..Default::default() })
    }
}

fn provider(kind: &str, behave: Behave) -> Arc<Evo> {
    let p = Arc::new(Evo { kind: kind.into(), n: AtomicU64::new(0), reqs: Mutex::new(vec![]), behave });
    register_provider(kind, p.clone());
    p
}

fn edit(from: u64, to: u64) -> String {
    format!("<<<<<<< SEARCH\nvalue = {from}\n=======\nvalue = {to}\n>>>>>>> REPLACE")
}

fn full(v: u64) -> String {
    format!("FILE: cand.py\n```\nvalue = {v}\n```")
}

const EVAL: &str = r#"import json, re, sys
src = open("cand.py").read()
m = re.search(r"value = (-?\d+)", src)
if not m:
    print(json.dumps({"score": 0, "valid": False, "feedback": "no value line"}))
    sys.exit(0)
v = int(m.group(1))
if v == 666:
    raise ValueError("boom")
print("noise before the result")
print(json.dumps({"score": v, "valid": True, "metrics": {"v": v}, "feedback": "value is %d" % v}))
"#;

fn repo() -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("cand.py"), "value = 1\n").unwrap();
    std::fs::write(d.path().join("eval.py"), EVAL).unwrap();
    d
}

fn engine() -> (Engine, tempfile::TempDir) {
    let data = tempfile::tempdir().unwrap();
    (Engine::new(EngineConfig::default_in(data.path().to_path_buf())), data)
}

fn cfg(models: &[(&str, &str)], max_samples: u64) -> EvolveConfig {
    let pcs = models
        .iter()
        .map(|(k, m)| ProviderConfig { kind: k.to_string(), base_url: None, api_key: None, model: m.to_string(), concurrency: None, rpm: None, price_in: None, price_out: None })
        .collect();
    let mut c = EvolveConfig::new("python eval.py", vec!["cand.py".into()], pcs);
    c.problem = "Maximize the number on the value line.".into();
    c.parallel = 1;
    c.max_samples = Some(max_samples);
    c.rng_seed = Some(7);
    c.eval_timeout_secs = 60;
    c
}

fn lines(repo: &Path, run: &str) -> Vec<ledger::Line> {
    ledger::read(&ledger::run_dir(repo, run))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn improves_over_generations_and_keeps_best() {
    let kind = "mock-evo-improve";
    let p = provider(kind, Box::new(|_m, n, v| edit(v, v + 1 + n)));
    let r = repo();
    let (eng, _d) = engine();
    let sum = evolve::run_new(r.path(), cfg(&[(kind, "up")], 8), Some("a"), eng, Arc::new(LlmScheduler::new()), None).await.unwrap();
    assert_eq!(sum.samples, 8);
    assert_eq!(sum.stopped, "max-samples");
    let l = lines(r.path(), "a");
    assert_eq!(l.len(), 9, "seed + 8 children");
    assert_eq!(l[0].status, "seed");
    assert_eq!(l[0].score, Some(1.0));
    let best = sum.best_score.unwrap();
    assert!(best > 8.0, "best {best}");
    assert!(sum.samples_to_best.unwrap() >= 1);
    // The global best improved over the seed, and best/ holds its files.
    let text = std::fs::read_to_string(ledger::run_dir(r.path(), "a").join("best").join("cand.py")).unwrap();
    assert_eq!(text.trim(), format!("value = {}", best as u64));
    // Every valid child carries its cell and the parent's feedback reached the prompt.
    assert!(l.iter().filter(|x| x.valid).all(|x| x.cell.is_some()));
    let reqs = p.reqs.lock();
    assert!(reqs.iter().skip(1).any(|q| q.messages.last().unwrap().content.contains("value is")));
    // The shared prefix (system + problem) is byte-identical in every call; per-child text is last.
    assert!(reqs.iter().all(|q| q.messages[0].content == reqs[0].messages[0].content && q.messages[1].content == reqs[0].messages[1].content));
    assert!(reqs[0].messages[1].cache);
    assert_ne!(reqs[1].messages[2].content, reqs[2].messages[2].content);
    // Status reads the same numbers back.
    let st = evolve::status_of(r.path(), "a").unwrap();
    assert_eq!(st.best_score, sum.best_score);
    assert_eq!(st.models[0].children, 8);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn duplicates_are_not_reevaluated_and_cache_hits_are_counted() {
    let kind = "mock-evo-dup";
    // Every child is the same program (with different whitespace and comments).
    provider(kind, Box::new(|_m, n, _v| format!("FILE: cand.py\n```\nvalue = 2   # try {n}\n```")));
    let r = repo();
    let (eng, _d) = engine();
    let sched = Arc::new(LlmScheduler::new());
    let sum = evolve::run_new(r.path(), cfg(&[(kind, "m")], 5), Some("a"), eng.clone(), sched.clone(), None).await.unwrap();
    assert_eq!(sum.duplicates, 4, "{:?}", lines(r.path(), "a").iter().map(|l| l.status.clone()).collect::<Vec<_>>());
    assert_eq!(sum.valid, 1);
    // Evaluator ran for the seed and for the one new program only.
    assert_eq!(eng.stats().commands, 2);
    // A second run over the same seed and evaluator answers from the cache.
    let before = eng.stats().commands;
    let sum2 = evolve::run_new(r.path(), cfg(&[(kind, "m")], 0), Some("b"), eng.clone(), sched, None).await.unwrap();
    assert_eq!(eng.stats().commands, before, "seed must not be evaluated again");
    assert_eq!(sum2.cache_hits, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn malformed_edits_are_rejected_without_evaluation() {
    let kind = "mock-evo-bad";
    provider(
        kind,
        Box::new(|_m, n, _v| match n % 3 {
            0 => "I think we should make the number bigger.".to_string(),
            1 => "<<<<<<< SEARCH\nthis text is not in the file\n=======\nvalue = 9\n>>>>>>> REPLACE".to_string(),
            _ => "<<<<<<< SEARCH\nvalue = 1\n=======\nvalue = 9".to_string(),
        }),
    );
    let r = repo();
    let (eng, _d) = engine();
    let sum = evolve::run_new(r.path(), cfg(&[(kind, "m")], 6), Some("a"), eng.clone(), Arc::new(LlmScheduler::new()), None).await.unwrap();
    assert_eq!(sum.malformed, 6);
    assert_eq!(sum.valid, 0);
    assert_eq!(eng.stats().commands, 1, "only the seed was evaluated");
    let l = lines(r.path(), "a");
    assert!(l.iter().skip(1).all(|x| x.status == "malformed" && !x.feedback.is_empty() && x.score.is_none()));
    assert_eq!(sum.best_score, Some(1.0));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn invalid_evaluator_output_marks_child_invalid_with_feedback() {
    let kind = "mock-evo-invalid";
    provider(kind, Box::new(|_m, _n, _v| full(666)));
    let r = repo();
    let (eng, _d) = engine();
    let sum = evolve::run_new(r.path(), cfg(&[(kind, "m")], 1), Some("a"), eng, Arc::new(LlmScheduler::new()), None).await.unwrap();
    assert_eq!(sum.invalid, 1);
    let l = lines(r.path(), "a");
    assert_eq!(l[1].status, "invalid");
    assert!(!l[1].valid);
    assert!(l[1].feedback.contains("boom"), "feedback: {}", l[1].feedback);
    assert_eq!(sum.best_score, Some(1.0));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn invalid_seed_is_an_error() {
    let kind = "mock-evo-seed";
    provider(kind, Box::new(|_m, _n, _v| String::new()));
    let r = repo();
    std::fs::write(r.path().join("cand.py"), "nothing\n").unwrap();
    let (eng, _d) = engine();
    let e = evolve::run_new(r.path(), cfg(&[(kind, "m")], 1), Some("a"), eng, Arc::new(LlmScheduler::new()), None).await.unwrap_err();
    assert!(format!("{e:#}").contains("seed"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bandit_shifts_to_the_improving_model() {
    let kind = "mock-evo-bandit";
    provider(kind, Box::new(|m, n, v| if m == "good" { edit(v, v + 1 + n) } else { "no idea".to_string() }));
    let r = repo();
    let (eng, _d) = engine();
    let mut c = cfg(&[(kind, "bad"), (kind, "good")], 30);
    c.parallel = 2;
    let sum = evolve::run_new(r.path(), c, Some("a"), eng, Arc::new(LlmScheduler::new()), None).await.unwrap();
    let row = |m: &str| sum.models.iter().find(|x| x.model.ends_with(m)).cloned().unwrap();
    let (good, bad) = (row("good"), row("bad"));
    assert_eq!(good.children + bad.children, 30);
    assert!(good.children >= 20, "good {} bad {}", good.children, bad.children);
    assert!(good.improvements >= 15 && bad.improvements == 0);
    assert!(good.valid_rate > 0.5 && bad.valid_rate == 0.0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resume_continues_the_ledger_without_repeating_samples() {
    let kind = "mock-evo-resume";
    provider(kind, Box::new(|_m, n, v| edit(v, v + 1 + n)));
    let r = repo();
    let (eng, _d) = engine();
    let sched = Arc::new(LlmScheduler::new());
    let first = evolve::run_new(r.path(), cfg(&[(kind, "m")], 3), Some("a"), eng.clone(), sched.clone(), None).await.unwrap();
    assert_eq!(first.samples, 3);
    let before = lines(r.path(), "a");
    let second = evolve::run_resume(r.path(), "a", Limits { max_samples: Some(7), ..Default::default() }, eng.clone(), sched.clone(), None).await.unwrap();
    assert_eq!(second.samples, 7);
    let after = lines(r.path(), "a");
    assert_eq!(after.len(), 8);
    assert_eq!(before.iter().map(|l| l.id).collect::<Vec<_>>(), after.iter().take(4).map(|l| l.id).collect::<Vec<_>>());
    let mut ids: Vec<u64> = after.iter().map(|l| l.id).collect();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), 8, "ids are unique");
    let mut norms: Vec<&String> = after.iter().filter_map(|l| l.norm.as_ref()).collect();
    let n = norms.len();
    norms.sort();
    norms.dedup();
    assert_eq!(norms.len(), n, "no program evaluated twice");
    // Already at the limit: nothing more happens.
    let third = evolve::run_resume(r.path(), "a", Limits::default(), eng, sched, None).await.unwrap();
    assert_eq!(third.samples, 7);
    assert_eq!(lines(r.path(), "a").len(), 8);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn min_direction_and_generations_limit() {
    let kind = "mock-evo-min";
    provider(kind, Box::new(|_m, _n, v| if v > 1 { edit(v, v - 1) } else { edit(v, 0) }));
    let r = repo();
    std::fs::write(r.path().join("cand.py"), "value = 5\n").unwrap();
    let (eng, _d) = engine();
    let mut c = cfg(&[(kind, "m")], 100);
    c.direction = throng_harness::evolve::archive::Direction::Min;
    c.max_samples = None;
    c.generations = Some(3);
    c.parallel = 1;
    let sum = evolve::run_new(r.path(), c, Some("a"), eng, Arc::new(LlmScheduler::new()), None).await.unwrap();
    assert_eq!(sum.stopped, "generations");
    assert_eq!(sum.samples, 3);
    assert!(sum.best_score.unwrap() < 5.0);
}

#[test]
fn toml_table_is_read() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("throng.toml"), "[evolve]\nevaluator = \"python eval.py\"\nseeds = [\"cand.py\"]\ndirection = \"min\"\n").unwrap();
    let t = evolve::read_toml(d.path()).unwrap();
    assert_eq!(t.evaluator.as_deref(), Some("python eval.py"));
    assert_eq!(t.seeds, vec!["cand.py".to_string()]);
    assert_eq!(t.direction.as_deref(), Some("min"));
    let _: HashMap<u8, u8> = HashMap::new();
}
