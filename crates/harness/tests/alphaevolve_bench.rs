//! The AlphaEvolve problems under bench/evolve/alphaevolve: evaluators reproduce
//! the stated AlphaEvolve values and reject invalid constructions, and the index
//! follows its own rules. Needs python with numpy, scipy and numba.

use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../bench/evolve/alphaevolve")
}

fn json(path: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))).unwrap()
}

fn evaluate(problem: &str, program: &Path) -> Value {
    let out = Command::new("python").arg(root().join(problem).join("evaluator.py")).arg("--program").arg(program).output().expect("python is needed");
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    serde_json::from_str(text.lines().last().unwrap_or("")).unwrap_or_else(|e| panic!("bad evaluator output {text:?} {}: {e}", String::from_utf8_lossy(&out.stderr)))
}

/// `alphaevolve_best.py` scores `expected`; a program made of `bad` is rejected.
fn check(problem: &str, expected: f64, tolerance: f64, bad: &str) {
    let v = evaluate(problem, &root().join(problem).join("alphaevolve_best.py"));
    assert_eq!(v["valid"], true, "{problem}: {v}");
    let score = v["score"].as_f64().unwrap();
    assert!((score - expected).abs() <= tolerance, "{problem}: {score} != {expected}");
    assert_eq!(json(&root().join(problem).join("baseline.json"))["reproduces"], true, "{problem}");

    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("bad.py");
    std::fs::write(&p, bad).unwrap();
    let v = evaluate(problem, &p);
    assert_eq!(v["valid"], false, "{problem} accepted an invalid construction: {v}");
}

#[test]
fn circles_match_and_overlapping_circles_are_rejected() {
    check("packing_circles_26", 2.635, 0.001, "def construct_packing(n):\n    return np.full((n, 2), 0.5), np.full(n, 0.1), 2.6\n");
}

#[test]
fn autocorrelation_matches_and_an_empty_step_function_is_rejected() {
    check("autocorrelation_sidon", 1.5032, 0.00005, "def search_for_best_sequence():\n    return [0.0, 0.0]\n");
}

#[test]
fn block_stacking_matches_and_a_falling_stack_is_rejected() {
    let harmonic: f64 = (2..50).map(|n| (1..=n).map(|i| 0.5 / i as f64).sum::<f64>()).sum();
    check("block_stacking", harmonic, 1e-6, "def get_positions(n):\n    return [float(2 * i) for i in range(n)]\n");
}

#[test]
fn beat_the_average_matches_and_a_wrong_length_is_rejected() {
    check("beat_the_average_game", 0.3889526195239618, 1e-9, "def search_for_best_sequence(n):\n    return np.ones(3)\n");
}

#[test]
fn turan_matches_and_a_short_sequence_is_rejected() {
    check("turan_tetrahedron", 5.0 / 9.0, 1e-9, "def search_for_best_sequence(length, k):\n    return np.zeros(2), np.ones(k)\n");
}

#[test]
fn kakeya_matches_and_a_set_without_lines_is_rejected() {
    check("finite_field_kakeya", 697.0, 0.0, "def search_for_best_construction(p, d):\n    return np.zeros((1, 3), dtype=np.int64)\n");
}

#[test]
fn the_index_covers_every_page_and_splits_by_hash() {
    let index = json(&root().join("index.json"));
    let problems = index["problems"].as_array().unwrap();
    let mut pages = std::collections::BTreeSet::new();
    for p in problems {
        let name = p["name"].as_str().unwrap();
        pages.extend(p["pages"].as_array().unwrap().iter().map(|v| v.as_u64().unwrap()));
        // sha256(name) even = dev: the last byte of the digest decides.
        let split = if sha2_last_byte(name) % 2 == 0 { "dev" } else { "test" };
        assert_eq!(p["split"], split, "{name}");
        if p["notebook"].is_null() {
            assert_eq!(p["status"], "no-notebook", "{name}");
            continue;
        }
        for f in ["problem.md", "evaluator.py", "seed.py", "baseline.json"] {
            assert!(root().join(name).join(f).is_file(), "{name}/{f}");
        }
        let base = json(&root().join(name).join("baseline.json"));
        // "ok" and "ok-reconstructed" are the two ways to reproduce the stated value.
        let reproduced = p["status"] == "ok" || p["status"] == "ok-reconstructed";
        assert_eq!(reproduced, base["reproduces"] == true, "{name}: {p}");
    }
    assert_eq!(pages, (1..=67).collect());
}

fn sha2_last_byte(name: &str) -> u8 {
    let out = Command::new("python").args(["-c", "import hashlib,sys;print(hashlib.sha256(sys.argv[1].encode()).digest()[-1])", name]).output().expect("python is needed");
    String::from_utf8_lossy(&out.stdout).trim().parse().unwrap()
}

/// The documented statuses; a status may carry a reason in brackets after its name.
const STATUSES: [&str; 6] = ["ok", "ok-reconstructed", "evaluator-mismatch", "failed", "needs-dependency", "no-notebook"];

fn category(status: &str) -> &str {
    status.split(" (").next().unwrap()
}

fn problems() -> Vec<Value> {
    json(&root().join("index.json"))["problems"].as_array().unwrap().clone()
}

fn baseline(name: &str) -> Value {
    json(&root().join(name).join("baseline.json"))
}

#[test]
fn arithmetic_kakeya_has_the_value_its_notebook_states() {
    let b = baseline("arithmetic_kakeya");
    assert_eq!(b["alphaevolve_reported"], "1.668");
    assert!(b["reported_where"].as_str().unwrap().contains("notebook cell 5"), "{b}");
    assert!(b["alphaevolve_reported_all"].as_array().unwrap().iter().any(|v| v["value"] == "1.668"));
    let p = problems().into_iter().find(|p| p["name"] == "arithmetic_kakeya").unwrap();
    let status = p["status"].as_str().unwrap();
    assert!(!status.contains("no AlphaEvolve value is stated"), "{status}");
    // 1.668 is a lower bound for four slopes; the program's 1.1124 is below it.
    assert_eq!(status, "evaluator-mismatch");
    assert!(b["mismatch_reason"].as_str().unwrap().contains("4-slope"));
    assert_eq!(p["status_json_class"], "world_record");
}

#[test]
fn ok_means_alphaevolves_own_program_and_reconstructions_have_their_own_status() {
    for p in problems() {
        let name = p["name"].as_str().unwrap();
        if p["notebook"].is_null() {
            continue;
        }
        let b = baseline(name);
        match p["status"].as_str().unwrap() {
            "ok" => {
                assert_eq!(b["best_origin"], "notebook", "{name}");
                assert_eq!(b["reproduces"], true, "{name}");
                assert!(!b["alphaevolve_reported"].is_null(), "{name}");
            }
            "ok-reconstructed" => {
                assert!(b["best_origin"].as_str().unwrap().starts_with("reconstructed by throng"), "{name}");
                assert_eq!(b["reproduces"], true, "{name}");
            }
            _ => {}
        }
    }
    for name in ["smale_problem", "turan_tetrahedron", "erdos_squarefree"] {
        let p = problems().into_iter().find(|p| p["name"] == name).unwrap();
        assert_eq!(p["status"], "ok-reconstructed", "{name}");
    }
}

#[test]
fn every_status_is_documented_and_the_summary_counts_them() {
    let index = json(&root().join("index.json"));
    let list = problems();
    let mut counts = std::collections::BTreeMap::<String, u64>::new();
    for p in &list {
        let status = p["status"].as_str().unwrap();
        assert!(STATUSES.contains(&category(status)), "{}: {status}", p["name"]);
        *counts.entry(category(status).to_string()).or_default() += 1;
        let class = &p["status_json_class"];
        assert!(class.is_null() || ["world_record", "former_record", "worse_than_record", "matched_optimal"].contains(&class.as_str().unwrap()), "{}: {class}", p["name"]);
    }
    let summary = &index["summary"];
    assert_eq!(summary["total"].as_u64().unwrap(), list.len() as u64);
    let by_status = summary["by_status"].as_object().unwrap();
    assert_eq!(by_status.values().map(|v| v.as_u64().unwrap()).sum::<u64>(), list.len() as u64);
    for (status, n) in &counts {
        assert_eq!(by_status[status].as_u64().unwrap(), *n, "{status}");
    }
    for status in STATUSES {
        assert!(index["status_meanings"][status].is_string(), "{status} is not explained");
    }
}

#[test]
fn status_json_classes_follow_the_repository_for_known_pages() {
    let class = |name: &str| problems().into_iter().find(|p| p["name"] == name).unwrap()["status_json_class"].clone();
    assert_eq!(class("autocorrelation_sidon"), "world_record");
    assert_eq!(class("autocorrelation_l2"), "former_record");
    assert_eq!(class("uncertainty_principle"), "worse_than_record");
    assert_eq!(class("block_stacking"), "matched_optimal");
    assert!(class("smale_problem").is_null());
}

#[test]
fn the_four_old_mismatches_each_say_why_and_state_their_source() {
    for name in ["autocorrelation_l2", "packing_circles_32", "uncertainty_principle", "equidistant_points"] {
        let b = baseline(name);
        assert!(b["mismatch_reason"].as_str().unwrap().len() > 40, "{name}");
        assert!(!b["alphaevolve_reported_all"].as_array().unwrap().is_empty(), "{name}");
    }
    // The page and the notebook state different values for the second autocorrelation inequality.
    let b = baseline("autocorrelation_l2");
    let all: Vec<&str> = b["alphaevolve_reported_all"].as_array().unwrap().iter().map(|v| v["value"].as_str().unwrap()).collect();
    assert_eq!(all, ["0.8962", "0.961"]);
    assert_eq!(b["alphaevolve_reported"], "0.961");
    let sidon = baseline("autocorrelation_sidon");
    let all: Vec<&str> = sidon["alphaevolve_reported_all"].as_array().unwrap().iter().map(|v| v["value"].as_str().unwrap()).collect();
    assert!(all.contains(&"1.5053") && all.contains(&"1.5032"), "{all:?}");
    assert!(sidon["reported_pick_reason"].as_str().unwrap().contains("cell 60"));
}
