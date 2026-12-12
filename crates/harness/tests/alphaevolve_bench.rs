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
        assert_eq!(p["status"] == "ok", base["reproduces"] == true, "{name}: {p}");
    }
    assert_eq!(pages, (1..=67).collect());
}

fn sha2_last_byte(name: &str) -> u8 {
    let out = Command::new("python").args(["-c", "import hashlib,sys;print(hashlib.sha256(sys.argv[1].encode()).digest()[-1])", name]).output().expect("python is needed");
    String::from_utf8_lossy(&out.stdout).trim().parse().unwrap()
}
