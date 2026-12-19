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

fn tree(files: &[(&str, &str)]) -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    for (n, c) in files {
        let p = d.path().join(n);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, c).unwrap();
    }
    d
}

/// Django's shape: a package.json whose test script lints JavaScript, and
/// Python's own runner in tests/runtests.py. The runner is the check.
#[test]
fn python_repo_with_a_package_json_uses_its_own_runner() {
    let d = tree(&[
        ("package.json", r#"{"scripts":{"test":"eslint ."}}"#),
        ("setup.py", "from setuptools import setup\nsetup()\n"),
        ("tests/runtests.py", "import sys\n"),
        ("tests/test_sqlite.py", "DATABASES = {}\n"),
        ("tests/basic/tests.py", "import unittest\n"),
        ("pkg/__init__.py", ""),
        ("pkg/models.py", ""),
        ("pkg/static/admin.js", ""),
    ]);
    let p = detect_profiles(d.path());
    assert_eq!(get(&p, "test").program, "python tests/runtests.py --settings=test_sqlite --parallel 1");
    assert!(p.iter().all(|p| !p.program.starts_with("npm")), "{:?}", cmds(&p));
    // A JavaScript project with a stray setup.py stays a node project.
    let js = tree(&[("package.json", r#"{"scripts":{"test":"jest"}}"#), ("setup.py", ""), ("a.js", ""), ("b.ts", ""), ("c.js", "")]);
    assert_eq!(detect_profiles(js.path())[0].program, "npm run test --silent");
}

/// SymPy's shape: bin/test is a Python script and the runner.
#[test]
fn sympy_bin_test_is_the_runner() {
    let d = tree(&[("setup.py", ""), ("bin/test", "#!/usr/bin/env python\nimport sys\n"), ("pkg/tests/test_a.py", "def test_a():\n    assert True\n")]);
    assert_eq!(detect_profiles(d.path())[0].program, "python bin/test");
    // A shell bin/test is not a Python runner.
    let sh = tree(&[("setup.py", ""), ("bin/test", "#!/bin/sh\nexit 0\n"), ("pytest.ini", "")]);
    assert_eq!(detect_profiles(sh.path())[0].program, "python -m pytest -q");
}

/// A project configured for pytest keeps pytest, installed or not: when it is
/// missing the check says so instead of silently running nothing.
#[test]
fn pytest_configured_projects_keep_pytest() {
    for marker in [("pytest.ini", "[pytest]\n"), ("conftest.py", ""), ("pyproject.toml", "[tool.pytest.ini_options]\n")] {
        let d = tree(&[marker, ("tests/test_a.py", "import unittest\n")]);
        assert_eq!(detect_profiles(d.path())[0].program, "python -m pytest -q", "{}", marker.0);
    }
    let d = tree(&[("setup.py", ""), ("tests/test_a.py", "import pytest\n\ndef test_a():\n    assert True\n")]);
    assert_eq!(detect_profiles(d.path())[0].program, "python -m pytest -q");
}

/// More than MAX_SUITE_FILES test files: no routine check, and a reason.
#[test]
fn a_large_python_suite_gets_no_routine_check() {
    let d = tree(&[("setup.py", ""), ("tests/runtests.py", ""), ("Makefile", "test:\n\tpython tests/runtests.py\n"), ("pyproject.toml", "[tool.ruff]\n")]);
    for i in 0..=MAX_SUITE_FILES {
        let p = d.path().join("tests").join(format!("app{}", i / 50)).join(format!("test_{i}.py"));
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, "").unwrap();
    }
    // No profile at all: not `make test` (the same suite), not a lone lint profile as the default check.
    assert!(detect_profiles(d.path()).is_empty(), "{:?}", cmds(&detect_profiles(d.path())));
    let why = large_suite(d.path()).unwrap();
    assert!(why.contains("python tests/runtests.py --parallel 1") && why.contains("too large"), "{why}");
    let small = tree(&[("setup.py", ""), ("tests/runtests.py", ""), ("tests/test_a.py", "")]);
    assert!(large_suite(small.path()).is_none());
}

#[test]
fn parses_unittest_and_sympy() {
    let c = parse_counts("........\nRan 72 tests in 1.234s\n\nOK (skipped=2)\n").unwrap();
    assert_eq!((c.passed, c.failed, c.ignored), (70, 0, 2));
    let c = parse_counts("Ran 5 tests in 0.01s\n\nFAILED (failures=1, errors=2)\n").unwrap();
    assert_eq!((c.passed, c.failed), (2, 3));
    let c = parse_counts("sympy/core/tests/test_a.py[4] ....  [OK]\n\n===== tests finished: 4 passed, in 0.10 seconds =====\n").unwrap();
    assert_eq!((c.passed, c.failed), (4, 0));
    let c = parse_counts("== tests finished: 3 passed, 1 failed, 1 exceptions, in 0.2 seconds ==\n").unwrap();
    assert_eq!((c.passed, c.failed), (3, 2));
}

/// The main check is the profile named "test", configured or detected,
/// never the alphabetically first one; lint, build and typecheck never are.
#[test]
fn the_main_check_is_the_test_profile_never_lint() {
    let d = dir(&[("throng.toml", "[check.lint]\nrun = \"ruff check .\"\n\n[check.build]\nrun = \"make\"\n\n[check.test]\nrun = \"pytest -q\"\n\n[check.fmt]\nrun = \"black --check .\"\n")]);
    let p = generic_profiles(d.path(), false);
    assert_eq!(p[0].name, "test", "{:?}", cmds(&p));
    assert_eq!(throng_engine::main_profile(&p), Some("test"));
    // Only lint, build and typecheck (configured): no main check.
    let d = dir(&[("throng.toml", "[check.lint]\nrun = \"ruff check .\"\n\n[check.typecheck]\nrun = \"mypy .\"\n")]);
    assert_eq!(throng_engine::main_profile(&generic_profiles(d.path(), false)), None);
    // A node project with lint, typecheck and build scripts but no test script: none either.
    let d = dir(&[("package.json", r#"{"scripts":{"lint":"eslint .","typecheck":"tsc --noEmit","build":"tsc"}}"#)]);
    let p = detect_profiles(d.path());
    assert!(!p.is_empty());
    assert_eq!(throng_engine::main_profile(&p), None, "{:?}", cmds(&p));
    // A test check under another name still is one.
    let d = dir(&[("throng.toml", "[check.lint]\nrun = \"ruff check .\"\n\n[check.unit]\nrun = \"pytest -q\"\n")]);
    assert_eq!(throng_engine::main_profile(&generic_profiles(d.path(), false)), Some("unit"));
    // A linter named for its tool, or a lint kind with a suffix, is not a test either.
    for lint_only in [
        "[check.ruff]\nrun = \"ruff check .\"\n",
        "[check.mypy]\nrun = \"mypy .\"\n\n[check.eslint]\nrun = \"eslint .\"\n",
        "[check.lint-py]\nrun = \"ruff check .\"\n\n[check.typecheck_web]\nrun = \"tsc --noEmit\"\n",
        "[check.Lint]\nrun = \"ruff check .\"\n\n[check.pre-commit]\nrun = \"pre-commit run -a\"\n",
    ] {
        let d = dir(&[("throng.toml", lint_only)]);
        assert_eq!(throng_engine::main_profile(&generic_profiles(d.path(), false)), None, "{lint_only}");
    }
    assert!(!throng_engine::is_non_test_profile("unit") && !throng_engine::is_non_test_profile("test-integration") && !throng_engine::is_non_test_profile("check"));
}
