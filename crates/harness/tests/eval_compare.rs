//! `throng eval compare` over two hand-built output folders.

use std::path::Path;
use throng_harness::eval::report::compare;
use throng_harness::eval::runner::{Metrics, Row};

fn row(arm: &str, task: usize, pass: u8, answered: u8, cost: f64, latency_s: f64) -> Row {
    Row {
        run_id: "r".into(),
        suite: "s".into(),
        task: format!("t{task}"),
        arm: arm.into(),
        trial: 0,
        models: vec!["script/m".into()],
        metrics: Metrics { pass, score: pass as f64, calls: 1, tokens_in: 10, tokens_out: 1, cost_usd: cost, latency_s, answered, ..Default::default() },
        output_file: String::new(),
        output_blake3: String::new(),
        rescore_command: String::new(),
        commit: String::new(),
        failure: None,
    }
}

fn write(dir: &Path, rows: &[Row], models: &[&str]) {
    std::fs::create_dir_all(dir).unwrap();
    let text: String = rows.iter().map(|r| serde_json::to_string(r).unwrap() + "\n").collect();
    std::fs::write(dir.join("results.jsonl"), text).unwrap();
    let info = serde_json::json!({
        "run_id": "r", "suite": "s", "suite_version": "1", "suite_hash": "h", "arms": [rows[0].arm],
        "models": models, "trials": 1, "budget_calls": null, "budget_tokens": null,
        "max_output_tokens": 100, "parallel": 1, "seed": 0, "throng_version": "0", "commit": "c",
        "start": 0, "end": null
    });
    std::fs::write(dir.join("run.json"), info.to_string()).unwrap();
}

#[test]
fn compare_two_folders() {
    let tmp = tempfile::tempdir().unwrap();
    let (a, b) = (tmp.path().join("a"), tmp.path().join("b"));
    let ra = vec![row("single", 0, 1, 1, 1.0, 1.0), row("single", 1, 1, 1, 1.0, 2.0), row("single", 2, 0, 1, 1.0, 3.0), row("single", 3, 0, 0, 1.0, 4.0)];
    let rb = vec![row("sc:3", 0, 0, 1, 0.5, 1.0), row("sc:3", 1, 1, 1, 0.5, 1.0), row("sc:3", 2, 1, 1, 0.5, 1.0), row("sc:3", 3, 1, 1, 0.5, 1.0)];
    write(&a, &ra, &["x/one", "x/two"]);
    write(&b, &rb, &["y/m"]);
    let md = compare(&[a, b]).unwrap();
    assert!(md.contains("| single [x/one,x/two] | 4 | 2 | 50.0% | 3 | 1/3 (33.3%) | 1.000000 | 2.000000 | 2.00 |"), "{md}");
    assert!(md.contains("| sc:3 [y/m] | 4 | 3 | 75.0% | 4 | 1/4 (25.0%) | 0.500000 | 0.666667 | 1.00 |"), "{md}");
    assert!(md.contains("## Paired vs single [x/one,x/two]"), "{md}");
    assert!(md.contains("| sc:3 [y/m] | 4 | 2/3 | 2/1 | 1.0000 | 1/3 (33.3%) / 1/4 (25.0%) | 1.000000 / 0.500000 | 2.000000 / 0.666667 |"), "{md}");
}
