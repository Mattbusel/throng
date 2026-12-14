//! `throng discover simulate`, the `discover-policy` slug and policy choice.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use throng_harness::decide::{self, evidence, Candidate, Metric, MetricKind, Origin, Params, Spec};
use throng_harness::discover::{self, policy, sim};

fn project() -> tempfile::TempDir {
    let t = tempfile::tempdir().unwrap();
    std::fs::write(t.path().join("source.txt"), "measured\n").unwrap();
    std::fs::create_dir_all(t.path().join("runs")).unwrap();
    t
}

fn add_rows(root: &Path, slug: &str, arm: &str, n: usize, p: f64, lat: f64, cost: f64) {
    // Deterministic outcomes with success rate p (error diffusion).
    let (mut acc, mut rows) = (0.0, Vec::new());
    for i in 0..n {
        acc += p;
        let pass = if acc >= 1.0 {
            acc -= 1.0;
            1.0
        } else {
            0.0
        };
        rows.push(evidence::NewRow {
            arm: arm.into(),
            task: format!("t{i}"),
            kind: evidence::Kind::Measurement,
            metrics: BTreeMap::from([("pass".to_string(), pass), ("latency_s".to_string(), lat), ("cost_usd".to_string(), cost)]),
            producer: "test".into(),
            file: PathBuf::from("source.txt"),
            command: "test".into(),
            commit: "abc".into(),
            rescore_command: None,
            ts: Some(1000 + i as u64),
        });
    }
    evidence::append_all(root, slug, rows).unwrap();
}

fn slug(root: &Path, name: &str, arms: &[(&str, f64)], lat: f64, cost: f64) {
    let spec = Spec {
        objective: "pass more".into(),
        utility: "pass".into(),
        incumbent: "A".into(),
        metrics: vec![Metric { name: "pass".into(), kind: MetricKind::Bernoulli }],
        constraints: vec![],
        params: Params { mc_samples: 2000, batch: 5, ..Params::default() },
    };
    decide::init(root, name, &spec).unwrap();
    for (a, p) in arms {
        if *a != "A" {
            decide::add_arm(root, name, &Candidate { arm: a.to_string(), description: format!("arm {a}"), origin: Origin::Llm, tags: vec![], added_at: 1 }).unwrap();
        }
        add_rows(root, name, a, 40, *p, lat, cost);
    }
}

/// `a-slow`: cheap to decide nothing, pricey; `b-fast`: a known best arm B, cheap.
fn world() -> tempfile::TempDir {
    let t = project();
    slug(t.path(), "a-slow", &[("A", 0.5), ("B", 0.55)], 300.0, 0.5);
    slug(t.path(), "b-fast", &[("A", 0.2), ("B", 0.9)], 10.0, 0.01);
    t
}

fn mean(runs: &[sim::RunResult], policy: &str, f: fn(&sim::RunResult) -> f64) -> f64 {
    let v: Vec<f64> = runs.iter().filter(|r| r.policy == policy).map(f).collect();
    v.iter().sum::<f64>() / v.len() as f64
}

fn opts(names: &str, seeds: u64) -> sim::Opts {
    sim::Opts { policies: policy::parse_list(names).unwrap(), seeds, hours: None }
}

#[test]
fn kg_per_cost_beats_fifo_on_gain_per_hour_and_never_adopts_a_worse_arm() {
    let t = world();
    let (runs, _) = sim::simulate(t.path(), &opts("fifo,kg-per-cost", 4)).unwrap();
    let kg = mean(&runs, "kg-per-cost", |r| r.verified_gain_per_hour);
    let fifo = mean(&runs, "fifo", |r| r.verified_gain_per_hour);
    assert!(kg > fifo, "kg-per-cost {kg} should beat fifo {fifo}");
    assert!(kg > 0.0);
    for r in runs.iter().filter(|r| r.policy == "kg-per-cost") {
        assert_eq!(r.wrong_adopts, 0);
        for e in r.ends.iter().filter(|e| e.state == "adopt") {
            assert_eq!(e.arm.as_deref(), Some("B"), "only the known best arm may be adopted: {e:?}");
            assert!(e.lift > 0.0);
        }
    }
}

#[test]
fn the_simulator_never_uses_a_row_before_it_has_been_drawn() {
    let t = world();
    let (runs, _) = sim::simulate(t.path(), &opts("fifo,uniform,thompson,kg-per-cost", 2)).unwrap();
    assert_eq!(runs.len(), 8);
    for r in &runs {
        let mut seen = 0u64;
        let mut clock = 0.0;
        for s in &r.steps {
            assert_eq!(s.rows_visible, seen, "{} seed {}: a step saw rows it had not drawn yet", r.policy, r.seed);
            assert!(s.hours_before >= clock);
            clock = s.hours_before;
            seen += s.n.min(120);
        }
    }
}

#[test]
fn simulation_and_policy_choice_replay() {
    let t = world();
    let a = sim::simulate(t.path(), &opts("uniform,kg-per-cost:ps4:b10", 3)).unwrap();
    let b = sim::simulate(t.path(), &opts("uniform,kg-per-cost:ps4:b10", 3)).unwrap();
    assert_eq!(serde_json::to_string(&a.0).unwrap(), serde_json::to_string(&b.0).unwrap());
    assert_eq!(a.1, b.1);

    // Rows flow into discover-policy; a policy that decide adopts is the one `next` uses and states.
    let root = t.path();
    discover::init(root, "verified gain per hour", &[], Some(&root.join("runs"))).unwrap();
    assert_eq!(discover::next(root, None, None).unwrap().inputs.policy.unwrap().name, "kg-per-cost");
    let out = root.join("simout");
    let results = sim::write_results(&out, &a.1, &a.0).unwrap();
    let rows = std::fs::read_to_string(&results).unwrap();
    assert!(rows.lines().all(|l| l.contains("\"suite\":\"discover-sim\"")));
    let pols = policy::parse_list("uniform,kg-per-cost:ps4:b10").unwrap();
    assert_eq!(sim::feed_slug(root, &results, &pols).unwrap(), 6);
    assert_eq!(sim::feed_slug(root, &results, &pols).unwrap(), 0, "the same run imports once");
    let spec = decide::load_spec(root, policy::SLUG).unwrap().1;
    assert_eq!(spec.utility, "verified_gain_per_hour");
    assert_eq!(spec.constraints, vec!["wrong_adopts".to_string()]);

    // Make `uniform` clearly better than the incumbent with enough trials.
    let mk = |arm: &str, g: f64, i: usize| evidence::NewRow {
        arm: arm.into(),
        task: format!("x{i}"),
        kind: evidence::Kind::Measurement,
        metrics: BTreeMap::from([
            ("verified_gain_per_hour".to_string(), g + i as f64 * 1e-4),
            ("verified_gain_per_dollar".to_string(), 1.0),
            ("wrong_drops".to_string(), 0.0),
            ("wrong_adopts".to_string(), 0.0),
        ]),
        producer: "test".into(),
        file: PathBuf::from("source.txt"),
        command: "test".into(),
        commit: "abc".into(),
        rescore_command: None,
        ts: None,
    };
    let mut more = Vec::new();
    for i in 0..30 {
        more.push(mk("kg-per-cost", 0.1, i));
        more.push(mk("uniform", 0.9, i));
    }
    evidence::append_all(root, policy::SLUG, more).unwrap();
    let rec = decide::run(root, policy::SLUG).unwrap();
    assert_eq!((rec.result.action.as_str(), rec.result.arm.as_str()), ("adopt", "uniform"));
    assert_eq!(policy::current(root).name, "uniform");
    let next = discover::next(root, None, None).unwrap();
    let chosen = next.inputs.policy.clone().unwrap();
    assert_eq!(chosen.name, "uniform");
    assert!(chosen.source.contains(&rec.id));
    discover::replay(root, &next.id).unwrap();
    let report = discover::report(root).unwrap();
    assert_eq!(report.policy, "uniform");
    assert!(report.simulated_seeds >= 3);
}
