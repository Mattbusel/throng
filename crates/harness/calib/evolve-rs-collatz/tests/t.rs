use calib::solve;
#[test]
fn evaluator() {
    let cases = [(1u64, 0u64), (2, 1), (3, 7), (6, 8), (27, 111), (97, 118), (871, 178)];
    let score = cases.iter().filter(|(n, want)| solve(*n) == *want).count() as f64 / cases.len() as f64;
    assert!(score >= 1.0, "score {score}");
}
