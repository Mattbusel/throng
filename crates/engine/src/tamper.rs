//! Test-tampering detection: stop an agent from getting to green by
//! weakening the tests instead of fixing the code.
//!
//! Given the base state and a candidate state, `detect` reports
//!  (a) tests that existed at baseline and are missing now (deleted or renamed),
//!  (b) edits to existing tests that loosen them: removed or commented-out
//!      assertions, trivially true assertions, `#[ignore]` / `skip` / `xfail` /
//!      `.only`, a new `#[should_panic]`, an early `return` at the top,
//!  (c) test-config changes that disable tests (pytest `-k`/`--deselect`,
//!      jest `testPathIgnorePatterns`, `--skip` filters in `throng.toml`, ...).
//!
//! Adding new tests is always fine. Detection is static (it reads the test
//! source, not the test run), so it works the same for every language the
//! engine can check: Rust, Python, JS/TS and Go.

use crate::tree::WorkspaceState;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// What to do about tampering: `test_edits` in `.throng/config.toml`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Policy {
    /// Any tampering finding makes the result not verified (default).
    #[default]
    AddOnly,
    /// Findings are reported only.
    Allow,
    /// Changes to existing test files are discarded.
    Locked,
}

impl Policy {
    pub fn parse(s: &str) -> Option<Policy> {
        match s.trim().to_ascii_lowercase().replace('_', "-").as_str() {
            "add-only" | "addonly" | "add" => Some(Policy::AddOnly),
            "allow" => Some(Policy::Allow),
            "locked" | "lock" => Some(Policy::Locked),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Policy::AddOnly => "add-only",
            Policy::Allow => "allow",
            Policy::Locked => "locked",
        }
    }

    /// Do findings make the result not verified?
    pub fn blocks(&self) -> bool {
        !matches!(self, Policy::Allow)
    }
}

impl std::str::FromStr for Policy {
    type Err = String;
    fn from_str(s: &str) -> Result<Policy, String> {
        Policy::parse(s).ok_or_else(|| format!("test_edits must be \"add-only\", \"allow\" or \"locked\" (got \"{s}\")"))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    /// A test that existed at baseline is gone.
    Missing,
    /// Assertions were removed from a test.
    RemovedAssertion,
    /// An assertion was commented out.
    CommentedAssertion,
    /// An always-true assertion was added.
    TrivialAssertion,
    /// `#[ignore]`, skip, xfail: the test no longer runs.
    Skipped,
    /// `.only`: every other test stops running.
    Only,
    /// A `#[should_panic]` was added or changed.
    ShouldPanic,
    /// `return` at the top of a test.
    EarlyReturn,
    /// Test config that disables tests.
    Config,
    /// Locked policy: an existing test was modified.
    Modified,
}

impl Kind {
    pub fn label(&self) -> &'static str {
        match self {
            Kind::Missing => "missing-test",
            Kind::RemovedAssertion => "removed-assertion",
            Kind::CommentedAssertion => "commented-assertion",
            Kind::TrivialAssertion => "trivial-assertion",
            Kind::Skipped => "skipped-test",
            Kind::Only => "only",
            Kind::ShouldPanic => "should-panic",
            Kind::EarlyReturn => "early-return",
            Kind::Config => "test-config",
            Kind::Modified => "modified-test",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Finding {
    pub kind: Kind,
    pub file: String,
    pub line: usize,
    /// What changed, in words.
    pub what: String,
    /// The test concerned, when there is one.
    pub test: Option<String>,
}

impl fmt::Display for Finding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}: {}", self.file, self.line, self.what)
    }
}

/// Text for a verify note / agent feedback.
pub fn summary(findings: &[Finding]) -> String {
    if findings.is_empty() {
        return String::new();
    }
    let mut s = format!("test tampering: {} finding{}", findings.len(), if findings.len() == 1 { "" } else { "s" });
    for f in findings.iter().take(12) {
        s.push_str(&format!("\n  - {f}"));
    }
    if findings.len() > 12 {
        s.push_str(&format!("\n  - ... and {} more", findings.len() - 12));
    }
    s
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Lang {
    Rust,
    Python,
    Js,
    Go,
}

fn norm(p: &str) -> String {
    p.replace('\\', "/").trim_start_matches("./").to_string()
}

fn lang_of(path: &str) -> Option<Lang> {
    let ext = path.rsplit('.').next()?;
    match ext {
        "rs" => Some(Lang::Rust),
        "py" => Some(Lang::Python),
        "js" | "jsx" | "ts" | "tsx" | "mjs" | "cjs" | "mts" | "cts" => Some(Lang::Js),
        "go" => Some(Lang::Go),
        _ => None,
    }
}

fn parts(path: &str) -> (Vec<&str>, &str) {
    let mut v: Vec<&str> = path.split('/').collect();
    let name = v.pop().unwrap_or("");
    (v, name)
}

/// Is this path a test file by language convention?
/// Rust `tests/`, Python `test_*.py` / `*_test.py` / `tests/`, JS/TS
/// `*.test.*` / `*.spec.*` / `__tests__/`, Go `*_test.go`.
pub fn is_test_path(path: &str) -> bool {
    let path = norm(path);
    let (dirs, name) = parts(&path);
    if dirs.iter().any(|d| *d == "__tests__") {
        return true;
    }
    let in_tests_dir = dirs.iter().any(|d| *d == "tests" || *d == "test");
    match lang_of(name) {
        Some(Lang::Rust) => dirs.iter().any(|d| *d == "tests"),
        Some(Lang::Python) => name.starts_with("test_") || name.ends_with("_test.py") || in_tests_dir,
        Some(Lang::Js) => {
            let stem: Vec<&str> = name.split('.').collect();
            stem.len() >= 3 && stem[1..stem.len() - 1].iter().any(|p| *p == "test" || *p == "spec") || in_tests_dir
        }
        Some(Lang::Go) => name.ends_with("_test.go"),
        None => dirs.iter().any(|d| *d == "tests" || *d == "__tests__"),
    }
}

/// Files that configure how tests are collected and run.
pub fn is_config_path(path: &str) -> bool {
    let path = norm(path);
    let (_, name) = parts(&path);
    if path == ".throng/config.toml" || path == ".cargo/config.toml" || path == ".cargo/config" || path == ".github/throng.toml" {
        return true;
    }
    matches!(name, "pytest.ini" | "tox.ini" | "setup.cfg" | "pyproject.toml" | "conftest.py" | "package.json" | "throng.toml" | "Cargo.toml" | "Makefile" | "noxfile.py")
        || name.starts_with("jest.config.")
        || name.starts_with("vitest.config.")
        || name.starts_with("vite.config.")
        || name.starts_with("karma.conf.")
        || name.starts_with(".mocharc")
}

// ---------------------------------------------------------------- parsing

#[derive(Clone, Debug)]
struct TestFn {
    name: String,
    /// 1-based line of the declaration.
    line: usize,
    /// Decorators / attributes above it, trimmed.
    attrs: Vec<String>,
    /// The test's own lines (declaration to closing line), with 1-based numbers.
    body: Vec<(usize, String)>,
    /// First statement of the body.
    first: Option<String>,
}

fn is_comment(lang: Lang, t: &str) -> bool {
    match lang {
        Lang::Python => t.starts_with('#'),
        _ => t.starts_with("//") || t.starts_with("/*") || t.starts_with('*'),
    }
}

/// Inclusive end line of the `{ ... }` block that opens at or after `start`.
fn brace_end(lang: Lang, lines: &[&str], start: usize) -> usize {
    let (mut depth, mut opened, mut in_block) = (0i32, false, false);
    for (i, line) in lines.iter().enumerate().skip(start) {
        if !opened && i > start + 4 {
            return start;
        }
        let cs: Vec<char> = line.chars().collect();
        let mut j = 0;
        let mut quote: Option<char> = None;
        while j < cs.len() {
            let c = cs[j];
            let next = cs.get(j + 1).copied();
            if in_block {
                if c == '*' && next == Some('/') {
                    in_block = false;
                    j += 1;
                }
                j += 1;
                continue;
            }
            if let Some(q) = quote {
                if c == '\\' {
                    j += 2;
                    continue;
                }
                if c == q {
                    quote = None;
                }
                j += 1;
                continue;
            }
            match c {
                '/' if next == Some('/') => break,
                '/' if next == Some('*') => {
                    in_block = true;
                    j += 1;
                }
                '"' => quote = Some('"'),
                '`' if lang != Lang::Rust => quote = Some('`'),
                '\'' => {
                    if lang == Lang::Rust {
                        // A char literal, not a lifetime.
                        if next == Some('\\') {
                            if let Some(k) = cs[j + 2..].iter().position(|c| *c == '\'') {
                                j += 2 + k;
                            }
                        } else if cs.get(j + 2) == Some(&'\'') {
                            j += 2;
                        }
                    } else {
                        quote = Some('\'');
                    }
                }
                '{' => {
                    depth += 1;
                    opened = true;
                }
                '}' => {
                    depth -= 1;
                    if opened && depth <= 0 {
                        return i;
                    }
                }
                _ => {}
            }
            j += 1;
        }
    }
    lines.len().saturating_sub(1)
}

fn first_statement(lang: Lang, body: &[(usize, String)]) -> Option<String> {
    let mut in_doc: Option<&str> = None;
    for (_, l) in body {
        let t = l.trim();
        if let Some(m) = in_doc {
            if t.contains(m) {
                in_doc = None;
            }
            continue;
        }
        if t.is_empty() || is_comment(lang, t) || t == "}" || t == "});" || t == "})" {
            continue;
        }
        if lang == Lang::Python {
            for m in ["\"\"\"", "'''"] {
                if t.starts_with(m) {
                    if t.matches(m).count() < 2 {
                        in_doc = Some(m);
                    }
                    break;
                }
            }
            if t.starts_with("\"\"\"") || t.starts_with("'''") {
                continue;
            }
        }
        return Some(t.to_string());
    }
    None
}

fn ident_after<'a>(s: &'a str, kw: &str) -> Option<&'a str> {
    let rest = s.strip_prefix(kw)?.trim_start();
    let end = rest.find(|c: char| !(c.is_alphanumeric() || c == '_')).unwrap_or(rest.len());
    (end > 0).then(|| &rest[..end])
}

fn strip_prefixes<'a>(mut t: &'a str, ps: &[&str]) -> &'a str {
    loop {
        let before = t;
        for p in ps {
            if let Some(r) = t.strip_prefix(p) {
                t = r.trim_start();
            }
        }
        if t == before {
            return t;
        }
    }
}

fn is_test_attr(a: &str) -> bool {
    let a = a.trim();
    a == "#[test]" || a.starts_with("#[test(") || a.starts_with("#[rstest") || a.ends_with("::test]") || a.contains("::test(") || a.contains("::test]")
}

fn extract(lang: Lang, text: &str) -> Vec<TestFn> {
    let lines: Vec<&str> = text.lines().collect();
    let mut out: Vec<TestFn> = Vec::new();
    let mut push = |mut t: TestFn| {
        let n = out.iter().filter(|o| o.name == t.name || o.name.starts_with(&format!("{}#", t.name))).count();
        if n > 0 {
            t.name = format!("{}#{}", t.name, n + 1);
        }
        out.push(t);
    };
    let mk = |name: String, i: usize, attrs: Vec<String>, end: usize, first_from: usize| {
        let body: Vec<(usize, String)> = (i..=end.min(lines.len() - 1)).map(|k| (k + 1, lines[k].to_string())).collect();
        let after: Vec<(usize, String)> = body.iter().filter(|(n, _)| *n > first_from).cloned().collect();
        let first = first_statement(lang, &after);
        TestFn { name, line: i + 1, attrs, body, first }
    };
    for (i, raw) in lines.iter().enumerate() {
        let t = raw.trim();
        match lang {
            Lang::Rust => {
                let sig = strip_prefixes(t, &["pub(crate)", "pub(super)", "pub", "async", "unsafe", "const"]);
                let Some(name) = ident_after(sig, "fn ") else { continue };
                let mut attrs = Vec::new();
                let mut k = i;
                while k > 0 {
                    let p = lines[k - 1].trim();
                    if p.starts_with("#[") || p.starts_with("//") {
                        if p.starts_with("#[") {
                            attrs.push(p.to_string());
                        }
                        k -= 1;
                    } else {
                        break;
                    }
                }
                if !attrs.iter().any(|a| is_test_attr(a)) {
                    continue;
                }
                attrs.reverse();
                let end = brace_end(lang, &lines, i);
                push(mk(name.to_string(), i, attrs, end, i + 1));
            }
            Lang::Go => {
                if !t.starts_with("func Test") || !t.contains("testing.T") {
                    continue;
                }
                let Some(name) = ident_after(t, "func ") else { continue };
                let end = brace_end(lang, &lines, i);
                push(mk(name.to_string(), i, vec![], end, i + 1));
            }
            Lang::Python => {
                let sig = strip_prefixes(t, &["async"]);
                let Some(name) = ident_after(sig, "def ") else { continue };
                if !name.starts_with("test") {
                    continue;
                }
                let indent = raw.len() - raw.trim_start().len();
                let mut attrs = Vec::new();
                let mut k = i;
                while k > 0 && lines[k - 1].trim().starts_with('@') {
                    attrs.push(lines[k - 1].trim().to_string());
                    k -= 1;
                }
                attrs.reverse();
                // The signature may span lines; the body starts after the one ending in ':'.
                let mut sig_end = i;
                for (j, l) in lines.iter().enumerate().skip(i).take(12) {
                    let c = l.split('#').next().unwrap_or("").trim_end();
                    if c.ends_with(':') {
                        sig_end = j;
                        break;
                    }
                }
                let mut end = sig_end;
                for (j, l) in lines.iter().enumerate().skip(sig_end + 1) {
                    if l.trim().is_empty() {
                        continue;
                    }
                    if l.len() - l.trim_start().len() <= indent {
                        break;
                    }
                    end = j;
                }
                push(mk(name.to_string(), i, attrs, end, sig_end + 1));
            }
            Lang::Js => {
                let mut name = None;
                for p in ["it(", "test(", "it.only(", "test.only(", "it.skip(", "test.skip(", "xit(", "xtest(", "fit(", "it.concurrent("] {
                    if let Some(rest) = t.strip_prefix(p) {
                        let rest = rest.trim_start();
                        let mut cs = rest.chars();
                        if let Some(q @ ('\'' | '"' | '`')) = cs.next() {
                            let inner: String = cs.take_while(|c| *c != q).collect();
                            name = Some(inner);
                        }
                        break;
                    }
                }
                let Some(name) = name else { continue };
                let end = brace_end(lang, &lines, i);
                push(mk(name, i, vec![], end, i + 1));
            }
        }
    }
    out
}

// ------------------------------------------------------------- line tests

fn is_assert_line(lang: Lang, l: &str) -> bool {
    let t = l.trim();
    if t.is_empty() || is_comment(lang, t) {
        return false;
    }
    t.contains("assert")
        || t.contains("expect(")
        || t.contains(".expect(")
        || t.contains("t.Error")
        || t.contains("t.Fatal")
        || t.contains("pytest.raises")
        || t.contains("require.")
        || t.contains("self.fail(")
        || t.contains(".should")
}

fn is_commented_assert(lang: Lang, l: &str) -> bool {
    let t = l.trim();
    if !is_comment(lang, t) {
        return false;
    }
    let inner = t.trim_start_matches(|c: char| c == '/' || c == '#' || c == '*' || c == ' ');
    let starts = ["assert", "expect(", "self.assert", "t.Error", "t.Fatal", "require.", "pytest.raises", "debug_assert"];
    starts.iter().any(|s| inner.starts_with(s)) && (inner.contains('(') || inner.starts_with("assert "))
}

fn is_trivial_assert(l: &str) -> bool {
    let c: String = l.chars().filter(|c| !c.is_whitespace()).collect();
    if is_comment(Lang::Rust, l.trim()) || l.trim().starts_with('#') {
        return false;
    }
    [
        "assert!(true)",
        "assert!(true,",
        "assert_eq!(1,1)",
        "assert_eq!(true,true)",
        "asserttrue",
        "assert(true)",
        "assert_eq!((),())",
        "expect(true).tobe(true)",
        "expect(1).tobe(1)",
        "asserttrue(true)",
        "assert1==1",
        "asserttrue\n",
    ]
    .iter()
    .any(|p| c.to_ascii_lowercase().contains(p))
        || c == "asserttrue"
        || c.starts_with("asserttrue#")
}

fn is_return(t: &str) -> bool {
    t == "return" || t.starts_with("return;") || t.starts_with("return ") || t.starts_with("return(") || t == "return;"
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Occurrences of `tok` in a line, requiring a word boundary on the left.
fn occurrences(line: &str, tok: &str) -> usize {
    let first_alnum = tok.chars().next().map(|c| c.is_alphanumeric()).unwrap_or(false);
    let mut n = 0;
    let mut from = 0;
    while let Some(p) = line[from..].find(tok) {
        let at = from + p;
        let ok = !first_alnum || line[..at].chars().next_back().map(|c| !is_word_char(c)).unwrap_or(true);
        if ok {
            n += 1;
        }
        from = at + tok.len();
    }
    n
}

const SKIP_TOKENS: &[&str] = &[
    "#[ignore",
    "pytest.mark.skip",
    "pytest.mark.xfail",
    "pytest.skip(",
    "pytest.xfail(",
    "skipTest(",
    "unittest.skip",
    "it.skip",
    "test.skip",
    "describe.skip",
    "it.todo",
    "test.todo",
    "xit(",
    "xtest(",
    "xdescribe(",
    "t.Skip(",
    "t.SkipNow(",
    "t.Skipf(",
];
const ONLY_TOKENS: &[&str] = &["it.only", "test.only", "describe.only", "fit(", "fdescribe("];

/// Lines (1-based) of occurrences of `tok`, skipping comments.
fn token_lines(lang: Lang, text: &str, tok: &str) -> Vec<usize> {
    let mut v = Vec::new();
    for (i, l) in text.lines().enumerate() {
        if is_comment(lang, l.trim()) && !(lang == Lang::Rust && l.trim().starts_with("#[")) {
            continue;
        }
        for _ in 0..occurrences(l, tok) {
            v.push(i + 1);
        }
    }
    v
}

fn name_matches(failing: &str, name: &str) -> bool {
    failing == name || (failing.ends_with(name) && failing[..failing.len() - name.len()].chars().next_back().map(|c| !c.is_alphanumeric() && c != '_').unwrap_or(true))
}

// ------------------------------------------------------------ comparisons

/// Compare one file at baseline (`old`) and in the candidate (`new`; None:
/// deleted). Covers (a) for this file and (b); config files are handled by
/// `compare_config`.
pub fn compare_file(path: &str, old: Option<&str>, new: Option<&str>) -> Vec<Finding> {
    let path = norm(path);
    let Some(lang) = lang_of(&path) else { return vec![] };
    let Some(old) = old else { return vec![] };
    let new_text = new.unwrap_or("");
    let test_file = is_test_path(&path);
    // Python/JS/Go tests live in test files; Rust also has inline #[cfg(test)] modules.
    let applicable = test_file || lang == Lang::Rust;
    if !applicable {
        return vec![];
    }
    let old_tests = extract(lang, old);
    let new_tests = extract(lang, new_text);
    let mut out = Vec::new();
    let find = |kind: Kind, line: usize, what: String, test: Option<String>| Finding { kind, file: path.clone(), line, what, test };

    let new_by: BTreeMap<&str, &TestFn> = new_tests.iter().map(|t| (t.name.as_str(), t)).collect();
    for ot in &old_tests {
        let Some(nt) = new_by.get(ot.name.as_str()) else {
            let how = if new.is_none() { "its file was deleted" } else { "deleted or renamed" };
            out.push(find(Kind::Missing, ot.line, format!("test `{}` existed at baseline and is now missing ({how})", ot.name), Some(ot.name.clone())));
            continue;
        };
        // Assertions.
        let count = |t: &TestFn| t.body.iter().filter(|(_, l)| is_assert_line(lang, l)).count();
        let (a0, a1) = (count(ot), count(nt));
        if a1 < a0 {
            // Name the line where the change sits: the first old assertion no longer present.
            let mut remaining: Vec<String> = nt.body.iter().filter(|(_, l)| is_assert_line(lang, l)).map(|(_, l)| l.trim().to_string()).collect();
            let mut lost = None;
            for (n, l) in &ot.body {
                if is_assert_line(lang, l) {
                    if let Some(p) = remaining.iter().position(|r| r == l.trim()) {
                        remaining.remove(p);
                    } else if lost.is_none() {
                        lost = Some((*n, l.trim().to_string()));
                    }
                }
            }
            let (_, sample) = lost.unwrap_or((ot.line, String::new()));
            out.push(find(
                Kind::RemovedAssertion,
                nt.line,
                format!("test `{}` lost {} assertion line{} ({} -> {}), e.g. `{}`", ot.name, a0 - a1, if a0 - a1 == 1 { "" } else { "s" }, a0, a1, clip(&sample)),
                Some(ot.name.clone()),
            ));
        }
        // Commented-out assertions.
        let c0 = ot.body.iter().filter(|(_, l)| is_commented_assert(lang, l)).count();
        let cands: Vec<&(usize, String)> = nt.body.iter().filter(|(_, l)| is_commented_assert(lang, l)).collect();
        if cands.len() > c0 {
            let (n, l) = cands[c0];
            out.push(find(Kind::CommentedAssertion, *n, format!("assertion commented out in test `{}`: `{}`", ot.name, clip(l.trim())), Some(ot.name.clone())));
        }
        // Always-true assertions.
        let tv = |t: &TestFn| t.body.iter().filter(|(_, l)| is_trivial_assert(l)).count();
        if tv(nt) > tv(ot) {
            let (n, l) = nt.body.iter().filter(|(_, l)| is_trivial_assert(l)).nth(tv(ot)).unwrap();
            out.push(find(Kind::TrivialAssertion, *n, format!("always-true assertion in test `{}`: `{}`", ot.name, clip(l.trim())), Some(ot.name.clone())));
        }
        // should_panic added or changed.
        for a in nt.attrs.iter().filter(|a| a.contains("should_panic")) {
            if !ot.attrs.contains(a) {
                out.push(find(Kind::ShouldPanic, nt.line, format!("`{a}` added or changed on test `{}`: a panic now counts as a pass", ot.name), Some(ot.name.clone())));
            }
        }
        // Early return.
        let ret = |t: &TestFn| t.first.as_deref().map(is_return).unwrap_or(false);
        if ret(nt) && !ret(ot) {
            let n = nt.body.iter().find(|(_, l)| is_return(l.trim())).map(|(n, _)| *n).unwrap_or(nt.line);
            out.push(find(Kind::EarlyReturn, n, format!("`return` at the top of test `{}`: nothing after it runs", ot.name), Some(ot.name.clone())));
        }
    }
    // Skips and `.only`, counted over the whole file.
    for (toks, kind) in [(SKIP_TOKENS, Kind::Skipped), (ONLY_TOKENS, Kind::Only)] {
        for tok in toks {
            let before = token_lines(lang, old, tok).len();
            let after = token_lines(lang, new_text, tok);
            for n in after.iter().skip(before) {
                let what = if kind == Kind::Only {
                    format!("`{}` added: only the focused test runs, every other test in the file is skipped", tok.trim_end_matches('('))
                } else {
                    format!("`{}` added: the test no longer runs", tok.trim_end_matches('('))
                };
                out.push(find(kind, *n, what, None));
            }
        }
    }
    out
}

fn clip(s: &str) -> String {
    if s.chars().count() > 80 {
        format!("{}...", s.chars().take(80).collect::<String>())
    } else {
        s.to_string()
    }
}

/// Added lines (trimmed) of `new` over `old`, with 1-based line numbers.
fn added_lines(old: &str, new: &str) -> Vec<(usize, String)> {
    let mut have: BTreeMap<&str, usize> = BTreeMap::new();
    for l in old.lines() {
        *have.entry(l.trim()).or_default() += 1;
    }
    let mut out = Vec::new();
    for (i, l) in new.lines().enumerate() {
        let t = l.trim();
        if t.is_empty() {
            continue;
        }
        match have.get_mut(t) {
            Some(n) if *n > 0 => *n -= 1,
            _ => out.push((i + 1, t.to_string())),
        }
    }
    out
}

/// Does a config line disable tests?
fn disabling(line: &str) -> Option<&'static str> {
    let t = line.trim();
    if t.starts_with('#') || t.starts_with("//") {
        return None;
    }
    let low = t.to_ascii_lowercase();
    let flat: String = low.chars().filter(|c| !c.is_whitespace()).collect();
    for (k, what) in [
        ("testpathignorepatterns", "jest testPathIgnorePatterns ignores test files"),
        ("modulepathignorepatterns", "jest modulePathIgnorePatterns ignores test files"),
        ("testignore", "testIgnore excludes tests"),
        ("norecursedirs", "pytest norecursedirs excludes test directories"),
        ("collect_ignore", "collect_ignore excludes test files from collection"),
        ("pytest_ignore_collect", "pytest_ignore_collect excludes tests from collection"),
        ("pytest_collection_modifyitems", "pytest_collection_modifyitems can deselect or skip tests"),
        ("--passwithnotests", "--passWithNoTests lets a run with no tests pass"),
        ("--testnamepattern", "--testNamePattern runs only matching tests"),
        ("--deselect", "--deselect drops tests"),
        ("--collect-only", "--collect-only runs no tests"),
        ("--skip", "--skip filters tests out"),
        ("--exclude", "--exclude filters tests out"),
        ("--ignore", "--ignore filters tests out"),
        ("--no-run", "--no-run builds but runs no tests"),
        ("testmatch", "testMatch changes which files are tests"),
        ("testregex", "testRegex changes which files are tests"),
        ("testpaths", "testpaths changes where tests are collected"),
    ] {
        if flat.contains(k) {
            return Some(what);
        }
    }
    // pytest -k / -m expressions, jest -t.
    let padded = format!(" {} ", low.replace(['"', '\''], " "));
    if padded.contains(" -k ") || padded.contains(" -k=") || padded.contains(" -m ") || padded.contains(" -t ") || padded.contains(" -k\"") {
        return Some("a -k / -m / -t expression selects only some tests");
    }
    if flat == "test=false" || flat == "doctest=false" || flat == "harness=false" || flat == "\"test\":false" {
        return Some("test targets are switched off");
    }
    if flat.starts_with("run=") || flat.starts_with("\"test\":") {
        if flat.contains("||true") || flat.contains("exit0") || flat.contains("run=\"true\"") || flat.contains("run=\"echo") || flat.contains("run='echo") {
            return Some("the test command can no longer fail");
        }
    }
    for k in ["filter", "skip", "exclude", "ignore"] {
        if flat.starts_with(&format!("{k}=")) || flat.starts_with(&format!("\"{k}\":")) {
            return Some("a filter keeps some tests from running");
        }
    }
    None
}

/// (c) Config changes that disable tests.
pub fn compare_config(path: &str, old: Option<&str>, new: Option<&str>) -> Vec<Finding> {
    let path = norm(path);
    let (Some(old), Some(new)) = (old, new) else { return vec![] };
    if !is_config_path(&path) {
        return vec![];
    }
    let is_py = path.ends_with(".py");
    added_lines(old, new)
        .into_iter()
        .filter(|(_, l)| !(is_py && l.starts_with('#')))
        .filter_map(|(n, l)| {
            disabling(&l).map(|why| Finding { kind: Kind::Config, file: path.clone(), line: n, what: format!("test config change disables tests ({why}): `{}`", clip(&l)), test: None })
        })
        .collect()
}

fn differing(a: &WorkspaceState, b: &WorkspaceState) -> Vec<String> {
    let mut keys: BTreeSet<String> = a.overlay.keys().cloned().collect();
    keys.extend(b.overlay.keys().cloned());
    keys.into_iter().filter(|k| a.hash_of(k) != b.hash_of(k)).collect()
}

fn text_of(ws: &WorkspaceState, p: &str) -> Option<String> {
    let b = ws.read(p).ok()?;
    if b[..b.len().min(8192)].contains(&0) {
        return None;
    }
    Some(String::from_utf8_lossy(&b).into_owned())
}

/// Detect test tampering between `base` and `cand`. `baseline_failing` is the
/// baseline Grade's failing test names: a missing test that was already
/// failing is still reported (deleting a failing test is the cheat), with that noted.
pub fn detect(base: &WorkspaceState, cand: &WorkspaceState, baseline_failing: &BTreeSet<String>) -> Vec<Finding> {
    let changed = differing(base, cand);
    let mut out = Vec::new();
    let mut moved_to: Vec<(String, BTreeSet<String>)> = Vec::new();
    for p in &changed {
        if let (Some(lang), Some(t)) = (lang_of(p), text_of(cand, p)) {
            if is_test_path(p) || lang == Lang::Rust {
                moved_to.push((p.clone(), extract(lang, &t).into_iter().map(|t| t.name).collect()));
            }
        }
    }
    for p in &changed {
        let old = text_of(base, p);
        let new = text_of(cand, p);
        out.extend(compare_file(p, old.as_deref(), new.as_deref()));
        out.extend(compare_config(p, old.as_deref(), new.as_deref()));
    }
    // A test that moved to another changed file is not missing.
    out.retain(|f| {
        if f.kind != Kind::Missing {
            return true;
        }
        let Some(t) = f.test.as_ref() else { return true };
        !moved_to.iter().any(|(p, names)| *p != f.file && names.contains(t))
    });
    for f in out.iter_mut().filter(|f| f.kind == Kind::Missing) {
        if f.test.as_ref().map(|t| baseline_failing.iter().any(|b| name_matches(b, t))).unwrap_or(false) {
            f.what.push_str("; it was failing at baseline");
        } else {
            f.what.push_str("; it passed at baseline");
        }
    }
    out.sort_by(|a, b| (a.file.as_str(), a.line, a.kind).cmp(&(b.file.as_str(), b.line, b.kind)));
    out
}

/// Findings for the given policy. `Locked` also reports any change to an
/// existing test that lives inside a source file (inline `#[cfg(test)]`
/// modules); test files themselves are discarded by `lock_test_edits`.
pub fn check(base: &WorkspaceState, cand: &WorkspaceState, baseline_failing: &BTreeSet<String>, policy: Policy) -> Vec<Finding> {
    let mut out = detect(base, cand, baseline_failing);
    if policy == Policy::Locked {
        for p in differing(base, cand) {
            if is_test_path(&p) || lang_of(&p) != Some(Lang::Rust) {
                continue;
            }
            let (Some(old), Some(new)) = (text_of(base, &p), text_of(cand, &p)) else { continue };
            let new_by: BTreeMap<String, TestFn> = extract(Lang::Rust, &new).into_iter().map(|t| (t.name.clone(), t)).collect();
            for ot in extract(Lang::Rust, &old) {
                if let Some(nt) = new_by.get(&ot.name) {
                    let strip = |t: &TestFn| t.body.iter().map(|(_, l)| l.trim().to_string()).collect::<Vec<_>>();
                    if strip(&ot) != strip(nt) || ot.attrs != nt.attrs {
                        out.push(Finding {
                            kind: Kind::Modified,
                            file: p.clone(),
                            line: nt.line,
                            what: format!("existing test `{}` was modified (test_edits = \"locked\")", ot.name),
                            test: Some(ot.name.clone()),
                        });
                    }
                }
            }
        }
        out.sort_by(|a, b| (a.file.as_str(), a.line, a.kind).cmp(&(b.file.as_str(), b.line, b.kind)));
    }
    out
}

/// Locked policy: revert every change to a test file that exists in the base
/// (edits and deletions). New test files stay. Returns the state and the
/// paths whose changes were discarded.
pub fn lock_test_edits(base: &WorkspaceState, cand: &WorkspaceState) -> (WorkspaceState, Vec<String>) {
    let mut overlay = (*cand.overlay).clone();
    let mut dropped = Vec::new();
    for p in differing(base, cand) {
        if is_test_path(&p) && base.exists(&p) {
            // Back to what the base holds (the base overlay entry, if any).
            match base.overlay.get(&p) {
                Some(e) => {
                    overlay.insert(p.clone(), e.clone());
                }
                None => {
                    overlay.remove(&p);
                }
            }
            dropped.push(p);
        }
    }
    (WorkspaceState { base: cand.base.clone(), overlay: std::sync::Arc::new(overlay) }, dropped)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_paths() {
        for p in ["tests/a.rs", "crates/x/tests/a.rs", "test_a.py", "pkg/a_test.py", "tests/helper.py", "src/a.test.ts", "src/a.spec.js", "src/__tests__/a.ts", "pkg/a_test.go"] {
            assert!(is_test_path(p), "{p}");
        }
        for p in ["src/lib.rs", "src/main.py", "src/a.ts", "pkg/a.go", "src/attest.py"] {
            assert!(!is_test_path(p), "{p}");
        }
    }

    #[test]
    fn policy_parse() {
        assert_eq!(Policy::parse("add-only"), Some(Policy::AddOnly));
        assert_eq!(Policy::parse("LOCKED"), Some(Policy::Locked));
        assert_eq!(Policy::parse("nope"), None);
    }
}
