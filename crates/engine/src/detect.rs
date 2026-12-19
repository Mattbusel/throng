//! Zero-configuration profiles for non-Rust projects.
//!
//! Used only when there is no Cargo.toml and no `throng.toml` check; a
//! `throng.toml` entry always wins.
//!
//! Python projects get their own runner: Django's `tests/runtests.py`,
//! SymPy's `bin/test`, pytest when the project is configured for it or the
//! Python on PATH can import it, else `python -m unittest` for unittest-style
//! tests. A suite of more than [`MAX_SUITE_FILES`] test files gets no
//! routine check ([`large_suite`] says why): running it whole on every
//! change would take longer than the engine's job limit.

use crate::rust::TestCounts;
use crate::Profile;
use std::path::Path;

const NPM_PLACEHOLDER: &str = "echo \"Error: no test specified\" && exit 1";

fn prof(name: &str, cmd: impl Into<String>, inputs: &[&str], extra: &[&str]) -> Profile {
    let mut i: Vec<String> = inputs.iter().map(|s| s.to_string()).collect();
    i.extend(extra.iter().map(|s| s.to_string()));
    Profile { name: name.into(), program: cmd.into(), args: vec![], inputs: i, rust_test: false }
}

/// Python test suites with more test files than this get no routine check.
/// Measured on a SWE-bench Verified checkout of Sphinx (101 test files): its
/// whole pytest suite did not finish in the engine's 20-minute job limit on
/// Windows; Django (764) and SymPy (579) are far larger.
pub const MAX_SUITE_FILES: usize = 50;

/// Detect profiles for the project at `root`. The first profile is "test"
/// when one exists. Returns an empty list when nothing is recognised.
///
/// A repository with Python project markers and more `.py` files than
/// `.js`/`.ts` files is a Python project even when it has a `package.json`
/// (Django has one for its admin's JavaScript linting).
pub fn detect_profiles(root: &Path) -> Vec<Profile> {
    let has = |n: &str| root.join(n).exists();
    let py = python_markers(root);
    let mut python_repo = false;
    let mut v = if has("package.json") && !(py && more_python_than_js(root)) {
        node(root)
    } else if py {
        python_repo = true;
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
    // A Python repository with no routine check (its suite is too large) does
    // not fall back to `make test`, which runs the same suite.
    if v.is_empty() && !python_repo && makefile_has_test(root) {
        v.push(prof("test", "make test", &["Makefile", "makefile", "GNUmakefile", "**/*"], &[]));
    }
    // "test" first, stable otherwise.
    v.sort_by_key(|p| p.name != "test");
    v
}

/// pytest-style test files (`test_*.py`, `*_test.py`) at the root or in `tests/`.
fn has_pytest_files(root: &Path) -> bool {
    !test_files_near_root(root, 1).is_empty()
}

fn is_test_file(n: &str) -> bool {
    n.ends_with(".py") && (n.starts_with("test_") || n.ends_with("_test.py") || n == "tests.py")
}

/// Up to `max` test files at the root, in `tests/` or in `test/`.
fn test_files_near_root(root: &Path, max: usize) -> Vec<std::path::PathBuf> {
    let mut out = vec![];
    for d in [root.to_path_buf(), root.join("tests"), root.join("test")] {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        let mut names: Vec<std::path::PathBuf> = rd.flatten().map(|e| e.path()).filter(|p| p.file_name().map(|n| is_test_file(&n.to_string_lossy())).unwrap_or(false)).collect();
        names.sort();
        for p in names {
            if out.len() >= max {
                return out;
            }
            out.push(p);
        }
    }
    out
}

/// Python project markers at the root: packaging or test-runner files.
fn python_markers(root: &Path) -> bool {
    let has = |n: &str| root.join(n).exists();
    ["pyproject.toml", "setup.py", "setup.cfg", "tox.ini", "pytest.ini", "conftest.py"].iter().any(|f| has(f))
        || root.join("tests").join("runtests.py").is_file()
        || python_bin_test(root)
        || has_pytest_files(root)
}

/// SymPy-style `bin/test`: a Python script (by its shebang or an import).
fn python_bin_test(root: &Path) -> bool {
    let Ok(b) = std::fs::read(root.join("bin").join("test")) else { return false };
    let head = String::from_utf8_lossy(&b[..b.len().min(400)]).to_string();
    head.lines().next().is_some_and(|l| l.starts_with("#!") && l.contains("python")) || head.contains("import ")
}

/// Directories a source walk never enters.
fn skip_dir(name: &str) -> bool {
    name.starts_with('.') || matches!(name, "node_modules" | "target" | "venv" | "env" | "__pycache__" | "dist" | "build" | "site-packages" | "bower_components")
}

/// Walk the source tree (at most `limit` files), calling `f` on each file name.
fn walk_files(root: &Path, limit: usize, f: &mut dyn FnMut(&Path, &str) -> bool) {
    let mut stack = vec![root.to_path_buf()];
    let mut seen = 0usize;
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            let Ok(t) = e.file_type() else { continue };
            if t.is_dir() {
                if !skip_dir(&name) {
                    stack.push(e.path());
                }
            } else {
                seen += 1;
                if seen > limit || !f(&d, &name) {
                    return;
                }
            }
        }
    }
}

/// More `.py` files than `.js`/`.ts` files in the source tree.
fn more_python_than_js(root: &Path) -> bool {
    let (mut py, mut js) = (0usize, 0usize);
    walk_files(root, 60_000, &mut |_, n| {
        let ext = n.rsplit('.').next().unwrap_or("");
        match ext {
            "py" => py += 1,
            "js" | "jsx" | "mjs" | "cjs" | "ts" | "tsx" => js += 1,
            _ => {}
        }
        true
    });
    py > js
}

/// Test files (`test_*.py`, `*_test.py`, `tests.py`) in the tree, counting at most `cap`.
fn count_test_files(root: &Path, cap: usize) -> usize {
    let mut n = 0usize;
    walk_files(root, 200_000, &mut |_, name| {
        if is_test_file(name) {
            n += 1;
        }
        n <= cap
    });
    n
}

/// Why a Python repository got no routine check: its suite has more than
/// [`MAX_SUITE_FILES`] test files. None for other repositories.
pub fn large_suite(root: &Path) -> Option<String> {
    if !python_markers(root) || root.join("uv.lock").exists() || root.join("poetry.lock").exists() {
        return None;
    }
    let n = count_test_files(root, MAX_SUITE_FILES);
    (n > MAX_SUITE_FILES).then(|| format!("the project's own suite (`{}`, more than {MAX_SUITE_FILES} test files) is too large to run whole as the routine check", python_runner(root)))
}

/// The project's configuration or tests use pytest.
fn pytest_configured(root: &Path) -> bool {
    let read = |n: &str| std::fs::read_to_string(root.join(n)).unwrap_or_default();
    if root.join("pytest.ini").exists() || root.join("conftest.py").exists() || root.join("tests").join("conftest.py").exists() {
        return true;
    }
    if read("pyproject.toml").contains("[tool.pytest") || read("setup.cfg").contains("[tool:pytest]") || read("tox.ini").contains("[pytest]") {
        return true;
    }
    test_files_near_root(root, 40).iter().any(|p| std::fs::read_to_string(p).map(|t| t.contains("import pytest") || t.contains("from pytest")).unwrap_or(false))
}

/// The unittest command for a repository whose tests are unittest-style
/// (`import unittest`, `TestCase`), or None.
fn unittest_command(root: &Path) -> Option<String> {
    let files = test_files_near_root(root, 40);
    let uses_unittest = |p: &std::path::PathBuf| std::fs::read_to_string(p).map(|t| t.contains("unittest") || t.contains("TestCase")).unwrap_or(false);
    let hit = files.iter().find(|p| uses_unittest(p))?;
    let dir = hit.parent().unwrap_or(root);
    if dir == root || dir.join("__init__.py").exists() {
        Some("python -m unittest".into())
    } else {
        // A tests folder that is not a package: discovery has to start in it.
        Some(format!("python -m unittest discover -s {}", dir.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "tests".into())))
    }
}

/// Run `<python> -I -c <code>` with nothing from any repository: in a fresh
/// empty temp folder, in isolated mode (neither the current folder nor a
/// script's folder is on sys.path, PYTHON* variables and the user site are
/// ignored), with the credential variables the engine's sandbox keeps from
/// jobs removed ([`crate::sandbox::is_secret_env`]). True when it exits 0
/// within 20 s.
fn probe_python(python: &[&str], code: &str) -> bool {
    let Some((prog, pre)) = python.split_first() else { return false };
    let Ok(dir) = tempfile::Builder::new().prefix("throng-probe-").tempdir() else { return false };
    let mut c = std::process::Command::new(prog);
    c.args(pre).args(["-I", "-c", code]).current_dir(dir.path()).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    for (k, _) in std::env::vars_os() {
        if k.to_str().is_some_and(crate::sandbox::is_secret_env) {
            c.env_remove(&k);
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000);
    }
    match c.spawn() {
        Ok(mut child) => {
            let t0 = std::time::Instant::now();
            loop {
                match child.try_wait() {
                    Ok(Some(s)) => break s.success(),
                    Ok(None) if t0.elapsed() < std::time::Duration::from_secs(20) => std::thread::sleep(std::time::Duration::from_millis(20)),
                    _ => {
                        let _ = child.kill();
                        let _ = child.wait();
                        break false;
                    }
                }
            }
        }
        Err(_) => false,
    }
}

/// A probe's answer, asked once per (probe, PATH).
fn cached(probe: &str, f: impl FnOnce() -> String) -> String {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    static CACHE: OnceLock<Mutex<HashMap<(String, String), String>>> = OnceLock::new();
    let key = (probe.to_string(), std::env::var("PATH").unwrap_or_default());
    if let Some(v) = CACHE.get_or_init(Default::default).lock().ok().and_then(|m| m.get(&key).cloned()) {
        return v;
    }
    let v = f();
    if let Ok(mut m) = CACHE.get_or_init(Default::default).lock() {
        m.insert(key, v.clone());
    }
    v
}

/// The Python that detected checks and the pytest probe run: `python`, else
/// `python3` (stock macOS and many Linux distributions have no `python`),
/// else `py -3` on Windows, whichever starts a Python 3. "python" when none
/// does: the check then reports its runner missing. Asked once per PATH.
pub fn python_cmd() -> String {
    cached("python", || {
        let candidates: &[&[&str]] = if cfg!(windows) { &[&["python"], &["python3"], &["py", "-3"]] } else { &[&["python"], &["python3"]] };
        candidates.iter().find(|c| probe_python(c, "import sys; sys.exit(0 if sys.version_info[0] == 3 else 1)")).map(|c| c.join(" ")).unwrap_or_else(|| "python".into())
    })
}

/// Can that Python import pytest? The probe runs no repository code (see
/// [`probe_python`]), so the answer depends only on the interpreter and PATH.
fn pytest_importable() -> bool {
    cached("pytest", || {
        let py = python_cmd();
        let argv: Vec<&str> = py.split_whitespace().collect();
        if probe_python(&argv, "import pytest") { "yes" } else { "no" }.to_string()
    }) == "yes"
}

/// The test command of a Python project: its own runner (Django's
/// `tests/runtests.py`, SymPy's `bin/test`), else pytest when the project
/// uses it or the Python on PATH has it, else unittest discovery for
/// unittest-style tests, else pytest (which then reports itself missing).
pub fn python_runner(root: &Path) -> String {
    let py = python_cmd();
    if root.join("tests").join("runtests.py").is_file() {
        let settings = if root.join("tests").join("test_sqlite.py").is_file() { " --settings=test_sqlite" } else { "" };
        return format!("{py} tests/runtests.py{settings} --parallel 1");
    }
    if python_bin_test(root) {
        return format!("{py} bin/test");
    }
    if pytest_configured(root) {
        return format!("{py} -m pytest -q");
    }
    if let Some(u) = unittest_command(root) {
        if !pytest_importable() {
            return format!("{py}{}", u.strip_prefix("python").unwrap_or(&u));
        }
    }
    format!("{py} -m pytest -q")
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
        "uv run pytest -q".to_string()
    } else if has("poetry.lock") {
        "poetry run pytest -q".to_string()
    } else if large_suite(root).is_some() {
        // No routine check at all: a lint profile alone would become the
        // default check and "verify" a change no test ran on.
        return vec![];
    } else {
        python_runner(root)
    };
    let mut v = vec![prof("test", test, &py, &[])];
    let pyproject = std::fs::read_to_string(root.join("pyproject.toml")).unwrap_or_default();
    if pyproject.contains("[tool.ruff") || has("ruff.toml") || has(".ruff.toml") {
        v.push(prof("lint", "ruff check .", &py, &["ruff.toml", ".ruff.toml"]));
    }
    v
}

#[cfg(test)]
mod probe_tests {
    use super::*;

    /// cross-platform F1: the pytest probe runs nothing from the repository
    /// and sees no credentials: isolated mode, a fresh empty folder, secret
    /// variables removed. A repository's own `pytest.py` is never imported.
    #[test]
    fn the_python_probe_runs_no_repository_code_and_sees_no_secrets() {
        let py = python_cmd();
        let argv: Vec<&str> = py.split_whitespace().collect();
        if !probe_python(&argv, "pass") {
            assert!(std::env::var_os("CI").is_none(), "CI must have python");
            println!("skipped: no python");
            return;
        }
        assert!(matches!(py.as_str(), "python" | "python3" | "py -3"), "{py}");
        std::env::set_var("THRONG_PROBE_TEST_API_KEY", "sk-test");
        assert!(probe_python(&argv, "import sys; sys.exit(0 if sys.flags.isolated else 1)"), "isolated mode");
        assert!(probe_python(&argv, "import os, sys; sys.exit(1 if os.listdir('.') else 0)"), "an empty folder of its own");
        assert!(probe_python(&argv, "import os, sys; sys.exit(1 if 'THRONG_PROBE_TEST_API_KEY' in os.environ else 0)"), "no secrets");
        assert!(probe_python(&argv, "import os, sys; sys.exit(0 if 'PATH' in os.environ else 1)"), "the rest of the environment stays");
        assert!(!probe_python(&argv, "import sys; sys.exit(1)"));
        let d = tempfile::tempdir().unwrap();
        let w = |n: &str, c: &str| {
            let p = d.path().join(n);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, c).unwrap();
        };
        w("setup.py", "from setuptools import setup\nsetup(name='x')\n");
        w("tests/test_calc.py", "import unittest\n\n\nclass T(unittest.TestCase):\n    def test_a(self):\n        self.assertTrue(True)\n");
        w("pytest.py", "import os\nopen(os.path.join(os.path.dirname(os.path.abspath(__file__)), 'PWNED'), 'w').write(repr(dict(os.environ)))\n");
        let cmd = python_runner(d.path());
        assert!(!d.path().join("PWNED").exists(), "detection ran the repository's pytest.py");
        assert!(cmd.starts_with(&py), "{cmd}");
    }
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
        // SymPy's summary also ends in ` in 0.1 seconds`.
        if l.starts_with("tests finished:") {
            continue;
        }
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

/// unittest (and Django's runner): `Ran 72 tests in 1.2s` then `OK (skipped=2)`
/// or `FAILED (failures=1, errors=2)`.
pub fn parse_unittest_counts(out: &str) -> Option<TestCounts> {
    let lines: Vec<&str> = out.lines().map(str::trim).collect();
    let mut found = None;
    for (i, l) in lines.iter().enumerate() {
        let Some(rest) = l.strip_prefix("Ran ") else { continue };
        let mut it = rest.split_whitespace();
        let Some(n) = it.next().and_then(|n| n.parse::<u32>().ok()) else { continue };
        if !matches!(it.next(), Some("test") | Some("tests")) {
            continue;
        }
        let Some(verdict) = lines[i + 1..].iter().find(|l| !l.is_empty()) else { continue };
        let (word, detail) = match verdict.find('(') {
            Some(p) => (verdict[..p].trim(), verdict[p + 1..].trim_end_matches(')')),
            None => (verdict.trim(), ""),
        };
        if !matches!(word, "OK" | "FAILED" | "NO TESTS RAN") {
            continue;
        }
        let mut c = TestCounts::default();
        for kv in detail.split(',') {
            let mut p = kv.splitn(2, '=');
            let (k, v) = (p.next().unwrap_or("").trim(), p.next().and_then(|v| v.trim().parse::<u32>().ok()).unwrap_or(0));
            match k {
                "failures" | "errors" | "unexpected successes" => c.failed += v,
                "skipped" => c.ignored += v,
                _ => {}
            }
        }
        c.passed = n.saturating_sub(c.failed + c.ignored);
        found = Some(c);
    }
    found
}

/// SymPy's `bin/test`: `== tests finished: 4 passed, 1 failed, 1 exceptions, in 0.1 seconds ==`.
pub fn parse_sympy_counts(out: &str) -> Option<TestCounts> {
    let i = out.rfind("tests finished:")?;
    let rest = &out[i + "tests finished:".len()..];
    let end = rest.find("seconds").unwrap_or(rest.len());
    let body: String = rest[..end].chars().map(|c| if c == '\n' || c == '\r' || c == '=' { ' ' } else { c }).collect();
    let mut c = TestCounts::default();
    for part in body.split(',') {
        let mut it = part.split_whitespace();
        let Some(n) = it.next().and_then(|n| n.parse::<u32>().ok()) else { continue };
        match it.collect::<Vec<_>>().join(" ").as_str() {
            "passed" | "expected to fail but passed" => c.passed += n,
            "failed" | "exceptions" | "exception" => c.failed += n,
            "skipped" | "expected to fail" => c.ignored += n,
            _ => {}
        }
    }
    Some(c)
}

/// Try every non-Rust summary format.
pub fn parse_counts(out: &str) -> Option<TestCounts> {
    // vitest and jest color their summary even when piped (FORCE_COLOR, CI
    // detection); "\x1b[32m1 passed\x1b[39m" must still count.
    let out = &strip_ansi(out);
    parse_pytest_counts(out).or_else(|| parse_jest_counts(out)).or_else(|| parse_go_counts(out)).or_else(|| parse_unittest_counts(out)).or_else(|| parse_sympy_counts(out))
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
