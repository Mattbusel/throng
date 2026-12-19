//! cross-platform F6: detected Python checks run the interpreter the machine
//! has. With only `python3` on PATH (stock macOS, Debian without
//! python-is-python3), detection uses `python3`, not a `python` that is not
//! there. Its own test binary: it replaces PATH for the whole process.

#[cfg(unix)]
#[test]
fn only_python3_on_path() {
    let Some(real) = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).map(|d| d.join("python3")).find(|p| p.is_file()) else {
        assert!(std::env::var_os("CI").is_none(), "CI must have python3");
        println!("skipped: no python3 on PATH");
        return;
    };
    let bin = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(&real, bin.path().join("python3")).unwrap();
    std::env::set_var("PATH", bin.path());
    assert_eq!(throng_engine::detect::python_cmd(), "python3");
    let repo = tempfile::tempdir().unwrap();
    std::fs::write(repo.path().join("pytest.ini"), "[pytest]\n").unwrap();
    let p = throng_engine::detect::detect_profiles(repo.path());
    assert_eq!(p[0].program, "python3 -m pytest -q");
    std::fs::create_dir_all(repo.path().join("tests")).unwrap();
    std::fs::write(repo.path().join("tests").join("runtests.py"), "").unwrap();
    assert!(throng_engine::detect::detect_profiles(repo.path())[0].program.starts_with("python3 tests/runtests.py"));
}
