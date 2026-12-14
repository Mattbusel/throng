//! `throng discover`: value ranking, anytime-valid drops, replay and the gate.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use throng_harness::decide::engine::Rng;
use throng_harness::decide::{self, evidence, gate, Candidate, Metric, MetricKind, Origin, Params, Spec};
use throng_harness::discover::{self, seq, DSpec};

fn project() -> tempfile::TempDir {
    let t = tempfile::tempdir().unwrap();
    std::fs::write(t.path().join("source.txt"), "measured\n").unwrap();
    std::fs::create_dir_all(t.path().join("runs")).unwrap();
    t
}

fn slug(root: &Path, name: &str, arms: &[&str]) {
    let spec = Spec {
        objective: "pass more".into(),
        utility: "pass".into(),
        incumbent: "A".into(),
        metrics: vec![Metric { name: "pass".into(), kind: MetricKind::Bernoulli }],
        constraints: vec![],
        params: Params { mc_samples: 2000, ..Params::default() },
    };
    decide::init(root, name, &spec).unwrap();
    for a in arms {
        let c = Candidate { arm: a.to_string(), description: format!("arm {a}"), origin: Origin::Llm, tags: vec![], added_at: 1 };
        decide::add_arm(root, name, &c).unwrap();
    }
}

/// `n` trials of `arm` with `pass` successes, per-trial latency and cost.
fn measure(root: &Path, slug: &str, arm: &str, from: usize, n: usize, pass: usize, lat: f64, cost: f64) {
    let rows = (0..n)
        .map(|i| evidence::NewRow {
            arm: arm.into(),
            task: format!("t{}", from + i),
            kind: evidence::Kind::Measurement,
            metrics: BTreeMap::from([("pass".to_string(), (i < pass) as u8 as f64), ("latency_s".to_string(), lat), ("cost_usd".to_string(), cost)]),
            producer: "test".into(),
            file: PathBuf::from("source.txt"),
            command: "test".into(),
            commit: "abc".into(),
            rescore_command: None,
            ts: Some(1000),
        })
        .collect();
    evidence::append_all(root, slug, rows).unwrap();
}

fn start(root: &Path) {
    discover::init(root, "verified gain per hour", &[], Some(&root.join("runs"))).unwrap();
}

fn tags_of(r: &discover::Record) -> Vec<String> {
    r.result.authorized_tags.clone()
}

#[test]
fn a_clearly_better_cheap_arm_is_measured_before_an_expensive_unpromising_one() {
    let t = project();
    slug(t.path(), "s", &["A", "B", "C"]);
    measure(t.path(), "s", "A", 0, 30, 15, 30.0, 0.05);
    measure(t.path(), "s", "B", 0, 10, 8, 10.0, 0.01);
    measure(t.path(), "s", "C", 0, 10, 4, 600.0, 1.0);
    start(t.path());
    let r = discover::next(t.path(), Some(10.0), Some(50.0)).unwrap();
    let pos = |arm: &str| r.result.considered.iter().position(|a| a.arm.as_deref() == Some(arm));
    assert!(pos("B").unwrap() < pos("C").unwrap_or(usize::MAX), "B must rank above C: {:?}", r.result.considered.iter().map(|a| (&a.arm, a.score)).collect::<Vec<_>>());
    let first = &r.result.actions[0];
    assert_eq!((first.kind.as_str(), first.arm.as_deref()), ("measure", Some("B")));
    assert!(first.value > 0.0 && first.hours > 0.0 && first.usd > 0.0);
    assert!((first.value_per_hour - first.value / first.hours.max(1e-3)).abs() <= 1e-3 * first.value_per_hour.abs() + 1e-5);
    assert!(tags_of(&r).contains(&"measure:s:B".to_string()));
    let c = r.result.considered.iter().find(|a| a.arm.as_deref() == Some("C")).unwrap();
    assert!(c.hours > first.hours * 10.0 && c.score < first.score);
}

#[test]
fn an_arm_far_below_the_incumbent_is_dropped_and_stays_dropped() {
    let t = project();
    slug(t.path(), "s", &["A", "D"]);
    measure(t.path(), "s", "A", 0, 80, 56, 20.0, 0.05);
    measure(t.path(), "s", "D", 0, 80, 6, 20.0, 0.05);
    start(t.path());
    let r = discover::next(t.path(), None, None).unwrap();
    assert_eq!(r.result.dropped.len(), 1);
    assert!(tags_of(&r).contains(&"drop:s:D".to_string()));
    assert!(!tags_of(&r).iter().any(|t| t == "measure:s:D"));
    assert!(gate::check(t.path(), "discover", &r.id, "drop:s:D").is_ok());
    // More evidence at a later look: the drop is still there.
    measure(t.path(), "s", "A", 80, 20, 14, 20.0, 0.05);
    measure(t.path(), "s", "D", 80, 20, 5, 20.0, 0.05);
    let r2 = discover::next(t.path(), None, None).unwrap();
    assert!(tags_of(&r2).contains(&"drop:s:D".to_string()));
}

#[test]
fn drops_keep_their_error_guarantee_under_optional_stopping() {
    // Equal means (the edge of the null), 2,000 seeded runs, looks after every
    // few rows: a run counts as a wrong drop if ANY look drops the arm.
    let mut wrong = 0;
    for run in 0..2000u64 {
        let mut rng = Rng::new(0xD15C0 + run);
        let p = [0.3, 0.5, 0.8][(run % 3) as usize];
        let mut order = Vec::new();
        for _ in 0..40 {
            order.push((true, (rng.f64() < p) as u8 as f64));
            order.push((false, (rng.f64() < p) as u8 as f64));
        }
        if seq::first_drop(&order, 0.01, 3, 4).is_some() {
            wrong += 1;
        }
    }
    assert!(wrong <= 20, "{wrong} wrong drops in 2000 null runs, allowed 20");
    // And it has power: a far-worse arm is dropped, at the first look allowed or soon after.
    let mut rng = Rng::new(7);
    let order: Vec<(bool, f64)> = (0..160).map(|i| (i % 2 == 0, if i % 2 == 0 { (rng.f64() < 0.1) as u8 as f64 } else { (rng.f64() < 0.7) as u8 as f64 })).collect();
    assert!(seq::first_drop(&order, 0.01, 3, 1).is_some());
}

#[test]
fn records_replay_bit_exact_and_same_inputs_give_the_same_record() {
    let t = project();
    slug(t.path(), "s", &["A", "B", "C"]);
    measure(t.path(), "s", "A", 0, 30, 15, 30.0, 0.05);
    measure(t.path(), "s", "B", 0, 10, 8, 10.0, 0.01);
    start(t.path());
    let r = discover::next(t.path(), Some(5.0), Some(5.0)).unwrap();
    assert_eq!(discover::replay(t.path(), &r.id).unwrap().id, r.id);
    assert_eq!(discover::next(t.path(), Some(5.0), Some(5.0)).unwrap().id, r.id, "unchanged inputs: the same record");
    assert_eq!(discover::records(t.path()).unwrap().len(), 1);
    // A copy of the whole tree elsewhere produces the byte-identical id.
    let u = tempfile::tempdir().unwrap();
    copy(t.path(), u.path());
    std::fs::remove_dir_all(u.path().join(".throng/discover/records")).unwrap();
    std::fs::create_dir_all(u.path().join(".throng/discover/records")).unwrap();
    assert_eq!(discover::next(u.path(), Some(5.0), Some(5.0)).unwrap().id, r.id);
    // Every input hash is in the record.
    let s = &r.inputs.slugs[0];
    assert_eq!(s.evidence_count, 40);
    assert_eq!(s.evidence_head.len(), 64);
    assert_eq!(r.inputs.spec_blake3.len(), 64);
    // An edited record or edited evidence does not replay.
    let p = t.path().join(format!(".throng/discover/records/{}.json", r.id));
    let good = std::fs::read_to_string(&p).unwrap();
    std::fs::write(&p, good.replace("\"hours\": 5.0", "\"hours\": 6.0")).unwrap();
    assert!(discover::replay(t.path(), &r.id).is_err());
    std::fs::write(&p, &good).unwrap();
    let ev = t.path().join(".throng/decide/s/evidence.jsonl");
    let text = std::fs::read_to_string(&ev).unwrap();
    std::fs::write(&ev, text.replacen("\"pass\":1.0", "\"pass\":0.0", 1)).unwrap();
    assert!(discover::replay(t.path(), &r.id).is_err());
}

fn copy(from: &Path, to: &Path) {
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let dest = to.join(e.file_name());
        if e.path().is_dir() {
            std::fs::create_dir_all(&dest).unwrap();
            copy(&e.path(), &dest);
        } else {
            std::fs::copy(e.path(), dest).unwrap();
        }
    }
}

#[test]
fn the_gate_refuses_a_tag_that_is_not_in_the_latest_record() {
    let t = project();
    slug(t.path(), "s", &["A", "B", "D"]);
    measure(t.path(), "s", "A", 0, 30, 15, 30.0, 0.05);
    measure(t.path(), "s", "B", 0, 10, 8, 10.0, 0.01);
    measure(t.path(), "s", "D", 0, 10, 5, 10.0, 0.01);
    start(t.path());
    let r1 = discover::next(t.path(), None, None).unwrap();
    let t1 = r1.result.actions[0].tag.clone().unwrap();
    assert!(gate::check(t.path(), "discover", &r1.id, &t1).is_ok());
    assert_eq!(gate::check(t.path(), "discover", &r1.id, "drop:s:D").unwrap_err().check, "tag");
    assert_eq!(gate::check(t.path(), "discover", &r1.id, "adopt:s:B").unwrap_err().check, "tag");
    // New evidence: D collapses and is dropped.
    measure(t.path(), "s", "D", 10, 90, 3, 10.0, 0.01);
    measure(t.path(), "s", "A", 30, 70, 50, 30.0, 0.05);
    let r2 = discover::next(t.path(), None, None).unwrap();
    assert_ne!(r1.id, r2.id);
    assert!(tags_of(&r2).contains(&"drop:s:D".to_string()));
    assert!(gate::check(t.path(), "discover", &r2.id, "drop:s:D").is_ok());
    // The old record no longer authorizes anything; a tag the new one lacks is refused on it too.
    assert_eq!(gate::check(t.path(), "discover", &r1.id, &t1).unwrap_err().check, "revoked");
    assert_eq!(gate::check(t.path(), "discover", &r2.id, "measure:s:D").unwrap_err().check, "tag");
    assert_eq!(gate::check(t.path(), "discover", "x-0000000000000000", "drop:s:D").unwrap_err().check, "record");
    // The slug is reserved in decide.
    let spec = Spec {
        objective: "o".into(),
        utility: "pass".into(),
        incumbent: "A".into(),
        metrics: vec![Metric { name: "pass".into(), kind: MetricKind::Bernoulli }],
        constraints: vec![],
        params: Params::default(),
    };
    assert!(decide::init(t.path(), "discover", &spec).is_err());
}

#[test]
fn discover_never_adopts_and_never_touches_decide() {
    let t = project();
    slug(t.path(), "s", &["A", "B"]);
    measure(t.path(), "s", "A", 0, 40, 8, 10.0, 0.01);
    measure(t.path(), "s", "B", 0, 40, 38, 10.0, 0.01);
    start(t.path());
    let before = std::fs::read(t.path().join(".throng/decide/s/evidence.jsonl")).unwrap();
    let spec_before = std::fs::read(t.path().join(".throng/decide/s/spec.toml")).unwrap();
    // decide on this evidence would adopt B.
    assert_eq!(decide::run(t.path(), "s").unwrap().result.action, "adopt");
    let decisions = std::fs::read_dir(t.path().join(".throng/decide/s/decisions")).unwrap().count();
    let r = discover::next(t.path(), None, None).unwrap();
    for tag in &r.result.authorized_tags {
        assert!(tag.starts_with("measure:") || tag.starts_with("build:") || tag.starts_with("drop:"), "{tag}");
    }
    assert!(r.result.actions.iter().all(|a| a.kind != "adopt"));
    assert!(r.result.actions.iter().all(|a| a.arm.as_deref() != Some("B")), "no more exploration on an arm decide would adopt");
    assert_eq!(r.result.slugs[0].decide_action, "adopt");
    assert_eq!(r.result.actions.last().unwrap().kind, "hold");
    assert_eq!(std::fs::read_dir(t.path().join(".throng/decide/s/decisions")).unwrap().count(), decisions);
    assert_eq!(std::fs::read(t.path().join(".throng/decide/s/evidence.jsonl")).unwrap(), before);
    assert_eq!(std::fs::read(t.path().join(".throng/decide/s/spec.toml")).unwrap(), spec_before);
    // The report counts decide's adoption and its lift, with hours and dollars.
    let rep = discover::report(t.path()).unwrap();
    let a = rep.slugs[0].adoption.as_ref().unwrap();
    assert_eq!(a.arm, "B");
    assert!(a.lift > 0.5 && rep.verified_gain == a.lift && rep.gain_per_hour.unwrap() > 0.0 && rep.gain_per_usd.unwrap() > 0.0);
    // The level of the early-rejection test cannot be loosened.
    assert!(DSpec::parse("objective = \"o\"\n[params]\nalpha = 0.05\n").is_err());
}

#[test]
fn a_goal_queue_gives_build_actions_priced_from_run_logs() {
    let t = project();
    let q = t.path().join("queue");
    std::fs::create_dir_all(&q).unwrap();
    std::fs::write(q.join("01-crate-foo.sonnet.txt"), "Integrate the foo crate into throng with a feature flag and measure it.").unwrap();
    // A past run for the goal: 1800 s, $0.50, unverified.
    let run = t.path().join("runs/s1");
    std::fs::create_dir_all(&run).unwrap();
    std::fs::write(run.join("result.json"), r#"{"id":"s1","status":"unverified","winner":null,"applied":false,"verified_agents":0,"wall_ms":1800000,"tokens":1000,"cost_usd":0.5}"#).unwrap();
    std::fs::write(run.join("events.jsonl"), "{\"type\":\"swarm_started\",\"swarm\":\"s1\",\"goal\":\"Integrate the foo crate into throng with a feature flag and measure it.\"}\n").unwrap();
    slug(t.path(), "scout-crate-foo", &["A", "with"]);
    measure(t.path(), "scout-crate-foo", "A", 0, 20, 10, 60.0, 0.1);
    discover::init(t.path(), "o", std::slice::from_ref(&q), Some(&t.path().join("runs"))).unwrap();
    let r = discover::next(t.path(), Some(20.0), Some(100.0)).unwrap();
    let b = r.result.considered.iter().find(|a| a.kind == "build").expect("a build action");
    assert_eq!(b.goal.as_deref(), Some("01-crate-foo.sonnet.txt"));
    assert!(b.hours >= 0.5 && b.usd >= 0.5, "priced from the run log: {} h {} $", b.hours, b.usd);
    assert!(b.cost_basis.contains("1 past runs of this goal"), "{}", b.cost_basis);
    assert!(b.prior_basis.contains("weak uniform prior"), "{}", b.prior_basis);
    assert!((b.p_build.unwrap() - 1.0 / 3.0).abs() < 1e-5);
    // The unbuilt arm cannot be measured before it is built.
    assert!(!r.result.considered.iter().any(|a| a.kind == "measure" && a.arm.as_deref() == Some("with")));
    if tags_of(&r).iter().any(|t| t.starts_with("build:")) {
        assert!(gate::check(t.path(), "discover", &r.id, "build:01-crate-foo.sonnet.txt").is_ok());
    }
}

// ---- scout slugs of unbuilt goals --------------------------------------

fn scout(root: &Path, name: &str, tags: &[&str]) {
    let spec = Spec {
        objective: "pass more".into(),
        utility: "pass".into(),
        incumbent: "without".into(),
        metrics: vec![Metric { name: "pass".into(), kind: MetricKind::Bernoulli }],
        constraints: vec![],
        params: Params { mc_samples: 2000, ..Params::default() },
    };
    decide::init(root, name, &spec).unwrap();
    for a in ["without", "with"] {
        let c = Candidate { arm: a.to_string(), description: format!("arm {a}"), origin: Origin::Llm, tags: tags.iter().map(|t| t.to_string()).collect(), added_at: 1 };
        decide::add_arm(root, name, &c).unwrap();
    }
}

fn queue(t: &Path, ids: &[&str]) -> PathBuf {
    let q = t.join("queue");
    std::fs::create_dir_all(&q).unwrap();
    for (i, id) in ids.iter().enumerate() {
        std::fs::write(q.join(format!("{:02}-{id}.sonnet.txt", i + 1)), format!("Integrate {id} into throng with a feature flag and measure it.")).unwrap();
    }
    q
}

fn fake_run(t: &Path, name: &str, goal: &str, status: &str, ok: bool) {
    let run = t.join("runs").join(name);
    std::fs::create_dir_all(&run).unwrap();
    std::fs::write(
        run.join("result.json"),
        format!(r#"{{"id":"{name}","status":"{status}","winner":null,"applied":{ok},"verified_agents":{},"wall_ms":600000,"tokens":10,"cost_usd":0.3}}"#, ok as u8),
    )
    .unwrap();
    std::fs::write(run.join("events.jsonl"), format!("{{\"type\":\"swarm_started\",\"swarm\":\"{name}\",\"goal\":\"{goal}\"}}\n")).unwrap();
}

fn for_slug<'a>(r: &'a discover::Record, slug: &str) -> Vec<&'a discover::plan::Action> {
    r.result.considered.iter().filter(|a| a.slug.as_deref() == Some(slug)).collect()
}

#[test]
fn an_unbuilt_scout_slug_gets_one_build_action_and_no_measure_action() {
    let t = project();
    let q = queue(t.path(), &["foo"]);
    scout(t.path(), "scout-foo", &[]);
    discover::init(t.path(), "o", std::slice::from_ref(&q), Some(&t.path().join("runs"))).unwrap();
    let r = discover::next(t.path(), Some(20.0), Some(100.0)).unwrap();
    let mine = for_slug(&r, "scout-foo");
    assert_eq!(mine.len(), 1, "{mine:?}");
    assert_eq!((mine[0].kind.as_str(), mine[0].goal.as_deref()), ("build", Some("01-foo.sonnet.txt")));
    assert!(mine[0].cost_basis.contains("plus 5 trials of without") || mine[0].cost_basis.contains("trials of without"), "{}", mine[0].cost_basis);
    assert!(!r.result.actions.iter().any(|a| a.kind == "measure"));
    assert!(r.result.actions.iter().any(|a| a.kind == "build"));
}

#[test]
fn a_verified_run_without_a_manifest_still_only_builds_and_with_a_manifest_measures() {
    let t = project();
    let q = queue(t.path(), &["foo"]);
    scout(t.path(), "scout-foo", &[]);
    fake_run(t.path(), "r1", "Integrate foo into throng with a feature flag and measure it.", "verified", true);
    discover::init(t.path(), "o", std::slice::from_ref(&q), Some(&t.path().join("runs"))).unwrap();
    let r = discover::next(t.path(), Some(20.0), Some(100.0)).unwrap();
    assert!(for_slug(&r, "scout-foo").iter().all(|a| a.kind == "build"), "no manifest: still unmeasurable");
    std::fs::create_dir_all(t.path().join("bench/integrations")).unwrap();
    std::fs::write(t.path().join("bench/integrations/foo.json"), r#"{"measure":"true","tasks":[]}"#).unwrap();
    let r = discover::next(t.path(), Some(20.0), Some(100.0)).unwrap();
    let mine = for_slug(&r, "scout-foo");
    assert!(mine.iter().any(|a| a.kind == "measure" && a.arm.as_deref() == Some("without")), "{mine:?}");
    assert!(mine.iter().any(|a| a.kind == "measure" && a.arm.as_deref() == Some("with")), "{mine:?}");
    assert!(!mine.iter().any(|a| a.kind == "build"));
    assert_eq!(discover::replay(t.path(), &r.id).unwrap().id, r.id);
}

#[test]
fn a_family_members_evidence_changes_the_prior_of_unbuilt_siblings() {
    let t = project();
    let q = queue(t.path(), &["foo"]);
    scout(t.path(), "scout-foo", &["kind:rust-crate"]);
    scout(t.path(), "scout-done", &["kind:rust-crate"]);
    discover::init(t.path(), "o", std::slice::from_ref(&q), Some(&t.path().join("runs"))).unwrap();
    let before = discover::next(t.path(), Some(20.0), Some(100.0)).unwrap();
    let b = |r: &discover::Record| for_slug(r, "scout-foo").into_iter().find(|a| a.kind == "build").unwrap().clone();
    assert!(b(&before).prior_basis.contains("weak uniform prior"), "{}", b(&before).prior_basis);
    measure(t.path(), "scout-done", "without", 0, 20, 4, 30.0, 0.05);
    measure(t.path(), "scout-done", "with", 0, 20, 18, 30.0, 0.05);
    let after = discover::next(t.path(), Some(20.0), Some(100.0)).unwrap();
    let a = b(&after);
    assert!(a.prior_basis.contains("kind:rust-crate") && !a.prior_basis.contains("weak uniform"), "{}", a.prior_basis);
    assert!(a.value != b(&before).value, "evidence must move the value");
}

#[test]
fn ties_between_unbuilt_builds_break_by_the_seeded_hash_of_the_goal_name() {
    let hash = |seed: u64, goal: &str| {
        let mut h = blake3::Hasher::new();
        h.update(&seed.to_le_bytes());
        for p in ["tie", goal] {
            h.update(p.as_bytes());
            h.update(&[0]);
        }
        u64::from_le_bytes(h.finalize().as_bytes()[..8].try_into().unwrap())
    };
    let mut orders = Vec::new();
    for seed in [1u64, 2, 3, 4, 5, 6] {
        let t = project();
        let q = queue(t.path(), &["aaa", "bbb", "ccc"]);
        for id in ["aaa", "bbb", "ccc"] {
            scout(t.path(), &format!("scout-{id}"), &["kind:python-pkg"]);
        }
        discover::init(t.path(), "o", std::slice::from_ref(&q), Some(&t.path().join("runs"))).unwrap();
        let sp = t.path().join(".throng/discover/spec.toml");
        let text = std::fs::read_to_string(&sp).unwrap();
        std::fs::write(&sp, format!("{text}\n").replace("seed = 1", &format!("seed = {seed}"))).unwrap();
        let r = discover::next(t.path(), Some(20.0), Some(100.0)).unwrap();
        assert_eq!(r.result.tie_seed, seed);
        let builds: Vec<&discover::plan::Action> = r.result.considered.iter().filter(|a| a.kind == "build").collect();
        assert_eq!(builds.len(), 3);
        assert!(builds.windows(2).all(|w| w[0].score == w[1].score), "identical candidates tie exactly");
        let got: Vec<String> = builds.iter().map(|a| a.goal.clone().unwrap()).collect();
        let mut want = got.clone();
        want.sort_by_key(|g| hash(seed, g));
        assert_eq!(got, want, "seed {seed}");
        orders.push(got);
    }
    assert!(orders.iter().any(|o| o != &orders[0]), "the seed changes the order: {orders:?}");
}
