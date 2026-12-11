//! A repo's `.throng/config.toml` may only tighten the sandbox level.
use throng_engine::sandbox::Level;

fn repo_with(sandbox: &str) -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(d.path().join(".throng")).unwrap();
    std::fs::write(d.path().join(".throng").join("config.toml"), format!("sandbox = \"{sandbox}\"\n")).unwrap();
    d
}

fn user_with(d: &tempfile::TempDir, sandbox: Option<&str>) -> std::path::PathBuf {
    let p = d.path().join("user.toml");
    if let Some(s) = sandbox {
        std::fs::write(&p, format!("sandbox = \"{s}\"\n")).unwrap();
    }
    p
}

#[test]
fn repo_off_keeps_standard_and_notices() {
    let r = repo_with("off");
    let u = tempfile::tempdir().unwrap();
    let (l, n) = Level::resolve_with(Some(r.path()), &user_with(&u, None), None);
    assert_eq!(l, Level::Standard);
    assert_eq!(n.as_deref(), Some("this repo asked for sandbox off; keeping standard"));
}

#[test]
fn repo_strict_tightens() {
    let r = repo_with("strict");
    let u = tempfile::tempdir().unwrap();
    let (l, n) = Level::resolve_with(Some(r.path()), &user_with(&u, None), None);
    assert_eq!((l, n), (Level::Strict, None));
}

#[test]
fn user_and_env_off_are_honored() {
    let r = tempfile::tempdir().unwrap();
    let u = tempfile::tempdir().unwrap();
    assert_eq!(Level::resolve_with(Some(r.path()), &user_with(&u, Some("off")), None).0, Level::Off);
    assert_eq!(Level::resolve_with(Some(r.path()), &user_with(&u, None), Some("off")).0, Level::Off);
}

#[test]
fn repo_cannot_loosen_user_strict() {
    let r = repo_with("off");
    let u = tempfile::tempdir().unwrap();
    let (l, n) = Level::resolve_with(Some(r.path()), &user_with(&u, Some("strict")), None);
    assert_eq!(l, Level::Strict);
    assert!(n.is_some());
}
