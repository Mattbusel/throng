//! `throng decide compose` and `novel` (fake model, no network).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use throng_harness::decide::search::{self, NovelOpts, NovelOutcome};
use throng_harness::decide::{self, evidence, gate, Candidate, Metric, MetricKind, Origin, Params, Spec};
use throng_harness::eval::ModelRef;
use throng_harness::llm::sched::LlmScheduler;
use throng_harness::llm::{ChatRequest, ChatResponse, Delta, Provider, ProviderError, Usage};

const SLUG: &str = "s";

struct Fake(String);

#[async_trait::async_trait]
impl Provider for Fake {
    fn id(&self) -> &str {
        "fake"
    }
    fn kind(&self) -> &str {
        "fake"
    }
    fn price(&self, _m: &str) -> Option<(f64, f64)> {
        None
    }
    async fn chat(&self, _r: &ChatRequest, _d: Delta<'_>) -> Result<ChatResponse, ProviderError> {
        Ok(ChatResponse { text: self.0.clone(), usage: Usage::default(), ..Default::default() })
    }
}

fn project(arms: &[(&str, &str, &[&str], usize)]) -> tempfile::TempDir {
    let t = tempfile::tempdir().unwrap();
    let spec = Spec {
        objective: "solve more tasks".into(),
        utility: "pass".into(),
        incumbent: "single".into(),
        metrics: vec![Metric { name: "pass".into(), kind: MetricKind::Bernoulli }],
        constraints: vec![],
        params: Params { mc_samples: 4000, ..Params::default() },
    };
    decide::init(t.path(), SLUG, &spec).unwrap();
    std::fs::write(t.path().join("source.txt"), "m\n").unwrap();
    for (arm, desc, tags, passed) in arms {
        let c = Candidate { arm: arm.to_string(), description: desc.to_string(), origin: Origin::Human, tags: tags.iter().map(|s| s.to_string()).collect(), added_at: 1 };
        if *arm != "single" || !decide::candidates(t.path(), SLUG).unwrap().iter().any(|x| x.arm == "single") {
            decide::add_arm(t.path(), SLUG, &c).unwrap();
        }
        let rows = (0..100)
            .map(|i| evidence::NewRow {
                arm: arm.to_string(),
                task: format!("t{i}"),
                kind: evidence::Kind::Measurement,
                metrics: BTreeMap::from([("pass".to_string(), (i < *passed) as u8 as f64)]),
                producer: "test".into(),
                file: PathBuf::from("source.txt"),
                command: "test".into(),
                commit: "c".into(),
                rescore_command: None,
                ts: Some(1),
            })
            .collect();
        evidence::append_all(t.path(), SLUG, rows).unwrap();
    }
    decide::run(t.path(), SLUG).unwrap();
    t
}

fn names(root: &Path) -> Vec<String> {
    decide::candidates(root, SLUG).unwrap().into_iter().map(|c| c.arm).collect()
}

#[test]
fn composes_a_stage_with_a_generator_only_when_both_lift() {
    let t = project(&[
        ("single", "one sample", &[], 50),
        ("refute:3", "refuter", &["composable:stage"], 70),
        ("sc:5", "vote", &["composable:generator"], 70),
    ]);
    let r = search::compose(t.path(), SLUG, None).unwrap();
    assert_eq!(r.composed.len(), 1, "{r:?}");
    assert_eq!(r.composed[0].arm, "then:refute:3+sc:5");
    let c = decide::candidates(t.path(), SLUG).unwrap().pop().unwrap();
    assert_eq!(c.origin, Origin::Throng);
    assert_eq!(c.tags, vec!["parent:refute:3", "parent:sc:5"]);
    assert!(c.description.contains("refute:3") && c.description.contains("sc:5") && c.description.contains("then:<stage>+<generator>"));
    // The composed arm is a real eval arm.
    assert_eq!(throng_harness::eval::arm(&c.arm).unwrap().name(), "then:refute:3+sc:5");
    // Again: nothing new.
    assert!(search::compose(t.path(), SLUG, None).unwrap().composed.is_empty());

    // One parent below P(lift) 0.5: no composition.
    let t = project(&[
        ("single", "one sample", &[], 50),
        ("refute:3", "refuter", &["composable:stage"], 70),
        ("sc:5", "vote", &["composable:generator"], 40),
    ]);
    assert!(search::compose(t.path(), SLUG, None).unwrap().composed.is_empty());
    assert_eq!(names(t.path()).len(), 3);
}

#[test]
fn never_composes_with_a_rejected_arm() {
    // refute:3 lifts over the incumbent but is rejected: bon:4 is far better.
    let t = project(&[
        ("single", "one sample", &[], 10),
        ("refute:3", "refuter", &["composable:stage"], 30),
        ("sc:5", "vote", &["composable:generator"], 95),
    ]);
    let rec = decide::records(t.path(), SLUG).unwrap().pop().unwrap();
    assert!(rec.result.rejected.contains(&"refute:3".to_string()), "{:?}", rec.result.rejected);
    assert!(rec.result.per_arm.iter().find(|a| a.arm == "refute:3").unwrap().p_lift.unwrap() >= 0.5);
    assert!(search::compose(t.path(), SLUG, None).unwrap().composed.is_empty());
}

#[test]
fn composes_two_features_into_a_goal_file() {
    let t = project(&[
        ("single", "one sample", &[], 50),
        ("int-a", "integration a", &["composable:feature", "feature:alpha"], 70),
        ("int-b", "integration b", &["composable:feature", "feature:beta"], 70),
    ]);
    let out = t.path().join("goals");
    let r = search::compose(t.path(), SLUG, Some(&out)).unwrap();
    assert_eq!(r.composed.len(), 1);
    let goal = std::fs::read_to_string(r.composed[0].goal.as_ref().unwrap()).unwrap();
    assert!(goal.contains("alpha, beta") && goal.contains("throng eval"));
    assert!(names(t.path()).contains(&"compose:int-a+int-b".to_string()));
}

const FAMILY: &[&str] = &["family:vote"];

fn model(reply: &str) -> (LlmScheduler, ModelRef) {
    let s = LlmScheduler::new();
    s.add_lane("fake", Arc::new(Fake(reply.into())), 1, None);
    (s, ModelRef { label: "fake/m".into(), lane: "fake".into(), model: "m".into(), num_ctx: None })
}

#[tokio::test]
async fn novel_does_not_trigger_while_an_arm_has_a_chance() {
    let t = project(&[("single", "one sample", &[], 50), ("v1", "majority vote of five samples", FAMILY, 20), ("v2", "majority vote of nine samples", FAMILY, 52)]);
    assert!(search::novel_trigger(t.path(), SLUG).unwrap().is_none());
    let (s, m) = model("[]");
    let o = search::novel(t.path(), SLUG, &s, &m, &NovelOpts { k: 3, out: None }).await.unwrap();
    assert!(matches!(o, NovelOutcome::NotTriggered));
}

#[tokio::test]
async fn novel_rejects_near_duplicates_and_records_the_rest() {
    let t = project(&[("single", "one sample", &[], 80), ("v1", "majority vote of five samples", FAMILY, 20), ("v2", "majority vote of nine samples", FAMILY, 25)]);
    assert!(search::novel_trigger(t.path(), SLUG).unwrap().is_some());
    let before = decide::run(t.path(), SLUG).unwrap();
    let reply = r#"Here you go:
[
 {"name":"Vote again","description":"majority vote of five samples","mechanism":"majority vote of five samples","test":"throng eval","why":"more"},
 {"name":"Symbolic prover","description":"translate each task into a formal statement and search for a machine checked proof","mechanism":"a proof assistant kernel accepts or refuses candidate proofs, so the verification signal is exact","test":"fraction of tasks with a kernel checked proof via throng eval","why":"voting cannot fix systematically wrong reasoning, a kernel signal can"},
 {"name":"Planner solver pair","description":"a planner decomposes the task into lemmas that separate workers solve independently, a merger assembles them","mechanism":"division of labor by lemma with independent workers","test":"pass rate under equal call budget","why":"errors stay local to one lemma"}
]"#;
    let (s, m) = model(reply);
    let out = t.path().join("goals-out");
    let o = search::novel(t.path(), SLUG, &s, &m, &NovelOpts { k: 3, out: Some(out.clone()) }).await.unwrap();
    let NovelOutcome::Proposed { accepted, rejected, .. } = o else { panic!("not triggered") };
    assert_eq!(accepted.len(), 2);
    assert_eq!(rejected.len(), 1);
    assert_eq!(rejected[0].name, "Vote again");
    assert_eq!(rejected[0].nearest, "v1");
    assert!(rejected[0].jaccard >= 0.35);
    for (_, p) in &accepted {
        assert!(p.starts_with(&out) && p.is_file());
    }
    let ledger = std::fs::read_to_string(decide::dir(t.path(), SLUG).unwrap().join("novel.jsonl")).unwrap();
    assert!(ledger.contains("\"status\":\"rejected\"") && ledger.contains("\"nearest\":\"v1\""));
    // Hypothesis rows change no statistic and add no arm.
    let after = decide::run(t.path(), SLUG).unwrap();
    assert_eq!(after.result.hypothesis_rows, 2);
    assert_eq!(after.result.per_arm, before.result.per_arm);
    assert_eq!(names(t.path()).len(), 3);
    // Old and new records replay.
    gate::replay(t.path(), SLUG, &before.id).unwrap();
    gate::replay(t.path(), SLUG, &after.id).unwrap();
    // Asking again does not re-accept the same proposals.
    let (s, m) = model(reply);
    let NovelOutcome::Proposed { accepted, .. } = search::novel(t.path(), SLUG, &s, &m, &NovelOpts { k: 3, out: Some(out) }).await.unwrap() else { panic!() };
    assert!(accepted.is_empty());
}

#[test]
fn jaccard_is_token_set_overlap() {
    assert!((search::jaccard("a b c", "b c d") - 0.5).abs() < 1e-9);
    assert_eq!(search::jaccard("", ""), 0.0);
}
