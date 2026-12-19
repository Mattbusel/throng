//! THRONG_DETECT_CHECKS=0 turns check detection off: only throng.toml
//! checks remain. Its own test binary, because it sets an environment
//! variable for the whole process.

use throng_engine::generic_profiles;

#[test]
fn detection_off_leaves_only_configured_checks() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("package.json"), r#"{"scripts":{"test":"jest"}}"#).unwrap();
    assert_eq!(generic_profiles(d.path(), false).len(), 1);
    std::env::set_var("THRONG_DETECT_CHECKS", "0");
    assert!(generic_profiles(d.path(), false).is_empty());
    std::fs::write(d.path().join("throng.toml"), "[check.test]\nrun = \"echo hi\"\n").unwrap();
    assert_eq!(generic_profiles(d.path(), false)[0].program, "echo hi");
    std::env::remove_var("THRONG_DETECT_CHECKS");
}
