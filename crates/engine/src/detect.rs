//! Zero-configuration profiles for non-Rust projects.
//!
//! Used only when there is no Cargo.toml and no `throng.toml` check; a
//! `throng.toml` entry always wins.

use crate::rust::TestCounts;
use crate::Profile;
use std::path::Path;

const NPM_PLACEHOLDER: &str = "echo \"Error: no test specified\" && exit 1";

fn prof(name: &str, cmd: impl Into<String>, inputs: &[&str], extra: &[&str]) -> Profile {
    let mut i: Vec<String> = inputs.iter().map(|s| s.to_string()).collect();
    i.extend(extra.iter().map(|s| s.to_string()));
    Profile { name: name.into(), program: cmd.into(), args: vec![], inputs: i, rust_test: false }
}

/// Detect profiles for the project at `root`. The first profile is "test"
/// when one exists. Returns an empty list when nothing is recognised.
pub fn detect_profiles(root: &Path) -> Vec<Profile> {
    let has = |n: &str| root.join(n).exists();
    let mut v = if has("package.json") {
        node(root)
    } else if ["pyproject.toml", "setup.py", "setup.cfg", "tox.ini", "pytest.ini", "conftest.py"].iter().any(|f| has(f)) || has_pytest_files(root) {
        python(root)
    } else if has("go.mod") {
        go()
    } else if has("pom.xml") {
        vec![prof("test", "mvn -q test", &["pom.xml", "**/*.java", "**/*.kt", "**/*.xml", "**/*.properties"], &[])]
    } else if has("build.gradle") || has("build.gradle.kts") {
        let cmd = if has("gradlew") || has("gradlew.bat") { "./gradlew test -q" } else { "gradle test -q" };
        vec![prof("test", cmd, &["build.gradle", "build.gradle.kts", "settings.gradle", "settings.gradle.kts", "gradle.properties", "**/*.java", "**/*.kt"], &[])]
    } else if has_ext(root, &["sln", "csproj"]) {
        vec![prof("test", "dotnet test", &["**/*.sln", "**/*.csproj", "**/*.cs", "**/*.fs", "**/*.props", "**/*.targets"], &[])]
    } else if has("Gemfile") && (root.join("spec").is_dir() || root.join("test").is_dir()) {
        let cmd = if root.join("spec").is_dir() { "bundle exec rspec" } else { "bundle exec rake test" };
        vec![prof("test", cmd, &["Gemfile", "Gemfile.lock", "**/*.rb", "**/*.gemspec", "Rakefile"], &[])]
    } else {
        vec![]
    };
    if v.is_empty() && makefile_has_test(root) {
        v.push(prof("test", "make test", &["Makefile", "makefile", "GNUmakefile", "**/*"], &[]));
    }
    // "test" first, stable otherwise.
    v.sort_by_key(|p| p.name != "test");
    v
}

/// pytest-style test files (`test_*.py`, `*_test.py`) at the root or in `tests/`.
fn has_pytest_files(root: &Path) -> bool {
    let is_test = |n: &str| n.ends_with(".py") && (n.starts_with("test_") || n.ends_with("_test.py"));
    [root.to_path_buf(), root.join("tests"), root.join("test")]
        .iter()
        .any(|d| std::fs::read_dir(d).map(|rd| rd.flatten().any(|e| is_test(&e.file_name().to_string_lossy()))).unwrap_or(false))
}

fn has_ext(root: &Path, exts: &[&str]) -> bool {
    std::fs::read_dir(root).map(|rd| rd.flatten().any(|e| e.path().extension().and_then(|x| x.to_str()).map(|x| exts.iter().any(|w| x.eq_ignore_ascii_case(w))).unwrap_or(false))).unwrap_or(false)
}

fn makefile_has_test(root: &Path) -> bool {
    ["Makefile", "makefile", "GNUmakefile"]
        .iter()
        .any(|f| std::fs::read_to_string(root.join(f)).map(|t| t.lines().any(|l| l.trim_end() == "test:" || l.starts_with("test:") && !l.starts_with("test:="))).unwrap_or(false))
}

fn node(root: &Path) -> Vec<Profile> {
    let has = |n: &str| root.join(n).exists();
    let pm = if has("pnpm-lock.yaml") {
        "pnpm"
    } else if has("yarn.lock") {
        "yarn"
    } else if has("bun.lockb") || has("bun.lock") {
        "bun"
    } else {
        "npm"
    };
    let scripts = std::fs::read_to_string(root.join("package.json"))
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .and_then(|j| j.get("scripts").cloned())
        .and_then(|s| s.as_object().cloned())
        .unwrap_or_default();
    let inputs = [
        "package.json",
        "pnpm-lock.yaml",
        "yarn.lock",
        "bun.lockb",
        "bun.lock",
        "package-lock.json",
        "tsconfig*.json",
        "**/*.js",
        "**/*.jsx",
        "**/*.mjs",
        "**/*.cjs",
        "**/*.ts",
        "**/*.tsx",
        "**/*.json",
        "**/*.vue",
        "**/*.svelte",
    ];
    let mut out = vec![];
    for (name, script) in [("test", "test"), ("lint", "lint"), ("typecheck", "typecheck"), ("build", "build")] {
        let Some(body) = scripts.get(script).and_then(|s| s.as_str()) else { continue };
        if script == "test" && body.trim() == NPM_PLACEHOLDER {
            continue;
        }
        let cmd = match pm {
            "yarn" => format!("yarn run {script} --silent"),
            _ => format!("{pm} run {script} --silent"),
        };
        out.push(prof(name, cmd, &inputs, &[]));
    }
    out
}

fn python(root: &Path) -> Vec<Profile> {
    let has = |n: &str| root.join(n).exists();
    let py = ["pyproject.toml", "setup.py", "setup.cfg", "tox.ini", "pytest.ini", "requirements*.txt", "uv.lock", "poetry.lock", "**/*.py", "conftest.py"];
    let test = if has("uv.lock") {
        "uv run pytest -q"
    } else if has("poetry.lock") {
        "poetry run pytest -q"
    } else {
        "python -m pytest -q"
    };
    let mut v = vec![prof("test", test, &py, &[])];
    let pyproject = std::fs::read_to_string(root.join("pyproject.toml")).unwrap_or_default();
    if pyproject.contains("[tool.ruff") || has("ruff.toml") || has(".ruff.toml") {
        v.push(prof("lint", "ruff check .", &py, &["ruff.toml", ".ruff.toml"]));
    }
    v
}

fn go() -> Vec<Profile> {
    let i = ["go.mod", "go.sum", "go.work", "**/*.go"];
    vec![prof("test", "go test ./...", &i, &[]), prof("check", "go vet ./...", &i, &[]), prof("build", "go build ./...", &i, &[])]
}

// ---- output parsing ----

fn num_before(part: &str, label: &str) -> Option<u32> {
    let mut it = part.split_whitespace();
    let n: u32 = it.next()?.parse().ok()?;
    (it.next()? == label).then_some(n)
}

/// pytest summary: `== 3 passed, 1 failed, 2 skipped in 0.12s ==`.
pub fn parse_pytest_counts(out: &str) -> Option<TestCounts> {
    let mut found = None;
    for line in out.lines() {
        let l = line.trim().trim_matches('=').trim();
        let body = match l.rfind(" in ") {
            Some(i) if l[i + 4..].trim_start().starts_with(|c: char| c.is_ascii_digit()) => &l[..i],
            _ => continue,
        };
        let mut c = TestCounts::default();
        let mut any = false;
        for part in body.split(',') {
            let part = part.trim();
            for (label, slot) in [("passed", 0), ("failed", 1), ("error", 1), ("errors", 1), ("skipped", 2), ("deselected", 3), ("xfailed", 2), ("xpassed", 0)] {
                if let Some(n) = num_before(part, label) {
                    any = true;
                    match slot {
                        0 => c.passed += n,
                        1 => c.failed += n,
                        2 => c.ignored += n,
                        _ => c.filtered += n,
                    }
                }
            }
        }
        if any {
            found = Some(c);
        }
    }
    found
}

/// `go test`: per-package `ok  \tpkg\t0.1s` and `FAIL\tpkg\t0.1s` lines.
pub fn parse_go_counts(out: &str) -> Option<TestCounts> {
    let mut c = TestCounts::default();
    let mut any = false;
    for line in out.lines() {
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.len() < 2 {
            continue;
        }
        match f[0] {
            "ok" => {
                c.passed += 1;
                any = true;
            }
            "FAIL" if f[1] != "[build" && !f[1].starts_with('[') && f.len() >= 3 => {
                c.failed += 1;
                any = true;
            }
            _ => {}
        }
    }
    any.then_some(c)
}

/// jest (`Tests:       1 failed, 4 passed, 5 total`) and vitest
/// (`Tests  1 failed | 4 passed (5)`) summaries.
pub fn parse_jest_counts(out: &str) -> Option<TestCounts> {
    let mut found = None;
    for line in out.lines() {
        let l = line.trim();
        let rest = if let Some(r) = l.strip_prefix("Tests:") {
            r
        } else if let Some(r) = l.strip_prefix("Tests ") {
            r
        } else {
            continue;
        };
        let mut c = TestCounts::default();
        let mut any = false;
        for part in rest.split(|ch| ch == ',' || ch == '|') {
            let part = part.trim();
            for (label, slot) in [("passed", 0), ("failed", 1), ("skipped", 2), ("todo", 2), ("pending", 2)] {
                if let Some(n) = num_before(part, label) {
                    any = true;
                    match slot {
                        0 => c.passed += n,
                        1 => c.failed += n,
                        _ => c.ignored += n,
                    }
                }
            }
        }
        if any {
            found = Some(c);
        }
    }
    found
}

/// Try every non-Rust summary format.
pub fn parse_counts(out: &str) -> Option<TestCounts> {
    // vitest and jest color their summary even when piped (FORCE_COLOR, CI
    // detection); "\x1b[32m1 passed\x1b[39m" must still count.
    let out = &strip_ansi(out);
    parse_pytest_counts(out).or_else(|| parse_jest_counts(out)).or_else(|| parse_go_counts(out))
}

/// `s` without ANSI escape sequences (CSI `ESC [ ... letter` and OSC).
pub fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c != '\x1b' {
            out.push(c);
            continue;
        }
        match it.peek() {
            Some('[') => {
                it.next();
                for d in it.by_ref() {
                    if ('@'..='~').contains(&d) {
                        break;
                    }
                }
            }
            Some(']') => {
                it.next();
                while let Some(d) = it.next() {
                    if d == '\x07' || (d == '\x1b' && it.peek() == Some(&'\\')) {
                        if d == '\x1b' {
                            it.next();
                        }
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    out
}
