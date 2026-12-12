//! Paired with-vs-without decisions (decide) and paired allocation (discover).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use throng_harness::decide::{self, evidence, gate, Candidate, Metric, MetricKind, Origin, Params, Spec};
use throng_harness::discover;

const SLUG: &str = "p";

fn setup(inc: &str, arm: &str) -> tempfile::TempDir {
    setup_with(inc, arm, "pass", true)
}

fn setup_with(inc: &str, arm: &str, utility: &str, with_cost: bool) -> tempfile::TempDir {
    let t = tempfile::tempdir().unwrap();
    std::fs::write(t.path().join("source.txt"), "measured\n").unwrap();
    let spec = Spec {
        objective: "pass more".into(),
        utility: utility.into(),
        incumbent: inc.into(),
        metrics: {
            let mut m = vec![Metric { name: "pass".into(), kind: MetricKind::Bernoulli }];
            if with_cost {
                m.push(Metric { name: "cost_usd".into(), kind: MetricKind::Continuous });
            }
            m
        },
        constraints: vec![],
        params: Params { mc_samples: 4000, ..Params::default() },
    };
    decide::init(t.path(), SLUG, &spec).unwrap();
    for a in [inc, arm] {
        let c = Candidate { arm: a.into(), description: a.into(), origin: Origin::Llm, tags: vec![format!("integrate:{a}")], added_at: 1 };
        decide::add_arm(t.path(), SLUG, &c).unwrap();
    }
    t
}

/// (task index, pass) rows.
fn put(root: &Path, arm: &str, rows: &[(usize, bool)]) {
    let rows = rows
        .iter()
        .map(|(i, p)| evidence::NewRow {
            arm: arm.into(),
            task: format!("t{i}"),
            kind: evidence::Kind::Measurement,
            metrics: BTreeMap::from([("pass".to_string(), *p as u8 as f64), ("latency_s".to_string(), 10.0), ("cost_usd".to_string(), 0.1)]),
            producer: "test".into(),
            file: PathBuf::from("source.txt"),
            command: "test".into(),
            commit: "abc".into(),
            rescore_command: None,
            ts: Some(1000),
        })
        .collect();
    evidence::append_all(root, SLUG, rows).unwrap();
}

fn stats(r: &decide::Record, arm: &str) -> decide::ArmStats {
    r.result.per_arm.iter().find(|a| a.arm == arm).unwrap().clone()
}

#[test]
fn the_egraph_case_is_not_adopted_on_unshared_easy_tasks() {
    let t = setup("without", "with");
    // Shared tasks 0..15: with passes 10, without 7 (with wins 3, without 0).
    let without: Vec<(usize, bool)> = (0..15).map(|i| (i, i < 7)).collect();
    let mut with: Vec<(usize, bool)> = (0..15).map(|i| (i, i < 7 || (7..10).contains(&i))).collect();
    // 10 with-only tasks, 9 passed: 19/25 overall.
    with.extend((15..25).map(|i| (i, i != 24)));
    put(t.path(), "without", &without);
    put(t.path(), "with", &with);
    let r = decide::run(t.path(), SLUG).unwrap();
    let s = stats(&r, "with");
    assert_eq!((s.lift_path.as_str(), s.n_paired, s.b, s.c), ("paired", 15, 3, 0));
    assert_eq!(s.paired_tasks.len(), 15);
    assert!((s.p_lift.unwrap() - 0.9375).abs() < 1e-6, "{:?}", s.p_lift);
    assert_ne!(r.result.action, "adopt");
    assert_eq!(r.engine_version, decide::ENGINE_VERSION);
    gate::replay(t.path(), SLUG, &r.id).unwrap();
}

#[test]
fn unpaired_mode_reproduces_the_unpaired_adoption() {
    let t = setup("without", "with");
    let without: Vec<(usize, bool)> = (0..15).map(|i| (i, i < 7)).collect();
    let mut with: Vec<(usize, bool)> = (0..15).map(|i| (i, i < 10)).collect();
    with.extend((15..25).map(|i| (i, i != 24)));
    put(t.path(), "without", &without);
    put(t.path(), "with", &with);
    let p = t.path().join(".throng/decide").join(SLUG).join("spec.toml");
    let text = std::fs::read_to_string(&p).unwrap();
    std::fs::write(&p, text.replace("[params]", "[params]\npairing = \"unpaired\"")).unwrap();
    let r = decide::run(t.path(), SLUG).unwrap();
    let s = stats(&r, "with");
    assert_eq!(s.lift_path, "unpaired");
    assert!(s.p_lift.unwrap() > 0.9);
}

#[test]
fn a_clear_paired_win_adopts() {
    let t = setup("A", "B");
    // 20 tasks: B wins 12, A wins 1, 7 ties.
    let a: Vec<(usize, bool)> = (0..20).map(|i| (i, (12..13).contains(&i) || (13..20).contains(&i))).collect();
    let b: Vec<(usize, bool)> = (0..20).map(|i| (i, i < 12 || (13..20).contains(&i))).collect();
    put(t.path(), "A", &a);
    put(t.path(), "B", &b);
    let r = decide::run(t.path(), SLUG).unwrap();
    let s = stats(&r, "B");
    assert_eq!((s.n_paired, s.b, s.c), (20, 12, 1));
    assert_eq!(r.result.action, "adopt", "{:?}", s);
    assert_eq!(r.result.arm, "B");
    gate::check(t.path(), SLUG, &r.id, "integrate:B").unwrap();
}

#[test]
fn ties_only_give_half() {
    let t = setup("A", "B");
    let rows: Vec<(usize, bool)> = (0..25).map(|i| (i, i % 2 == 0)).collect();
    put(t.path(), "A", &rows);
    put(t.path(), "B", &rows);
    let r = decide::run(t.path(), SLUG).unwrap();
    assert_eq!(stats(&r, "B").p_lift, Some(0.5));
    assert_ne!(r.result.action, "adopt");
}

#[test]
fn min_trials_counts_paired_tasks() {
    let t = setup("A", "B");
    let a: Vec<(usize, bool)> = (0..30).map(|i| (i, false)).collect();
    // B passes everything but shares only 10 tasks with A.
    let b: Vec<(usize, bool)> = (20..50).map(|i| (i, true)).collect();
    put(t.path(), "A", &a);
    put(t.path(), "B", &b);
    let r = decide::run(t.path(), SLUG).unwrap();
    assert_eq!(stats(&r, "B").n_paired, 10);
    assert_ne!(r.result.action, "adopt");
}

#[test]
fn an_old_engine_record_is_reported_as_an_engine_change() {
    let t = setup("A", "B");
    let rows: Vec<(usize, bool)> = (0..25).map(|i| (i, i % 2 == 0)).collect();
    put(t.path(), "A", &rows);
    put(t.path(), "B", &rows);
    let r = decide::run(t.path(), SLUG).unwrap();
    let p = decide::dir(t.path(), SLUG).unwrap().join("decisions").join(format!("{}.json", r.id));
    let mut v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
    v["engine_version"] = "decide-1".into();
    v["id"] = decide::record_id(&v).into();
    let id = v["id"].as_str().unwrap().to_string();
    std::fs::write(decide::dir(t.path(), SLUG).unwrap().join("decisions").join(format!("{id}.json")), serde_json::to_string(&v).unwrap()).unwrap();
    let err = gate::replay(t.path(), SLUG, &id).unwrap_err();
    assert!(format!("{err:#}").contains("record was made by engine decide-1"), "{err:#}");
}

#[test]
fn discover_proposes_the_incumbents_missing_tasks_first_and_pairs_new_ones() {
    let t = setup("without", "with");
    std::fs::create_dir_all(t.path().join("runs")).unwrap();
    put(t.path(), "without", &(0..25).map(|i| (i, i < 12)).collect::<Vec<_>>());
    put(t.path(), "with", &(0..5).map(|i| (i, true)).collect::<Vec<_>>());
    discover::init(t.path(), "o", &[], Some(&t.path().join("runs"))).unwrap();
    let r = discover::next(t.path(), Some(20.0), Some(100.0)).unwrap();
    let m = r.result.considered.iter().find(|a| a.kind == "measure" && a.arm.as_deref() == Some("with")).expect("measure with");
    let pair = m.pair.as_ref().unwrap();
    assert_eq!(pair.with_arm, "without");
    // The incumbent has t5.. that "with" lacks: those come first, in order.
    assert_eq!(pair.tasks.first().map(String::as_str), Some("t10"));
    assert!(pair.tasks.iter().all(|x| !(0..5).any(|i| *x == format!("t{i}"))));
    assert_eq!(pair.tasks.len() as u64 + pair.new_tasks, m.n);
    assert_eq!(discover::replay(t.path(), &r.id).unwrap().id, r.id);
}

#[test]
fn discover_new_tasks_come_with_the_other_arms_matching_action() {
    let t = setup("without", "with");
    std::fs::create_dir_all(t.path().join("runs")).unwrap();
    // Same 25 tasks measured by both: only new tasks remain, so both arms must run them.
    put(t.path(), "without", &(0..25).map(|i| (i, i < 12)).collect::<Vec<_>>());
    put(t.path(), "with", &(0..25).map(|i| (i, i < 14)).collect::<Vec<_>>());
    discover::init(t.path(), "o", &[], Some(&t.path().join("runs"))).unwrap();
    let r = discover::next(t.path(), Some(20.0), Some(100.0)).unwrap();
    let ms: Vec<_> = r.result.actions.iter().filter(|a| a.kind == "measure").collect();
    if let Some(w) = ms.iter().find(|a| a.arm.as_deref() == Some("with") && a.pair.as_ref().is_some_and(|p| p.new_tasks > 0)) {
        let k = w.pair.as_ref().unwrap().new_tasks;
        assert!(ms.iter().any(|a| a.arm.as_deref() == Some("without") && a.pair.as_ref().is_some_and(|p| p.new_tasks == k && p.with_arm == "with")), "{ms:?}");
    }
}

#[test]
fn a_continuous_cost_metric_does_not_change_the_bernoulli_p_lift() {
    let t = setup_with("without", "with", "pass", true);
    let without: Vec<(usize, bool)> = (0..15).map(|i| (i, i < 7)).collect();
    let with: Vec<(usize, bool)> = (0..15).map(|i| (i, i < 10)).collect();
    put(t.path(), "without", &without);
    put(t.path(), "with", &with);
    let r = decide::run(t.path(), SLUG).unwrap();
    let s = stats(&r, "with");
    assert_eq!((s.b, s.c, s.n_paired), (3, 0, 15));
    assert!((s.p_lift.unwrap() - 0.9375).abs() < 1e-6, "{:?}", s.p_lift);
}

#[test]
fn a_clear_paired_win_adopts_with_a_cost_metric_present() {
    let t = setup_with("A", "B", "pass", true);
    let a: Vec<(usize, bool)> = (0..20).map(|i| (i, i >= 12)).collect();
    let b: Vec<(usize, bool)> = (0..20).map(|i| (i, i < 12 || i >= 13)).collect();
    put(t.path(), "A", &a);
    put(t.path(), "B", &b);
    let r = decide::run(t.path(), SLUG).unwrap();
    assert_eq!((stats(&r, "B").b, stats(&r, "B").c), (12, 1));
    assert_eq!(r.result.action, "adopt");
}

#[test]
fn a_continuous_utility_with_only_positive_differences_is_below_one() {
    let t = setup_with("A", "B", "pass - cost_usd", true);
    // Same cost; B passes on 5 tasks where A fails, so every difference is +1 or 0.
    let a: Vec<(usize, bool)> = (0..5).map(|i| (i, false)).collect();
    let b: Vec<(usize, bool)> = (0..5).map(|i| (i, true)).collect();
    put(t.path(), "A", &a);
    put(t.path(), "B", &b);
    let r = decide::run(t.path(), SLUG).unwrap();
    let s = stats(&r, "B");
    assert_eq!((s.b, s.c, s.n_paired), (5, 0, 5));
    assert!(s.p_lift.unwrap() < 1.0, "{:?}", s.p_lift);
}
