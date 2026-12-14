use throng_engine::detect::*;
use throng_engine::{generic_profiles, Profile};

fn dir(files: &[(&str, &str)]) -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    for (n, c) in files {
        std::fs::write(d.path().join(n), c).unwrap();
    }
    d
}
fn cmds(p: &[Profile]) -> Vec<(String, String)> {
    p.iter().map(|p| (p.name.clone(), p.program.clone())).collect()
}
fn get<'a>(p: &'a [Profile], n: &str) -> &'a Profile {
    p.iter().find(|p| p.name == n).unwrap_or_else(|| panic!("no profile {n}"))
}

#[test]
fn node_scripts_and_package_manager() {
    let pj = r#"{"scripts":{"build":"tsc","test":"jest","lint":"eslint .","typecheck":"tsc --noEmit"}}"#;
    let d = dir(&[("package.json", pj)]);
    let p = detect_profiles(d.path());
    assert_eq!(p[0].name, "test");
    assert_eq!(get(&p, "test").program, "npm run test --silent");
    assert_eq!(get(&p, "lint").program, "npm run lint --silent");
    assert_eq!(get(&p, "typecheck").program, "npm run typecheck --silent");
    assert_eq!(get(&p, "build").program, "npm run build --silent");
    assert!(get(&p, "test").inputs.iter().any(|i| i == "package.json"));
    assert!(get(&p, "test").inputs.iter().any(|i| i == "**/*.ts"));
    for (lock, pm) in [("pnpm-lock.yaml", "pnpm"), ("yarn.lock", "yarn"), ("bun.lockb", "bun"), ("bun.lock", "bun")] {
        let d = dir(&[("package.json", pj), (lock, "")]);
        assert!(detect_profiles(d.path())[0].program.starts_with(pm), "{lock}");
    }
}

#[test]
fn npm_placeholder_test_is_skipped() {
    let pj = r#"{"scripts":{"test":"echo \"Error: no test specified\" && exit 1","build":"x"}}"#;
    let d = dir(&[("package.json", pj)]);
    let p = detect_profiles(d.path());
    assert_eq!(cmds(&p).iter().map(|c| c.0.as_str()).collect::<Vec<_>>(), vec!["build"]);
}

#[test]
fn python_variants() {
    let d = dir(&[("pyproject.toml", "[project]\nname='x'\n")]);
    let p = detect_profiles(d.path());
    assert_eq!(cmds(&p), vec![("test".into(), "python -m pytest -q".into())]);
    assert!(p[0].inputs.iter().any(|i| i == "**/*.py"));
    let d = dir(&[("pyproject.toml", "[tool.ruff]\nline-length=100\n"), ("uv.lock", "")]);
    let p = detect_profiles(d.path());
    assert_eq!(get(&p, "test").program, "uv run pytest -q");
    assert_eq!(get(&p, "lint").program, "ruff check .");
    let d = dir(&[("pytest.ini", ""), ("poetry.lock", "")]);
    assert_eq!(detect_profiles(d.path())[0].program, "poetry run pytest -q");
}

#[test]
fn go_java_dotnet_ruby_make() {
    let d = dir(&[("go.mod", "module x\n")]);
    let p = detect_profiles(d.path());
    assert_eq!(p[0].program, "go test ./...");
    assert_eq!(get(&p, "check").program, "go vet ./...");
    assert_eq!(get(&p, "build").program, "go build ./...");
    assert!(p[0].inputs.iter().any(|i| i == "**/*.go"));

    assert_eq!(detect_profiles(dir(&[("pom.xml", "")]).path())[0].program, "mvn -q test");
    assert_eq!(detect_profiles(dir(&[("build.gradle", "")]).path())[0].program, "gradle test -q");
    assert_eq!(detect_profiles(dir(&[("build.gradle.kts", ""), ("gradlew", "")]).path())[0].program, "./gradlew test -q");
    assert_eq!(detect_profiles(dir(&[("app.csproj", "")]).path())[0].program, "dotnet test");
    assert_eq!(detect_profiles(dir(&[("x.sln", "")]).path())[0].program, "dotnet test");

    let d = dir(&[("Gemfile", "")]);
    assert!(detect_profiles(d.path()).is_empty());
    std::fs::create_dir(d.path().join("spec")).unwrap();
    assert_eq!(detect_profiles(d.path())[0].program, "bundle exec rspec");
    let d = dir(&[("Gemfile", "")]);
    std::fs::create_dir(d.path().join("test")).unwrap();
    assert_eq!(detect_profiles(d.path())[0].program, "bundle exec rake test");

    let d = dir(&[("Makefile", "all:\n\techo\n\ntest:\n\techo ok\n")]);
    assert_eq!(detect_profiles(d.path())[0].program, "make test");
    assert!(detect_profiles(dir(&[("Makefile", "all:\n\techo\n")]).path()).is_empty());
    assert!(detect_profiles(dir(&[("README.md", "")]).path()).is_empty());
}

#[test]
fn throng_toml_overrides_detection() {
    let d = dir(&[("package.json", r#"{"scripts":{"test":"jest"}}"#), ("throng.toml", "[check.test]\nrun = \"echo hi\"\n")]);
    let p = generic_profiles(d.path(), false);
    assert_eq!(cmds(&p), vec![("test".into(), "echo hi".into())]);
    let d = dir(&[("package.json", r#"{"scripts":{"test":"jest"}}"#)]);
    assert_eq!(generic_profiles(d.path(), false)[0].program, "npm run test --silent");
    assert!(generic_profiles(d.path(), true).is_empty());
}

#[test]
fn parses_pytest() {
    let c = parse_pytest_counts("....F\n=== 3 passed, 1 failed, 2 skipped in 0.52s ===\n").unwrap();
    assert_eq!((c.passed, c.failed, c.ignored), (3, 1, 2));
    let c = parse_counts("5 passed in 0.01s\n").unwrap();
    assert_eq!((c.passed, c.failed), (5, 0));
    assert!(parse_pytest_counts("nothing here").is_none());
}

#[test]
fn parses_go() {
    let c = parse_go_counts("ok  \tx/a\t0.1s\nFAIL\tx/b\t0.2s\nFAIL\nok  \tx/c\t(cached)\n").unwrap();
    assert_eq!((c.passed, c.failed), (2, 1));
    assert!(parse_go_counts("?   \tx\t[no test files]\n").is_none());
}

#[test]
fn parses_jest_and_vitest() {
    let c = parse_jest_counts("Tests:       1 failed, 4 passed, 5 total\n").unwrap();
    assert_eq!((c.passed, c.failed), (4, 1));
    let c = parse_jest_counts(" Tests  1 failed | 4 passed | 2 skipped (7)\n").unwrap();
    assert_eq!((c.passed, c.failed, c.ignored), (4, 1, 2));
    // vitest's colored summary, as it prints it through `npm run test`.
    let c = parse_counts("\x1b[2m      Tests \x1b[22m \x1b[1m\x1b[32m1 passed\x1b[39m\x1b[22m\x1b[90m (1)\x1b[39m\n").unwrap();
    assert_eq!((c.passed, c.failed), (1, 0));
    assert_eq!(strip_ansi("a\x1b[1;32mb\x1b[0m\x1b]8;;http://x\x07c"), "abc");
}

#[test]
fn bare_pytest_files_are_detected() {
    let d = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(d.path().join("tests")).unwrap();
    std::fs::write(d.path().join("tests/test_add.py"), "def test_add():\n    assert 1 + 1 == 2\n").unwrap();
    std::fs::write(d.path().join("add.py"), "").unwrap();
    assert_eq!(get(&detect_profiles(d.path()), "test").program, "python -m pytest -q");
    let none = dir(&[("main.py", "print(1)")]);
    assert!(detect_profiles(none.path()).is_empty());
}
