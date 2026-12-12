//! `throng decide` and the execution gate.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use throng_harness::decide::{self, evidence, gate, Candidate, Metric, MetricKind, Origin, Params, Record, Spec};

const SLUG: &str = "t";

fn spec(metrics: &[(&str, MetricKind)], constraints: &[&str]) -> Spec {
    Spec {
        objective: "pass more tasks".into(),
        utility: "pass".into(),
        incumbent: "A".into(),
        metrics: metrics.iter().map(|(n, k)| Metric { name: n.to_string(), kind: *k }).collect(),
        constraints: constraints.iter().map(|c| c.to_string()).collect(),
        params: Params { mc_samples: 4000, ..Params::default() },
    }
}

/// A decision with incumbent A, candidate B and a source file.
fn project(spec: &Spec) -> tempfile::TempDir {
    let t = tempfile::tempdir().unwrap();
    decide::init(t.path(), SLUG, spec).unwrap();
    for arm in ["A", "B"] {
        add(t.path(), arm);
    }
    std::fs::write(t.path().join("source.txt"), "measured\n").unwrap();
    t
}

fn simple() -> tempfile::TempDir {
    project(&spec(&[("pass", MetricKind::Bernoulli)], &[]))
}

fn add(root: &Path, arm: &str) {
    let c = Candidate { arm: arm.into(), description: format!("arm {arm}"), origin: Origin::Llm, tags: vec![format!("integrate:{arm}")], added_at: 1 };
    decide::add_arm(root, SLUG, &c).unwrap();
}

fn new_row(arm: &str, i: usize, kind: evidence::Kind, metrics: &[(&str, f64)]) -> evidence::NewRow {
    evidence::NewRow {
        arm: arm.into(),
        task: format!("task-{i}"),
        kind,
        metrics: metrics.iter().map(|(n, v)| (n.to_string(), *v)).collect(),
        producer: "test".into(),
        file: PathBuf::from("source.txt"),
        command: "test".into(),
        commit: "abc".into(),
        rescore_command: None,
        ts: Some(1000),
    }
}

fn measure(root: &Path, arm: &str, passed: usize, total: usize, extra: &[(&str, f64)]) {
    let rows = (0..total)
        .map(|i| {
            let mut m = vec![("pass", (i < passed) as u8 as f64)];
            m.extend_from_slice(extra);
            new_row(arm, i, evidence::Kind::Measurement, &m)
        })
        .collect();
    evidence::append_all(root, SLUG, rows).unwrap();
}

fn winner() -> (tempfile::TempDir, Record) {
    let t = simple();
    measure(t.path(), "A", 50, 100, &[]);
    measure(t.path(), "B", 90, 100, &[]);
    let r = decide::run(t.path(), SLUG).unwrap();
    (t, r)
}

fn gate_fails(root: &Path, id: &str, tag: &str) -> &'static str {
    gate::check(root, SLUG, id, tag).expect_err("the gate must fail").check
}

fn record_path(root: &Path, id: &str) -> PathBuf {
    decide::dir(root, SLUG).unwrap().join("decisions").join(format!("{id}.json"))
}

#[test]
fn a_fresh_record_replays_and_the_gate_authorizes_its_tag() {
    let (t, r) = winner();
    assert_eq!(gate::replay(t.path(), SLUG, &r.id).unwrap().id, r.id);
    let ok = gate::check(t.path(), SLUG, &r.id, "integrate:B").unwrap();
    assert_eq!((ok.action.as_str(), ok.arm.as_str()), ("adopt", "B"));
}

#[test]
fn a_clear_winner_is_adopted_and_the_loser_rejected() {
    let (_t, r) = winner();
    assert_eq!((r.result.action.as_str(), r.result.arm.as_str()), ("adopt", "B"));
    assert_eq!(r.result.authorized_tags, ["integrate:B", "reject:A"]);
    assert_eq!(r.result.revokes, ["integrate:A"]);
}

#[test]
fn gate_rejects_unknown_ids_unauthorized_tags_and_edited_records() {
    let (t, r) = winner();
    assert_eq!(gate_fails(t.path(), "d-0000000000000000", "integrate:B"), "record");
    assert_eq!(gate_fails(t.path(), "../../x", "integrate:B"), "record");
    assert_eq!(gate_fails(t.path(), &r.id, "release:0.5"), "tag");
    let p = record_path(t.path(), &r.id);
    let mut v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
    v["result"]["arm"] = "A".into();
    std::fs::write(&p, v.to_string()).unwrap();
    assert_eq!(gate_fails(t.path(), &r.id, "integrate:B"), "record");
}

#[test]
fn a_forged_record_with_a_matching_hash_does_not_replay() {
    let (t, r) = winner();
    let mut v = serde_json::to_value(&r).unwrap();
    v["result"]["authorized_tags"] = serde_json::json!(["release:0.5"]);
    let id = decide::record_id(&v);
    v["id"] = id.clone().into();
    std::fs::write(record_path(t.path(), &id), v.to_string()).unwrap();
    assert_eq!(gate_fails(t.path(), &id, "release:0.5"), "replay");
}

#[test]
fn gate_rejects_edited_and_removed_evidence() {
    let (t, r) = winner();
    let p = decide::dir(t.path(), SLUG).unwrap().join("evidence.jsonl");
    let lines: Vec<String> = std::fs::read_to_string(&p).unwrap().lines().map(String::from).collect();
    let mut edited = lines.clone();
    edited[4] = edited[4].replace("\"pass\":1.0", "\"pass\":0.0");
    assert_ne!(edited[4], lines[4]);
    std::fs::write(&p, edited.join("\n") + "\n").unwrap();
    assert_eq!(gate_fails(t.path(), &r.id, "integrate:B"), "evidence");
    let err = decide::run(t.path(), SLUG).unwrap_err().to_string();
    assert!(err.contains("seq 6"), "{err}");

    // The last line has no successor: the recorded head catches it.
    let mut last = lines.clone();
    *last.last_mut().unwrap() = last.last().unwrap().replace("task-99", "task-xx");
    std::fs::write(&p, last.join("\n") + "\n").unwrap();
    assert_eq!(gate_fails(t.path(), &r.id, "integrate:B"), "evidence");

    std::fs::write(&p, lines[..150].join("\n") + "\n").unwrap();
    assert_eq!(gate_fails(t.path(), &r.id, "integrate:B"), "evidence");

    std::fs::write(&p, lines.join("\n") + "\n").unwrap();
    gate::check(t.path(), SLUG, &r.id, "integrate:B").unwrap();
}

#[test]
fn a_later_reject_revokes_the_tag() {
    let (t, r) = winner();
    measure(t.path(), "B", 0, 400, &[]);
    let later = decide::run(t.path(), SLUG).unwrap();
    assert!(later.result.revokes.contains(&"integrate:B".to_string()), "{:?}", later.result);
    assert_eq!(gate_fails(t.path(), &r.id, "integrate:B"), "revoked");
    // The old record still replays from its own prefix.
    gate::replay(t.path(), SLUG, &r.id).unwrap();
}

#[test]
fn close_arms_get_a_batch_of_experiments() {
    let t = simple();
    measure(t.path(), "A", 50, 100, &[]);
    measure(t.path(), "B", 52, 100, &[]);
    let r = decide::run(t.path(), SLUG).unwrap();
    assert_eq!(r.result.action, "experiment");
    assert_eq!(r.result.allocations.values().sum::<u64>(), r.params.batch);
    for arm in r.result.allocations.keys() {
        gate::check(t.path(), SLUG, &r.id, &format!("experiment:{arm}")).unwrap();
    }
    assert_eq!(gate_fails(t.path(), &r.id, "integrate:B"), "tag");
}

#[test]
fn hypotheses_carry_no_weight() {
    let t = simple();
    add(t.path(), "C");
    measure(t.path(), "A", 50, 100, &[]);
    measure(t.path(), "B", 52, 100, &[]);
    let before = decide::run(t.path(), SLUG).unwrap();
    for i in 0..200 {
        evidence::append(t.path(), SLUG, new_row("C", i, evidence::Kind::Hypothesis, &[("pass", 1.0)])).unwrap();
    }
    let r = decide::run(t.path(), SLUG).unwrap();
    assert_eq!(r.result.per_arm, before.result.per_arm);
    assert_eq!(r.result.hypothesis_rows, 200);
    let c = r.result.per_arm.iter().find(|a| a.arm == "C").unwrap();
    assert_eq!((c.n, c.p_best), (0, None));
    assert_eq!(r.result.action, "experiment");
    assert!(r.result.allocations["C"] >= 1);
    assert_eq!(gate_fails(t.path(), &r.id, "integrate:C"), "tag");
}

#[test]
fn a_violated_constraint_blocks_adoption() {
    let t = project(&spec(&[("pass", MetricKind::Bernoulli), ("cost_usd", MetricKind::Continuous)], &["cost_usd - 0.5"]));
    measure(t.path(), "A", 50, 100, &[("cost_usd", 0.1)]);
    measure(t.path(), "B", 90, 100, &[("cost_usd", 2.0)]);
    let r = decide::run(t.path(), SLUG).unwrap();
    assert_ne!(r.result.action, "adopt");
    let b = r.result.per_arm.iter().find(|a| a.arm == "B").unwrap();
    assert_eq!(b.p_feasible, Some(0.0));
    assert_eq!(gate_fails(t.path(), &r.id, "integrate:B"), "tag");
}

#[test]
fn append_refuses_missing_sources_and_bad_metrics() {
    let t = simple();
    let mut r = new_row("A", 0, evidence::Kind::Measurement, &[("pass", 1.0)]);
    r.file = "nope.txt".into();
    assert!(evidence::append(t.path(), SLUG, r).is_err());
    assert!(evidence::append(t.path(), SLUG, new_row("A", 0, evidence::Kind::Measurement, &[("pass", 0.7)])).is_err());
    assert!(evidence::append(t.path(), SLUG, new_row("A", 0, evidence::Kind::Measurement, &[])).is_err());
    assert!(evidence::read(t.path(), SLUG).unwrap().rows.is_empty());
}

#[test]
fn the_same_inputs_give_the_same_pinned_id() {
    let make = || {
        let t = simple();
        measure(t.path(), "A", 1, 3, &[]);
        measure(t.path(), "B", 2, 3, &[]);
        let r = decide::run(t.path(), SLUG).unwrap();
        assert_eq!(decide::run(t.path(), SLUG).unwrap().id, r.id);
        r.id
    };
    let id = make();
    assert_eq!(make(), id);
    assert_eq!(id, "d-dbb13a4f04f8153f");
}

fn results_line(root: &Path, arm: &str, pass: bool, rescore: Option<&str>) -> String {
    let out = format!("out-{arm}.txt");
    std::fs::write(root.join(&out), "answer").unwrap();
    let mut v = serde_json::json!({
        "run_id": "r1", "suite": "s", "task": "t0", "arm": arm, "trial": 0, "models": ["m"],
        "metrics": BTreeMap::from([("pass", pass as u8 as f64)]),
        "output_file": out, "output_blake3": blake3::hash(b"answer").to_hex().to_string(), "commit": "abc"
    });
    if let Some(c) = rescore {
        v["rescore_command"] = c.into();
    }
    v.to_string()
}

#[test]
fn import_accepts_only_eval_results() {
    let t = simple();
    let file = t.path().join("results.jsonl");
    let good = results_line(t.path(), "A", true, None);
    let refused = |body: String| {
        std::fs::write(&file, &body).unwrap();
        assert!(evidence::import(t.path(), SLUG, &file).is_err(), "accepted: {body}");
        assert!(evidence::read(t.path(), SLUG).unwrap().rows.is_empty(), "nothing may be written");
    };
    refused(String::new());
    refused("arm,pass\nA,1\n".into());
    refused("{\"arm\": \"A\", \"metrics\": {\"pass\": 1}}\n".into());
    // One bad row rejects the whole file.
    refused(format!("{good}\n{{}}\n"));
    refused(good.replace(blake3::hash(b"answer").to_hex().as_str(), &"0".repeat(64)));
    refused(good.replace("out-A.txt", "missing.txt"));
    refused(format!("{good}\n{good}\n"));

    std::fs::write(&file, format!("{good}\n")).unwrap();
    assert_eq!(evidence::import(t.path(), SLUG, &file).unwrap(), 1);
    let row = evidence::read(t.path(), SLUG).unwrap().rows.remove(0);
    assert_eq!((row.source.producer.as_str(), row.source.file.as_str()), ("throng eval", "results.jsonl"));
    assert_eq!(row.source.file_blake3, blake3::hash(format!("{good}\n").as_bytes()).to_hex().to_string());
    assert!(evidence::import(t.path(), SLUG, &file).is_err(), "no double counting");
}

#[test]
fn rescore_reruns_the_recorded_command() {
    let t = simple();
    std::fs::write(t.path().join("score.json"), "{\"pass\": 1}\n").unwrap();
    let cat = if cfg!(windows) { "type score.json" } else { "cat score.json" };
    let file = t.path().join("results.jsonl");
    let body = [results_line(t.path(), "A", true, Some(cat)), results_line(t.path(), "B", true, None)].join("\n");
    std::fs::write(&file, body).unwrap();
    evidence::import(t.path(), SLUG, &file).unwrap();
    let r = decide::run(t.path(), SLUG).unwrap();
    let tag = r.result.authorized_tags[0].clone();
    let ok = gate::check_with(t.path(), SLUG, &r.id, &tag, 5).unwrap();
    assert_eq!((ok.rescored, ok.rescore_skipped), (1, 1));
    std::fs::write(t.path().join("score.json"), "{\"pass\": 0}\n").unwrap();
    assert_eq!(gate::check_with(t.path(), SLUG, &r.id, &tag, 5).unwrap_err().check, "rescore");
}

#[test]
fn eval_arm_names_with_colons_are_arms_but_not_slugs() {
    let t = tempfile::tempdir().unwrap();
    let mut s = spec(&[("pass", MetricKind::Bernoulli)], &[]);
    s.incumbent = "sc:4".into();
    decide::init(t.path(), SLUG, &s).unwrap();
    add(t.path(), "sc:4");
    add(t.path(), "refute:3");
    std::fs::write(t.path().join("source.txt"), "measured\n").unwrap();
    measure(t.path(), "sc:4", 5, 10, &[]);
    measure(t.path(), "refute:3", 7, 10, &[]);
    let r = decide::run(t.path(), SLUG).unwrap();
    assert!(r.result.authorized_tags.iter().any(|x| x.starts_with("experiment:refute:3")), "{:?}", r.result.authorized_tags);
    gate::check(t.path(), SLUG, &r.id, "experiment:refute:3").unwrap();
    assert!(decide::init(t.path(), "bad:slug", &s).is_err(), "slugs are path segments: no colon");
}
