//! Test runners as pure functions: which runner a command line starts
//! ([`runner_of`]), what its output says test by test ([`classify`]) and in
//! total ([`tally`]), and whether it could not start at all because a tool or
//! module is missing ([`unavailable`]). No I/O, std and serde only.
//!
//! The checks branch owns this file. Other branches copy it verbatim.

use serde::{Deserialize, Serialize};

/// The test runner a command starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunnerKind {
    /// `pytest`, `python -m pytest`, `py.test`, `uv run pytest`, ...
    Pytest,
    /// `python -m unittest ...`
    Unittest,
    /// Django's own runner: `python tests/runtests.py ...` (also `manage.py test`
    /// and `python -m django test`, which print the same unittest output).
    DjangoRuntests,
    /// SymPy's own runner: `python bin/test ...`
    SympyBinTest,
    /// `cargo test`
    Cargo,
    /// `npm test`, `npm run test`, `yarn test`, `pnpm test`, `bun test`, `npx jest`, `npx vitest`
    Npm,
    /// `go test`
    Go,
    /// Anything else: `echo`, `true`, `python -c ...`, a build, a linter.
    Other,
}

impl RunnerKind {
    pub fn as_str(self) -> &'static str {
        match self {
            RunnerKind::Pytest => "pytest",
            RunnerKind::Unittest => "unittest",
            RunnerKind::DjangoRuntests => "django_runtests",
            RunnerKind::SympyBinTest => "sympy_bin_test",
            RunnerKind::Cargo => "cargo",
            RunnerKind::Npm => "npm",
            RunnerKind::Go => "go",
            RunnerKind::Other => "other",
        }
    }
}

/// How one test ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Pass,
    /// Failed by an assertion: `assert`, `self.assertEqual`, `pytest.fail`, a
    /// `pytest.raises` that saw nothing, a Rust panic, a Go `t.Error`.
    AssertFail,
    /// Failed by any other exception, or in setup, collection or import.
    Error,
    /// Skipped, or an expected failure.
    Skip,
}

/// One test the output names.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestResult {
    pub name: String,
    pub status: Status,
}

/// A runner's summary: how many tests passed, failed by assertion, errored
/// and were skipped.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tally {
    pub passed: u64,
    pub failed: u64,
    pub errors: u64,
    pub skipped: u64,
}

impl Tally {
    /// Tests that ran (passed, failed or errored).
    pub fn ran(&self) -> u64 {
        self.passed + self.failed + self.errors
    }

    /// At least one test ran and none failed or errored.
    pub fn green(&self) -> bool {
        self.ran() > 0 && self.failed == 0 && self.errors == 0
    }
}

// ---------------------------------------------------------------- runner_of

/// The runner a shell command line starts: the first segment (split on `&&`,
/// `||`, `;`, `|`, `&` and newlines) that starts a known test runner, after
/// environment assignments and wrappers (`env`, `timeout 60`, `uv run`,
/// `poetry run`, `npx`, ...). `python -c` and anything unknown are `Other`.
pub fn runner_of(command: &str) -> RunnerKind {
    for seg in segments(command) {
        let k = segment_kind(&seg);
        if k != RunnerKind::Other {
            return k;
        }
    }
    RunnerKind::Other
}

fn segments(command: &str) -> Vec<Vec<String>> {
    let mut out = vec![];
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut prev = ' ';
    for c in command.chars() {
        match quote {
            Some(q) => {
                if c == q {
                    quote = None;
                }
                cur.push(c);
            }
            None => match c {
                '"' | '\'' => {
                    quote = Some(c);
                    cur.push(c);
                }
                // `2>&1` is a redirection, not a separator.
                '&' if prev == '>' => cur.push(c),
                '&' | '|' | ';' | '\n' | '\r' => {
                    if !cur.trim().is_empty() {
                        out.push(words(&cur));
                    }
                    cur.clear();
                }
                _ => cur.push(c),
            },
        }
        prev = c;
    }
    if !cur.trim().is_empty() {
        out.push(words(&cur));
    }
    out
}

/// Whitespace-separated words with their quotes removed.
fn words(s: &str) -> Vec<String> {
    let mut out = vec![];
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut any = false;
    for c in s.chars() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => cur.push(c),
            None if c == '"' || c == '\'' => {
                quote = Some(c);
                any = true;
            }
            None if c.is_whitespace() => {
                if !cur.is_empty() || any {
                    out.push(std::mem::take(&mut cur));
                }
                any = false;
            }
            None => cur.push(c),
        }
    }
    if !cur.is_empty() || any {
        out.push(cur);
    }
    out
}

/// `C:\Py\python.EXE` -> `python`; `./node_modules/.bin/jest.cmd` -> `jest`.
fn base(t: &str) -> String {
    let b = t.rsplit(['/', '\\']).next().unwrap_or(t).to_ascii_lowercase();
    for ext in [".exe", ".cmd", ".bat", ".ps1"] {
        if let Some(s) = b.strip_suffix(ext) {
            return s.to_string();
        }
    }
    b
}

fn is_python(prog: &str) -> bool {
    prog == "py" || prog == "pythonw" || prog.starts_with("pypy") || prog.strip_prefix("python").is_some_and(|v| v.chars().all(|c| c.is_ascii_digit() || c == '.'))
}

fn is_assignment(t: &str) -> bool {
    match t.find('=') {
        Some(i) if i > 0 => t[..i].chars().all(|c| c.is_ascii_alphanumeric() || c == '_'),
        _ => false,
    }
}

fn segment_kind(seg: &[String]) -> RunnerKind {
    let mut w: Vec<&str> = seg.iter().map(String::as_str).collect();
    loop {
        let Some(first) = w.first().copied() else { return RunnerKind::Other };
        let b = base(first);
        if is_assignment(first) {
            w.remove(0);
        } else if matches!(b.as_str(), "env" | "time" | "nice" | "command" | "exec" | "npx" | "pnpx" | "bunx") {
            w.remove(0);
            while w.first().is_some_and(|t| t.starts_with('-') || is_assignment(t)) {
                w.remove(0);
            }
        } else if b == "timeout" {
            w.remove(0);
            while w.first().is_some_and(|t| t.starts_with('-') || t.starts_with('/') || t.starts_with(|c: char| c.is_ascii_digit())) {
                w.remove(0);
            }
        } else if matches!(b.as_str(), "uv" | "poetry" | "pipenv" | "pdm" | "hatch" | "rye" | "conda") && w.get(1) == Some(&"run") {
            w.drain(..2);
            // `uv run --with x pytest`: drop run's options (and the value after one that takes it).
            while let Some(t) = w.first().copied() {
                if !t.starts_with('-') {
                    break;
                }
                w.remove(0);
                if matches!(t, "--with" | "-n" | "--name" | "-e" | "--env" | "--python" | "-p" | "--project" | "--directory") && !w.is_empty() {
                    w.remove(0);
                }
            }
        } else if b == "pnpm" && w.get(1) == Some(&"exec") {
            w.drain(..2);
        } else {
            break;
        }
    }
    let prog = base(w[0]);
    let rest = &w[1..];
    let first_arg = rest.iter().copied().find(|t| !t.starts_with('-'));
    if is_python(&prog) {
        let mut i = 0;
        while i < rest.len() {
            let t = rest[i];
            if t == "-m" {
                return match rest.get(i + 1).map(|m| m.to_ascii_lowercase()).as_deref() {
                    Some("pytest") | Some("py.test") => RunnerKind::Pytest,
                    Some("unittest") => RunnerKind::Unittest,
                    Some("django") if rest.get(i + 2) == Some(&"test") => RunnerKind::DjangoRuntests,
                    _ => RunnerKind::Other,
                };
            }
            if t == "-c" || t == "-" {
                return RunnerKind::Other;
            }
            if let Some(m) = t.strip_prefix("-m") {
                return match m {
                    "pytest" => RunnerKind::Pytest,
                    "unittest" => RunnerKind::Unittest,
                    _ => RunnerKind::Other,
                };
            }
            if t.starts_with('-') {
                i += if matches!(t, "-W" | "-X") { 2 } else { 1 };
                continue;
            }
            return script_kind(t, &rest[i + 1..]);
        }
        return RunnerKind::Other;
    }
    match prog.as_str() {
        "pytest" | "py.test" => return RunnerKind::Pytest,
        "cargo" => {
            let sub = rest.iter().copied().find(|t| !t.starts_with('-') && !t.starts_with('+'));
            return if sub == Some("test") { RunnerKind::Cargo } else { RunnerKind::Other };
        }
        "go" => return if first_arg == Some("test") { RunnerKind::Go } else { RunnerKind::Other },
        "npm" | "yarn" | "pnpm" | "bun" => {
            let Some(a) = first_arg else { return RunnerKind::Other };
            let script = if matches!(a, "run" | "run-script") { rest.iter().copied().filter(|t| !t.starts_with('-')).nth(1).unwrap_or("") } else { a };
            let is_test = script == "test" || script == "t" || script == "tst" || script.starts_with("test:");
            // `npm test` and `npm t` are built in; yarn, pnpm and bun also run a script by name.
            let direct = matches!(a, "test" | "t" | "tst" | "run" | "run-script") || prog != "npm";
            return if is_test && direct { RunnerKind::Npm } else { RunnerKind::Other };
        }
        "jest" | "vitest" => return RunnerKind::Npm,
        _ => {}
    }
    script_kind(w[0], rest)
}

/// A script started by path: `tests/runtests.py`, `bin/test`, `manage.py test`.
fn script_kind(path: &str, rest: &[&str]) -> RunnerKind {
    let p = path.replace('\\', "/");
    let p = p.trim_start_matches("./");
    let file = p.rsplit('/').next().unwrap_or(p).to_ascii_lowercase();
    if file == "runtests.py" {
        return RunnerKind::DjangoRuntests;
    }
    if p == "bin/test" || p.ends_with("/bin/test") {
        return RunnerKind::SympyBinTest;
    }
    if (file == "manage.py" || file == "django-admin" || file == "django-admin.py") && rest.iter().find(|t| !t.starts_with('-')) == Some(&"test") {
        return RunnerKind::DjangoRuntests;
    }
    if file == "pytest" || file == "py.test" || file == "pytest-script.py" {
        return RunnerKind::Pytest;
    }
    RunnerKind::Other
}

// -------------------------------------------------------------------- tally

/// The runner's own summary of a run, when the output has one. `Some` with
/// zero tests ran when the runner says it ran none ("no tests ran", "Ran 0
/// tests", "NO TESTS RAN", "0 passed"). Tries the runner's format first, then
/// the others (a project's `runtests.py` may run pytest).
pub fn tally(kind: RunnerKind, output: &str) -> Option<Tally> {
    let out = strip_ansi(output);
    let order: &[fn(&str) -> Option<Tally>] = match kind {
        RunnerKind::Pytest => &[pytest_tally, unittest_tally],
        RunnerKind::Unittest | RunnerKind::DjangoRuntests => &[unittest_tally, pytest_tally],
        RunnerKind::SympyBinTest => &[sympy_tally, pytest_tally],
        RunnerKind::Cargo => &[cargo_tally],
        RunnerKind::Npm => &[jest_tally, mocha_tally, node_test_tally],
        RunnerKind::Go => &[go_tally],
        RunnerKind::Other => &[pytest_tally, unittest_tally, sympy_tally, cargo_tally, jest_tally, go_tally],
    };
    order.iter().find_map(|f| f(&out))
}

fn num_label(part: &str) -> Option<(u64, String)> {
    let part = part.trim();
    let mut it = part.splitn(2, char::is_whitespace);
    let n: u64 = it.next()?.trim().parse().ok()?;
    Some((n, it.next()?.trim().to_ascii_lowercase()))
}

/// `== 3 passed, 1 failed, 2 skipped in 0.52s ==`, `no tests ran in 0.01s`.
/// Only a whole summary line counts: every comma-separated part before
/// ` in ` is a count (`3 passed`), and the duration ends the line. A line
/// that merely contains a summary, such as an error repeating a path the
/// command named (`ERROR: file or directory not found: x, 3 passed in
/// 0.1s.py`) or `rootdir: /tmp/x, 3 passed in 0.1s`, is not one.
fn pytest_tally(out: &str) -> Option<Tally> {
    let mut found = None;
    for line in out.lines() {
        let l = line.trim().trim_matches('=').trim();
        // SymPy's summary also ends in ` in 0.1 seconds`.
        if l.starts_with("tests finished:") {
            continue;
        }
        let body = match l.rfind(" in ") {
            Some(i) if pytest_duration(&l[i + 4..]) => &l[..i],
            _ => continue,
        };
        if body.trim() == "no tests ran" {
            found = Some(Tally::default());
            continue;
        }
        let mut t = Tally::default();
        let mut any = false;
        let mut whole = true;
        for part in body.split(',') {
            let Some((n, label)) = num_label(part) else {
                whole = false;
                break;
            };
            match label.as_str() {
                "passed" | "xpassed" => t.passed += n,
                "failed" => t.failed += n,
                "error" | "errors" => t.errors += n,
                "skipped" | "xfailed" => t.skipped += n,
                "deselected" | "warning" | "warnings" | "rerun" | "reruns" => {}
                // A plugin's own count (`2 subtests passed`): not ours to add up.
                _ => continue,
            }
            any = true;
        }
        if any && whole {
            found = Some(t);
        }
    }
    found
}

/// The end of a pytest summary line: `0.52s`, `61.21s (0:01:01)`, or
/// pytest 5's `0.52 seconds`, and nothing after it.
fn pytest_duration(s: &str) -> bool {
    let s = s.trim();
    let n = s.find(|c: char| !(c.is_ascii_digit() || c == '.')).unwrap_or(s.len());
    if !s.starts_with(|c: char| c.is_ascii_digit()) {
        return false;
    }
    let rest = s[n..].trim_start();
    let Some(rest) = rest.strip_prefix("seconds").or_else(|| rest.strip_prefix('s')) else { return false };
    let rest = rest.trim();
    rest.is_empty() || (rest.len() > 2 && rest.starts_with('(') && rest.ends_with(')') && rest[1..rest.len() - 1].chars().all(|c| c.is_ascii_digit() || c == ':' || c == '.'))
}

/// `Ran 72 tests in 1.234s` then `OK (skipped=2)` / `FAILED (failures=1, errors=2)` / `NO TESTS RAN`.
fn unittest_tally(out: &str) -> Option<Tally> {
    let lines: Vec<&str> = out.lines().map(str::trim).collect();
    let mut found = None;
    for (i, l) in lines.iter().enumerate() {
        let Some(rest) = l.strip_prefix("Ran ") else { continue };
        let mut it = rest.split_whitespace();
        let Some(n) = it.next().and_then(|n| n.parse::<u64>().ok()) else { continue };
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
        let mut t = Tally::default();
        let mut unexpected = 0;
        for kv in detail.split(',') {
            let mut p = kv.splitn(2, '=');
            let (k, v) = (p.next().unwrap_or("").trim(), p.next().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(0));
            match k {
                "failures" => t.failed += v,
                "errors" => t.errors += v,
                "skipped" => t.skipped += v,
                "unexpected successes" => unexpected += v,
                _ => {}
            }
        }
        t.failed += unexpected;
        t.passed = n.saturating_sub(t.failed + t.errors + t.skipped);
        found = Some(t);
    }
    found
}

/// SymPy: `==== tests finished: 22 passed, 1 failed, 2 skipped, 1 exceptions, in 0.10 seconds ====`
/// (the line may wrap).
fn sympy_tally(out: &str) -> Option<Tally> {
    let i = out.rfind("tests finished:")?;
    let rest = &out[i + "tests finished:".len()..];
    let end = rest.find("seconds").unwrap_or(rest.len());
    let body: String = rest[..end].chars().map(|c| if c == '\n' || c == '\r' || c == '=' { ' ' } else { c }).collect();
    let mut t = Tally::default();
    for part in body.split(',') {
        let Some((n, label)) = num_label(part) else { continue };
        let label = label.split_whitespace().collect::<Vec<_>>().join(" ");
        match label.as_str() {
            "passed" | "expected to fail but passed" => t.passed += n,
            "failed" => t.failed += n,
            "exceptions" | "exception" => t.errors += n,
            "skipped" | "expected to fail" => t.skipped += n,
            _ => {}
        }
    }
    Some(t)
}

/// `test result: ok. 3 passed; 0 failed; 1 ignored; ...`, summed over binaries.
fn cargo_tally(out: &str) -> Option<Tally> {
    let mut t = Tally::default();
    let mut any = false;
    for line in out.lines() {
        let Some(rest) = line.trim().strip_prefix("test result: ") else { continue };
        any = true;
        let rest = rest.split_once('.').map(|x| x.1).unwrap_or(rest);
        for part in rest.split(';') {
            let Some((n, label)) = num_label(part) else { continue };
            match label.as_str() {
                "passed" => t.passed += n,
                "failed" => t.failed += n,
                "ignored" => t.skipped += n,
                _ => {}
            }
        }
    }
    any.then_some(t)
}

/// jest `Tests:       1 failed, 4 passed, 5 total`, vitest `Tests  1 failed | 4 passed (5)`.
fn jest_tally(out: &str) -> Option<Tally> {
    let mut found = None;
    for line in out.lines() {
        let l = line.trim();
        let Some(rest) = l.strip_prefix("Tests:").or_else(|| l.strip_prefix("Tests ")) else { continue };
        let mut t = Tally::default();
        let mut any = false;
        for part in rest.split([',', '|']) {
            let part = part.split('(').next().unwrap_or("");
            let Some((n, label)) = num_label(part) else { continue };
            match label.as_str() {
                "passed" => t.passed += n,
                "failed" => t.failed += n,
                "skipped" | "todo" | "pending" => t.skipped += n,
                "total" => {}
                _ => continue,
            }
            any = true;
        }
        if any {
            found = Some(t);
        }
    }
    found
}

/// mocha: `4 passing (12ms)`, `1 failing`, `2 pending`.
fn mocha_tally(out: &str) -> Option<Tally> {
    let mut t = Tally::default();
    let mut any = false;
    for line in out.lines() {
        let Some((n, label)) = num_label(line) else { continue };
        match label.split_whitespace().next().unwrap_or("") {
            "passing" => t.passed = n,
            "failing" => t.failed = n,
            "pending" => t.skipped = n,
            _ => continue,
        }
        any = true;
    }
    any.then_some(t)
}

/// node --test: `# pass 3` (or `ℹ pass 3`), `# fail 0`, `# skipped 1`.
fn node_test_tally(out: &str) -> Option<Tally> {
    let mut t = Tally::default();
    let mut any = false;
    for line in out.lines() {
        let l = line.trim().trim_start_matches('#').trim_start_matches('ℹ').trim();
        let mut it = l.split_whitespace();
        let (Some(k), Some(v), None) = (it.next(), it.next().and_then(|v| v.parse::<u64>().ok()), it.next()) else { continue };
        match k {
            "pass" => t.passed = v,
            "fail" => t.failed = v,
            "skipped" | "todo" => t.skipped += v,
            _ => continue,
        }
        any = true;
    }
    any.then_some(t)
}

/// go test: `--- PASS: TestX` lines with -v, else per-package `ok` / `FAIL` lines.
fn go_tally(out: &str) -> Option<Tally> {
    let mut v = Tally::default();
    let mut pkg = Tally::default();
    let (mut any_v, mut any_pkg, mut no_files) = (false, false, false);
    for line in out.lines() {
        let l = line.trim();
        if let Some(r) = l.strip_prefix("--- ") {
            any_v = true;
            if r.starts_with("PASS:") {
                v.passed += 1;
            } else if r.starts_with("FAIL:") {
                v.failed += 1;
            } else if r.starts_with("SKIP:") {
                v.skipped += 1;
            }
            continue;
        }
        let f: Vec<&str> = l.split_whitespace().collect();
        match f.first().copied() {
            Some("ok") if f.len() >= 2 => {
                pkg.passed += 1;
                any_pkg = true;
            }
            Some("FAIL") if f.len() >= 3 && !f[1].starts_with('[') => {
                pkg.failed += 1;
                any_pkg = true;
            }
            Some("?") if l.ends_with("[no test files]") => no_files = true,
            _ => {}
        }
    }
    if any_v {
        Some(v)
    } else if any_pkg {
        Some(pkg)
    } else {
        no_files.then(Tally::default)
    }
}

// ----------------------------------------------------------------- classify

/// The tests the output names and how each ended. Runners in quiet mode name
/// only the tests that did not pass, so a passing run may list nothing: use
/// [`tally`] for counts. A name appears once, with its last status.
pub fn classify(kind: RunnerKind, output: &str) -> Vec<TestResult> {
    let out = strip_ansi(output);
    let v = match kind {
        RunnerKind::Pytest => pytest_tests(&out),
        RunnerKind::Unittest | RunnerKind::DjangoRuntests => {
            let u = unittest_tests(&out);
            if u.is_empty() {
                pytest_tests(&out)
            } else {
                u
            }
        }
        RunnerKind::SympyBinTest => sympy_tests(&out),
        RunnerKind::Cargo => cargo_tests(&out),
        RunnerKind::Npm => js_tests(&out),
        RunnerKind::Go => go_tests(&out),
        RunnerKind::Other => vec![],
    };
    // Last status wins, first position kept.
    let mut seen: Vec<TestResult> = Vec::with_capacity(v.len());
    for t in v {
        match seen.iter_mut().find(|s| s.name == t.name) {
            Some(s) => s.status = t.status,
            None => seen.push(t),
        }
    }
    seen
}

/// A pytest failure message that means an assertion failed.
fn pytest_assert_msg(msg: &str) -> bool {
    let m = msg.trim();
    m == "assert" || m.starts_with("assert ") || m.starts_with("AssertionError") || m.starts_with("Failed:") || m.starts_with("Failed ") || m.starts_with("DID NOT RAISE")
}

fn pytest_tests(out: &str) -> Vec<TestResult> {
    let mut v = vec![];
    for line in out.lines() {
        let l = line.trim_end();
        // Short summary (-r): `FAILED tests/t.py::test_a - assert 1 == 2`, `PASSED tests/t.py::test_b`.
        let summary = [("PASSED ", Status::Pass), ("FAILED ", Status::AssertFail), ("ERROR ", Status::Error), ("XFAIL ", Status::Skip), ("XPASS ", Status::Pass)]
            .into_iter()
            .find_map(|(word, st)| l.strip_prefix(word).map(|rest| (rest, st)));
        if let Some((rest, st)) = summary {
            let (name, msg) = match rest.split_once(" - ") {
                Some((n, m)) => (n.trim(), m),
                None => (rest.trim(), ""),
            };
            if !name.contains("::") && !name.ends_with(".py") {
                continue;
            }
            // A failure whose message is not an assertion is an error (TypeError, ...).
            let st = if st == Status::AssertFail && !pytest_assert_msg(msg) { Status::Error } else { st };
            v.push(TestResult { name: name.to_string(), status: st });
            continue;
        }
        // Verbose (-v): `tests/t.py::test_a PASSED  [ 50%]`.
        if let Some((name, rest)) = l.split_once(' ') {
            if !name.contains("::") {
                continue;
            }
            let st = match rest.split_whitespace().next().unwrap_or("") {
                "PASSED" | "XPASS" => Status::Pass,
                "FAILED" => Status::AssertFail,
                "ERROR" => Status::Error,
                "SKIPPED" | "XFAIL" => Status::Skip,
                _ => continue,
            };
            v.push(TestResult { name: name.to_string(), status: st });
        }
    }
    v
}

/// `test_a (pkg.mod.T)` (Python 3.10 and older) or `test_a (pkg.mod.T.test_a)` -> `pkg.mod.T.test_a`.
fn unittest_name(head: &str) -> Option<String> {
    let head = head.trim();
    let open = head.find(" (")?;
    if !head.ends_with(')') {
        return None;
    }
    let method = &head[..open];
    let inner = &head[open + 2..head.len() - 1];
    if method.is_empty() || method.contains(' ') || inner.is_empty() || inner.contains(' ') {
        return None;
    }
    Some(if inner.ends_with(&format!(".{method}")) { inner.to_string() } else { format!("{inner}.{method}") })
}

fn unittest_tests(out: &str) -> Vec<TestResult> {
    let mut v = vec![];
    let mut last_head: Option<String> = None;
    for line in out.lines() {
        let l = line.trim_end();
        for (word, st) in [("FAIL: ", Status::AssertFail), ("ERROR: ", Status::Error)] {
            if let Some(rest) = l.strip_prefix(word) {
                let name = unittest_name(rest).unwrap_or_else(|| rest.trim().to_string());
                v.push(TestResult { name, status: st });
            }
        }
        // Verbose: `test_a (pkg.T) ... ok`, or with the docstring on the next line: `Does a. ... ok`.
        if let Some((head, result)) = l.rsplit_once(" ... ") {
            let name = unittest_name(head).or_else(|| last_head.take());
            let r = result.trim();
            let st = if r == "ok" {
                Some(Status::Pass)
            } else if r == "FAIL" || r == "unexpected success" {
                Some(Status::AssertFail)
            } else if r == "ERROR" {
                Some(Status::Error)
            } else if r.starts_with("skipped") || r == "expected failure" {
                Some(Status::Skip)
            } else {
                None
            };
            if let (Some(name), Some(st)) = (name, st) {
                v.push(TestResult { name, status: st });
            }
            continue;
        }
        last_head = unittest_name(l);
    }
    v
}

fn sympy_tests(out: &str) -> Vec<TestResult> {
    let mut v = vec![];
    let lines: Vec<&str> = out.lines().collect();
    let header = |l: &str| -> Option<String> {
        let t = l.trim();
        if !t.starts_with("___") || !t.ends_with("___") {
            return None;
        }
        let name = t.trim_matches('_').trim();
        (!name.is_empty() && name.contains(".py") && !name.contains(' ')).then(|| name.to_string())
    };
    let mut i = 0;
    while i < lines.len() {
        let Some(name) = header(lines[i]) else {
            i += 1;
            continue;
        };
        // The section runs to the next `___` line or the summary; its last
        // unindented line names the exception the test failed with.
        let mut j = i + 1;
        let mut last_exc = "";
        while j < lines.len() && !lines[j].trim().starts_with("___") && !lines[j].contains("tests finished:") {
            let t = lines[j].trim();
            if !t.is_empty() && !lines[j].starts_with(' ') && !t.starts_with("Traceback") && !t.starts_with("File ") {
                last_exc = t;
            }
            j += 1;
        }
        let exc = last_exc.split(':').next().unwrap_or("").trim();
        let st = if exc == "AssertionError" || exc.ends_with(".AssertionError") { Status::AssertFail } else { Status::Error };
        v.push(TestResult { name: name.replacen(".py:", ".py::", 1), status: st });
        i = j;
    }
    v
}

fn cargo_tests(out: &str) -> Vec<TestResult> {
    let mut v = vec![];
    for line in out.lines() {
        let Some(rest) = line.trim().strip_prefix("test ") else { continue };
        let Some((name, result)) = rest.rsplit_once(" ... ") else { continue };
        let st = match result.trim() {
            "ok" => Status::Pass,
            "FAILED" => Status::AssertFail,
            r if r.starts_with("ignored") => Status::Skip,
            _ => continue,
        };
        v.push(TestResult { name: name.trim().to_string(), status: st });
    }
    v
}

fn js_tests(out: &str) -> Vec<TestResult> {
    let mut v = vec![];
    for line in out.lines() {
        let l = line.trim();
        // TAP (node --test): `ok 1 - name`, `not ok 2 - name`.
        if let Some(rest) = l.strip_prefix("not ok ") {
            if let Some((_, name)) = rest.split_once(" - ") {
                v.push(TestResult { name: name.split(" # ").next().unwrap_or(name).trim().to_string(), status: Status::AssertFail });
            }
            continue;
        }
        if let Some(rest) = l.strip_prefix("ok ") {
            if let Some((_, name)) = rest.split_once(" - ") {
                let st = if name.contains("# SKIP") || name.contains("# skip") { Status::Skip } else { Status::Pass };
                v.push(TestResult { name: name.split(" # ").next().unwrap_or(name).trim().to_string(), status: st });
            }
            continue;
        }
        // jest / vitest: `✓ name (3 ms)`, `✕ name`, `× name`, `○ skipped name`.
        let mut chars = l.chars();
        let st = match chars.next() {
            Some('✓') | Some('√') => Status::Pass,
            Some('✕') | Some('×') => Status::AssertFail,
            Some('○') => Status::Skip,
            _ => continue,
        };
        let rest = chars.as_str().trim();
        if rest.is_empty() {
            continue;
        }
        let name = match rest.rfind(" (") {
            Some(i) if rest.ends_with("ms)") || rest.ends_with(" s)") => &rest[..i],
            _ => rest,
        };
        v.push(TestResult { name: name.trim_start_matches("skipped ").to_string(), status: st });
    }
    v
}

fn go_tests(out: &str) -> Vec<TestResult> {
    let mut v = vec![];
    for line in out.lines() {
        let Some(r) = line.trim().strip_prefix("--- ") else { continue };
        let (st, rest) = if let Some(x) = r.strip_prefix("PASS: ") {
            (Status::Pass, x)
        } else if let Some(x) = r.strip_prefix("FAIL: ") {
            (Status::AssertFail, x)
        } else if let Some(x) = r.strip_prefix("SKIP: ") {
            (Status::Skip, x)
        } else {
            continue;
        };
        let name = rest.split_whitespace().next().unwrap_or("").to_string();
        if !name.is_empty() {
            v.push(TestResult { name, status: st });
        }
    }
    v
}

// -------------------------------------------------------------- unavailable

/// The tool or module a command needed and did not find, when its output
/// says so and no test ran: `'eslint' is not recognized as an internal or
/// external command` (cmd.exe), `eslint: command not found` (bash), `sh: 1:
/// eslint: not found` (dash), `python: No module named pytest` (`python -m`
/// with the module missing), `Python was not found` (the Windows store
/// alias), or exit 127 or 9009 with nothing else. A test that fails by its
/// own ImportError is a failing test, never an unavailable runner: tests ran,
/// or the message sits inside a traceback.
pub fn unavailable(command: &str, exit_code: i32, output: &str) -> Option<String> {
    if exit_code == 0 {
        return None;
    }
    let out = strip_ansi(output);
    let kind = runner_of(command);
    if tally(kind, &out).is_some_and(|t| t.ran() > 0) {
        return None;
    }
    let modules = python_m_modules(command);
    for line in out.lines() {
        let l = line.trim();
        if let Some(i) = l.find(" is not recognized as an internal or external command") {
            return Some(tool_name(&l[..i]));
        }
        if let Some(rest) = l.strip_prefix("zsh: command not found: ") {
            return Some(tool_name(rest));
        }
        if let Some(rest) = l.strip_suffix(": command not found") {
            return Some(tool_name(rest.rsplit(": ").next().unwrap_or(rest)));
        }
        if let Some(rest) = l.strip_suffix(": not found") {
            // `sh: 1: eslint: not found`, `/bin/sh: eslint: not found`
            if ["sh:", "/bin/sh:", "/usr/bin/sh:", "dash:"].iter().any(|p| rest.starts_with(p)) {
                return Some(tool_name(rest.rsplit(": ").next().unwrap_or(rest)));
            }
        }
        if l.starts_with("Python was not found") {
            return Some("python".into());
        }
        if let Some(i) = l.find(": No module named ") {
            // `C:\Py\python.exe: No module named pytest`: the interpreter itself
            // could not find the `-m` module (no traceback around it).
            let prefix = base(l[..i].trim());
            let module = l[i + ": No module named ".len()..].trim().trim_matches(['\'', '"']);
            let top = module.split('.').next().unwrap_or("").to_string();
            if is_python(&prefix) && (modules.is_empty() || modules.contains(&top)) {
                return Some(top);
            }
        }
        if kind == RunnerKind::Pytest {
            // A broken or missing pytest behind an entry point or `uv run`.
            if let Some(rest) = l.strip_prefix("ModuleNotFoundError: No module named ") {
                let m = rest.trim().trim_matches(['\'', '"']);
                if m == "pytest" || m == "_pytest" {
                    return Some("pytest".into());
                }
            }
            if l.contains("Failed to spawn: `pytest`") {
                return Some("pytest".into());
            }
        }
    }
    if exit_code == 127 || exit_code == 9009 {
        let first = segments(command).into_iter().next().and_then(|s| s.into_iter().find(|t| !is_assignment(t))).unwrap_or_default();
        return Some(tool_name(&first));
    }
    None
}

/// `'C:\Program Files\nodejs\eslint.cmd'` -> `eslint`.
fn tool_name(raw: &str) -> String {
    let t = raw.trim().trim_matches(['\'', '"', '`']).trim();
    let b = base(t);
    if b.is_empty() {
        t.to_string()
    } else {
        b
    }
}

/// The modules a command runs with `python -m` (their top-level package).
fn python_m_modules(command: &str) -> Vec<String> {
    let mut out = vec![];
    for seg in segments(command) {
        let mut it = seg.iter();
        while let Some(t) = it.next() {
            if t == "-m" {
                if let Some(m) = it.next() {
                    out.push(m.split('.').next().unwrap_or(m).to_string());
                }
            }
        }
    }
    out
}

/// `s` without ANSI escape sequences (CSI and OSC).
fn strip_ansi(s: &str) -> String {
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

#[cfg(test)]
mod tests {
    use super::*;
    use RunnerKind::*;

    #[test]
    fn runner_of_commands() {
        for (cmd, k) in [
            ("pytest", Pytest),
            ("python -m pytest -q tests/test_x.py", Pytest),
            ("py.test -x", Pytest),
            ("python3 -m pytest tests/ 2>&1 | tail -20", Pytest),
            ("C:/env/Scripts/python.exe -m pytest -k 'a or b'", Pytest),
            (".venv/bin/python -B -m pytest", Pytest),
            ("uv run pytest -q", Pytest),
            ("uv run --with pytest pytest", Pytest),
            ("poetry run pytest", Pytest),
            ("PYTHONPATH=. pytest tests", Pytest),
            ("cd sub && python -m pytest", Pytest),
            ("timeout 60 python -m pytest", Pytest),
            ("python -m unittest", Unittest),
            ("python -m unittest discover -s tests", Unittest),
            ("python tests/runtests.py aggregation --settings=test_sqlite", DjangoRuntests),
            ("cd tests && python runtests.py expressions", DjangoRuntests),
            ("./tests/runtests.py basic", DjangoRuntests),
            ("python tests\\runtests.py basic", DjangoRuntests),
            ("python manage.py test app", DjangoRuntests),
            ("python -m django test", DjangoRuntests),
            ("python bin/test sympy/core/tests/test_basic.py", SympyBinTest),
            ("bin/test sympy/core", SympyBinTest),
            ("./bin/test", SympyBinTest),
            ("cargo test", Cargo),
            ("cargo +nightly test -p x", Cargo),
            ("cargo build", Other),
            ("npm test", Npm),
            ("npm run test --silent", Npm),
            ("yarn test", Npm),
            ("yarn test:unit", Npm),
            ("pnpm test", Npm),
            ("pnpm run test", Npm),
            ("npx jest", Npm),
            ("npx vitest run", Npm),
            ("npm run build", Other),
            ("go test ./...", Go),
            ("go build ./...", Other),
            ("echo ok", Other),
            ("true", Other),
            ("python -c \"import pytest\"", Other),
            ("python -c 'from sympy import *; test()'", Other),
            ("python setup.py build", Other),
            ("ls tests", Other),
            ("", Other),
            ("git diff", Other),
        ] {
            assert_eq!(runner_of(cmd), k, "{cmd}");
        }
    }

    #[test]
    fn tallies() {
        let t = tally(Pytest, "....F\n=== 3 passed, 1 failed, 2 skipped in 0.52s ===\n").unwrap();
        assert_eq!(t, Tally { passed: 3, failed: 1, errors: 0, skipped: 2 });
        assert_eq!(tally(Pytest, "\n1 failed, 2 passed, 1 warning, 1 error in 0.12s\n").unwrap(), Tally { passed: 2, failed: 1, errors: 1, skipped: 0 });
        assert_eq!(tally(Pytest, "no tests ran in 0.01s\n").unwrap().ran(), 0);
        assert_eq!(tally(Pytest, "===== 4 deselected in 0.01s =====\n").unwrap().ran(), 0);
        assert!(tally(Pytest, "C:\\py\\python.exe: No module named pytest\n").is_none());
        assert_eq!(tally(Pytest, "===== 5 passed in 61.21s (0:01:01) =====\n").unwrap().passed, 5);
        assert_eq!(tally(Pytest, "=== 3 passed in 0.12 seconds ===\n").unwrap().passed, 3);
        assert_eq!(tally(Pytest, "3 passed, 2 subtests passed in 0.1s\n").unwrap().passed, 3);
        // Only a whole summary line counts: a line that merely contains one,
        // such as an error repeating a path the command named, does not.
        for forged in [
            "no tests ran in 0.01s\nERROR: file or directory not found: tests/test_x, 3 passed in 0.1s.py\n\n",
            "rootdir: /tmp/x, 3 passed in 1s\ncollected 1 item\n\n=== 1 test collected in 0.19s ===\n",
            "ERROR: Directory '/tmp/x, 3 passed in 1s' not found. Check your '--rootdir' option.\n",
            "<Module test_x, 3 passed in 0.1s.py>\n",
            "3 passed in 0.1s_test.py::test_a\n",
            "ERROR: Wrong expression passed to '-k': x, 3 passed in 0.1s: at column 2\n",
        ] {
            assert_ne!(tally(Pytest, forged).map(|t| t.passed), Some(3), "{forged}");
        }

        let dj ="Creating test database for alias 'default'...\nSystem check identified no issues (0 silenced).\n........\n----------------------------------------------------------------------\nRan 72 tests in 1.234s\n\nOK (skipped=2)\nDestroying test database for alias 'default'...\n";
        assert_eq!(tally(DjangoRuntests, dj).unwrap(), Tally { passed: 70, failed: 0, errors: 0, skipped: 2 });
        let f = "Ran 5 tests in 0.010s\n\nFAILED (failures=1, errors=2, skipped=1)\n";
        assert_eq!(tally(Unittest, f).unwrap(), Tally { passed: 1, failed: 1, errors: 2, skipped: 1 });
        assert_eq!(tally(Unittest, "Ran 0 tests in 0.000s\n\nOK\n").unwrap().ran(), 0);
        assert_eq!(tally(Unittest, "Ran 0 tests in 0.000s\n\nNO TESTS RAN\n").unwrap().ran(), 0);
        assert_eq!(tally(Unittest, "Ran 3 tests in 0.1s\n\nFAILED (unexpected successes=1)\n").unwrap(), Tally { passed: 2, failed: 1, errors: 0, skipped: 0 });

        let s = "sympy/core/tests/test_basic.py[4] ....  [OK]\n\n================== tests finished: 4 passed, in 0.10 seconds ==================\n";
        assert_eq!(tally(SympyBinTest, s).unwrap(), Tally { passed: 4, ..Default::default() });
        let s = "== tests finished: 20 passed, 1 failed, 2 skipped, 3 expected to fail,\n1 expected to fail but passed, 1 exceptions, in 1.5 seconds ==\nDO *NOT* COMMIT!\n";
        assert_eq!(tally(SympyBinTest, s).unwrap(), Tally { passed: 21, failed: 1, errors: 1, skipped: 5 });
        assert_eq!(tally(SympyBinTest, "= tests finished: 0 passed, in 0.00 seconds =\n").unwrap().ran(), 0);
        assert_eq!(tally(Other, "== tests finished: 3 passed, 1 failed, 1 exceptions, in 0.2 seconds ==\n").unwrap(), Tally { passed: 3, failed: 1, errors: 1, skipped: 0 });

        assert_eq!(
            tally(Cargo, "test result: ok. 3 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out\ntest result: FAILED. 1 passed; 2 failed; 0 ignored\n").unwrap(),
            Tally { passed: 4, failed: 2, errors: 0, skipped: 1 }
        );
        assert_eq!(tally(Npm, "Tests:       1 failed, 4 passed, 5 total\n").unwrap(), Tally { passed: 4, failed: 1, ..Default::default() });
        assert_eq!(tally(Npm, " Tests  1 failed | 4 passed | 2 skipped (7)\n").unwrap(), Tally { passed: 4, failed: 1, errors: 0, skipped: 2 });
        assert_eq!(tally(Npm, "\n  4 passing (12ms)\n  1 failing\n").unwrap(), Tally { passed: 4, failed: 1, ..Default::default() });
        assert_eq!(tally(Npm, "# tests 3\n# pass 3\n# fail 0\n").unwrap(), Tally { passed: 3, ..Default::default() });
        assert_eq!(tally(Go, "ok  \tx/a\t0.1s\nFAIL\tx/b\t0.2s\n").unwrap(), Tally { passed: 1, failed: 1, ..Default::default() });
        assert_eq!(tally(Go, "=== RUN   TestA\n--- PASS: TestA (0.00s)\n--- FAIL: TestB (0.00s)\nFAIL\n").unwrap(), Tally { passed: 1, failed: 1, ..Default::default() });
        assert_eq!(tally(Go, "?   \tx\t[no test files]\n").unwrap().ran(), 0);
        assert!(tally(Npm, "'eslint' is not recognized as an internal or external command,\n").is_none());
        assert!(Tally { passed: 1, ..Default::default() }.green());
        assert!(!Tally::default().green());
        assert!(!Tally { passed: 3, errors: 1, ..Default::default() }.green());
    }

    #[test]
    fn classify_pytest() {
        let out = "F.E\n=== short test summary info ===\nFAILED tests/t.py::test_a - assert 1 == 2\nFAILED tests/t.py::test_b - TypeError: bad operand\nFAILED tests/t.py::test_c - Failed: DID NOT RAISE <class 'ValueError'>\nERROR tests/t.py::test_d - fixture 'db' not found\n2 failed, 1 passed, 1 error in 0.1s\n";
        let r = classify(Pytest, out);
        let st = |n: &str| r.iter().find(|t| t.name == n).map(|t| t.status);
        assert_eq!(st("tests/t.py::test_a"), Some(Status::AssertFail));
        assert_eq!(st("tests/t.py::test_b"), Some(Status::Error));
        assert_eq!(st("tests/t.py::test_c"), Some(Status::AssertFail));
        assert_eq!(st("tests/t.py::test_d"), Some(Status::Error));
        let v = classify(Pytest, "tests/t.py::test_a PASSED   [ 50%]\ntests/t.py::test_b SKIPPED (why) [100%]\n");
        assert_eq!(v, vec![TestResult { name: "tests/t.py::test_a".into(), status: Status::Pass }, TestResult { name: "tests/t.py::test_b".into(), status: Status::Skip }]);
    }

    #[test]
    fn classify_unittest_and_django() {
        let out = "test_a (pkg.tests.T) ... ok\ntest_b (pkg.tests.T.test_b) ... FAIL\ntest_c (pkg.tests.T)\nDoes c. ... ERROR\ntest_d (pkg.tests.T) ... skipped 'no db'\n\n======================================================================\nFAIL: test_b (pkg.tests.T.test_b)\n----------------------------------------------------------------------\nTraceback (most recent call last):\nAssertionError: 1 != 2\n\n======================================================================\nERROR: test_e (pkg.tests.U)\n----------------------------------------------------------------------\nImportError: cannot import name 'x'\n\nRan 5 tests in 0.01s\n\nFAILED (failures=1, errors=2, skipped=1)\n";
        let r = classify(DjangoRuntests, out);
        let st = |n: &str| r.iter().find(|t| t.name == n).map(|t| t.status);
        assert_eq!(st("pkg.tests.T.test_a"), Some(Status::Pass));
        assert_eq!(st("pkg.tests.T.test_b"), Some(Status::AssertFail));
        assert_eq!(st("pkg.tests.T.test_c"), Some(Status::Error));
        assert_eq!(st("pkg.tests.T.test_d"), Some(Status::Skip));
        assert_eq!(st("pkg.tests.U.test_e"), Some(Status::Error));
        assert_eq!(r.iter().filter(|t| t.name == "pkg.tests.T.test_b").count(), 1);
    }

    #[test]
    fn classify_sympy_cargo_js_go() {
        let s = "sympy/core/tests/test_x.py[3] .FE  [FAIL]\n\n________________________________________________________________________________\n__________ sympy/core/tests/test_x.py:test_exc __________\nTraceback (most recent call last):\n  File \"sympy/core/tests/test_x.py\", line 9, in test_exc\n    1/0\nZeroDivisionError: division by zero\n________________________________________________________________________________\n__________ sympy/core/tests/test_x.py:test_bad __________\nTraceback (most recent call last):\n  File \"sympy/core/tests/test_x.py\", line 5, in test_bad\n    assert f(1) == 2\nAssertionError\n\n======= tests finished: 1 passed, 1 failed, 1 exceptions, in 0.20 seconds =======\nDO *NOT* COMMIT!\n";
        let r = classify(SympyBinTest, s);
        assert_eq!(
            r,
            vec![
                TestResult { name: "sympy/core/tests/test_x.py::test_exc".into(), status: Status::Error },
                TestResult { name: "sympy/core/tests/test_x.py::test_bad".into(), status: Status::AssertFail }
            ]
        );
        let c = classify(Cargo, "test a::b ... ok\ntest a::c ... FAILED\ntest a::d ... ignored, slow\n");
        assert_eq!(c.iter().map(|t| t.status).collect::<Vec<_>>(), vec![Status::Pass, Status::AssertFail, Status::Skip]);
        let j = classify(Npm, "  \u{2713} adds (3 ms)\n  \u{2715} subtracts (1 ms)\nok 1 - tap pass\nnot ok 2 - tap fail\n");
        assert_eq!(
            j.iter().map(|t| (t.name.as_str(), t.status)).collect::<Vec<_>>(),
            vec![("adds", Status::Pass), ("subtracts", Status::AssertFail), ("tap pass", Status::Pass), ("tap fail", Status::AssertFail)]
        );
        let g = classify(Go, "--- PASS: TestA (0.00s)\n--- FAIL: TestB (0.00s)\n    --- SKIP: TestB/sub (0.00s)\n");
        assert_eq!(g.len(), 3);
        assert!(classify(Other, "FAILED x::y").is_empty());
    }

    #[test]
    fn unavailable_tools_and_modules() {
        let npm = "\n> x@1.0.0 test\n> eslint .\n\n'eslint' is not recognized as an internal or external command,\noperable program or batch file.\n";
        assert_eq!(unavailable("npm run test --silent", 1, npm).as_deref(), Some("eslint"));
        assert_eq!(unavailable("npm run test --silent", 127, "sh: 1: eslint: not found\n").as_deref(), Some("eslint"));
        assert_eq!(unavailable("npm test", 127, "/bin/sh: eslint: not found\n").as_deref(), Some("eslint"));
        assert_eq!(unavailable("eslint .", 127, "bash: line 1: eslint: command not found\n").as_deref(), Some("eslint"));
        assert_eq!(unavailable("python -m pytest -q", 1, "C:\\env\\Scripts\\python.exe: No module named pytest\n").as_deref(), Some("pytest"));
        assert_eq!(unavailable("python -m pytest -q", 1, "/usr/bin/python3: No module named pytest\n").as_deref(), Some("pytest"));
        assert_eq!(unavailable("python -m pytest -q", 9009, "Python was not found; run without arguments to install from the Microsoft Store\n").as_deref(), Some("python"));
        assert_eq!(unavailable("pytest -q", 9009, "").as_deref(), Some("pytest"));
        assert_eq!(unavailable("FOO=1 pytest -q", 127, "").as_deref(), Some("pytest"));
        assert_eq!(unavailable("'C:/x/pytest.exe' -q", 1, "'C:\\x\\pytest.exe' is not recognized as an internal or external command,\n").as_deref(), Some("pytest"));
        // The user's own import error inside a test is a failure.
        let own = "E\n======================================================================\nERROR: test_a (tests.test_x)\n----------------------------------------------------------------------\nTraceback (most recent call last):\nModuleNotFoundError: No module named 'mypkg'\n\nRan 1 test in 0.001s\n\nFAILED (errors=1)\n";
        assert_eq!(unavailable("python -m unittest", 1, own), None);
        let collect = "ImportError while importing test module 'tests/test_x.py'.\nE   ModuleNotFoundError: No module named 'mypkg'\n1 error in 0.1s\n";
        assert_eq!(unavailable("python -m pytest -q", 2, collect), None);
        // A traceback from the runner script at startup (the user's code) is a failure.
        let startup = "Traceback (most recent call last):\n  File \"tests/runtests.py\", line 3, in <module>\n    import django\nModuleNotFoundError: No module named 'django'\n";
        assert_eq!(unavailable("python tests/runtests.py --parallel 1", 1, startup), None);
        // Tests ran: a tool missing in one test does not make the runner unavailable.
        let ran = "'msgfmt' is not recognized as an internal or external command,\nRan 3 tests in 0.1s\n\nFAILED (failures=1)\n";
        assert_eq!(unavailable("python tests/runtests.py", 1, ran), None);
        assert_eq!(unavailable("python -m pytest", 0, "'x' is not recognized as an internal or external command"), None);
        assert_eq!(unavailable("python -m pytest", 1, "1 failed in 0.1s"), None);
    }
}
