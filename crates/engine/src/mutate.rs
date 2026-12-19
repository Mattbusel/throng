//! Mutation check: proves the tests would catch a bug in the changed code.
//!
//! Given a workspace state, its base and the changed Rust files, generate up
//! to N small mutants on the *changed lines only* (flip a comparison, swap
//! `+`/`-`, swap `&&`/`||`, flip a boolean literal, bump an integer literal,
//! delete a `!`), run the project's test profile on each through the normal
//! engine path (cache and slots apply, `Priority::Speculative`) and report
//! killed (a test failed), survived (all tests pass) or invalid (does not
//! compile). Score = killed / (killed + survived). Generation is
//! deterministic: same input, same mutants.

use crate::cache::UnitResult;
use crate::tree::{hex, WorkspaceState};
use crate::{CheckResult, Engine, Outcome, Priority, Project, ProjectKind};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Instant;

pub const DEFAULT_MAX_MUTANTS: usize = 12;
/// Score the "mutation" profile needs to report ok when no gate is configured.
pub const DEFAULT_GATE: f64 = 0.6;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Mutant {
    pub file: String,
    /// 1-based line.
    pub line: usize,
    pub col: usize,
    /// Operator family: "cmp", "arith", "logic", "bool", "int", "not".
    pub kind: String,
    pub before: String,
    pub after: String,
    /// The trimmed source line the edit is on.
    pub text: String,
}

impl Mutant {
    pub fn describe(&self) -> String {
        if self.after.is_empty() {
            format!("{}:{}: delete `{}` in `{}`", self.file, self.line, self.before, self.text)
        } else {
            format!("{}:{}: `{}` -> `{}` in `{}`", self.file, self.line, self.before, self.after, self.text)
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MutantOutcome {
    Killed,
    Survived,
    Invalid,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MutantResult {
    pub mutant: Mutant,
    pub outcome: MutantOutcome,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct MutationReport {
    pub results: Vec<MutantResult>,
    pub killed: usize,
    pub survived: usize,
    pub invalid: usize,
    /// Why no mutants ran (not Rust, tests already failing, nothing changed...).
    pub note: Option<String>,
}

impl MutationReport {
    /// killed / (killed + survived); None when no mutant was decisive.
    pub fn score(&self) -> Option<f64> {
        let d = self.killed + self.survived;
        if d == 0 {
            None
        } else {
            Some(self.killed as f64 / d as f64)
        }
    }

    pub fn survivors(&self) -> Vec<&Mutant> {
        self.results.iter().filter(|r| r.outcome == MutantOutcome::Survived).map(|r| &r.mutant).collect()
    }

    /// "mutation 9/12 killed" (plus the invalid count when there is one).
    pub fn headline(&self) -> String {
        if self.killed + self.survived == 0 {
            return match &self.note {
                Some(n) => format!("mutation skipped: {n}"),
                None => "mutation: no mutants".to_string(),
            };
        }
        let inv = if self.invalid > 0 { format!(" ({} invalid, not counted)", self.invalid) } else { String::new() };
        format!("mutation {}/{} killed{inv}", self.killed, self.killed + self.survived)
    }

    /// Up to `n` surviving mutants, one per line: file:line, the edit.
    pub fn survivors_text(&self, n: usize) -> String {
        let s = self.survivors();
        let mut out: Vec<String> = s.iter().take(n).map(|m| format!("survived {}", m.describe())).collect();
        if s.len() > n {
            out.push(format!("... and {} more", s.len() - n));
        }
        out.join("\n")
    }

    /// Does the score meet `gate`? Vacuously true when no mutant was decisive.
    pub fn passes(&self, gate: f64) -> bool {
        self.score().map(|s| s + 1e-9 >= gate).unwrap_or(true)
    }

    /// Headline plus the surviving mutants, on one line each.
    pub fn text(&self) -> String {
        let s = self.survivors_text(3);
        if s.is_empty() {
            self.headline()
        } else {
            format!("{}\n{s}", self.headline())
        }
    }
}

// ---------------------------------------------------------------- generation

/// Lines (1-based) of `new` that differ from `old`.
fn changed_lines(old: Option<&str>, new: &str) -> BTreeSet<usize> {
    use similar::{ChangeTag, TextDiff};
    let mut set = BTreeSet::new();
    let old = old.unwrap_or("");
    let d = TextDiff::from_lines(old, new);
    for c in d.iter_all_changes() {
        if c.tag() == ChangeTag::Insert {
            if let Some(i) = c.new_index() {
                set.insert(i + 1);
            }
        }
    }
    set
}

/// Source with comments, strings and char literals blanked (same length, newlines kept).
fn mask(src: &[u8]) -> Vec<u8> {
    let n = src.len();
    let mut m = src.to_vec();
    let blank = |m: &mut Vec<u8>, a: usize, b: usize| {
        for x in &mut m[a..b.min(n)] {
            if *x != b'\n' {
                *x = b' ';
            }
        }
    };
    let mut i = 0;
    while i < n {
        let c = src[i];
        let nx = src.get(i + 1).copied().unwrap_or(0);
        if c == b'/' && nx == b'/' {
            let mut j = i;
            while j < n && src[j] != b'\n' {
                j += 1;
            }
            blank(&mut m, i, j);
            i = j;
        } else if c == b'/' && nx == b'*' {
            let mut depth = 1;
            let mut j = i + 2;
            while j < n && depth > 0 {
                if src[j] == b'/' && src.get(j + 1) == Some(&b'*') {
                    depth += 1;
                    j += 2;
                } else if src[j] == b'*' && src.get(j + 1) == Some(&b'/') {
                    depth -= 1;
                    j += 2;
                } else {
                    j += 1;
                }
            }
            blank(&mut m, i, j);
            i = j;
        } else if c == b'"' || (c == b'r' && (nx == b'"' || nx == b'#') && (i == 0 || !is_ident(src[i - 1]))) || (c == b'b' && nx == b'"') {
            // string literal (raw or normal)
            let mut j = i;
            if c == b'b' {
                j += 1;
            }
            let raw = src[j] == b'r';
            if raw {
                j += 1;
            }
            let mut hashes = 0;
            while raw && j < n && src[j] == b'#' {
                hashes += 1;
                j += 1;
            }
            if j >= n || src[j] != b'"' {
                i += 1;
                continue;
            }
            j += 1;
            loop {
                if j >= n {
                    break;
                }
                if !raw && src[j] == b'\\' {
                    j += 2;
                    continue;
                }
                if src[j] == b'"' {
                    let mut k = 0;
                    while k < hashes && src.get(j + 1 + k) == Some(&b'#') {
                        k += 1;
                    }
                    if k == hashes {
                        j += 1 + hashes;
                        break;
                    }
                }
                j += 1;
            }
            blank(&mut m, i, j);
            i = j;
        } else if c == b'\'' {
            // char literal or lifetime
            if nx == b'\\' {
                let mut j = i + 2;
                while j < n && src[j] != b'\'' {
                    j += 1;
                }
                blank(&mut m, i, j + 1);
                i = j + 1;
            } else if src.get(i + 2) == Some(&b'\'') {
                blank(&mut m, i, i + 3);
                i += 3;
            } else {
                i += 1;
            }
        } else {
            i += 1;
        }
    }
    m
}

fn is_ident(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_'
}

/// Byte ranges of `#[cfg(test)]` / `#[test]` items (never mutated).
fn test_regions(m: &[u8]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    for pat in [&b"#[cfg(test)]"[..], &b"#[test]"[..]] {
        let mut i = 0;
        while i + pat.len() <= m.len() {
            if &m[i..i + pat.len()] == pat {
                let mut j = i + pat.len();
                while j < m.len() && m[j] != b'{' && m[j] != b';' {
                    j += 1;
                }
                if j < m.len() && m[j] == b'{' {
                    let mut depth = 0;
                    while j < m.len() {
                        if m[j] == b'{' {
                            depth += 1;
                        } else if m[j] == b'}' {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        j += 1;
                    }
                }
                out.push((i, j.min(m.len())));
                i = j.max(i + 1);
            } else {
                i += 1;
            }
        }
    }
    out
}

struct Edit {
    start: usize,
    end: usize,
    with: Vec<u8>,
    kind: &'static str,
}

/// Every candidate edit in a masked source, in position order.
fn candidates(m: &[u8]) -> Vec<Edit> {
    let n = m.len();
    let mut out = Vec::new();
    let at = |i: isize| -> u8 {
        if i < 0 || i as usize >= n {
            0
        } else {
            m[i as usize]
        }
    };
    let mut i = 0usize;
    while i < n {
        let c = m[i];
        let p = at(i as isize - 1);
        let nx = at(i as isize + 1);
        let n2 = at(i as isize + 2);
        let mut adv = 1;
        let push = |len: usize, with: &str, kind: &'static str, out: &mut Vec<Edit>| out.push(Edit { start: i, end: i + len, with: with.as_bytes().to_vec(), kind });
        match c {
            b'=' if nx == b'=' && !b"=!<>".contains(&p) && n2 != b'=' => {
                push(2, "!=", "cmp", &mut out);
                adv = 2;
            }
            b'!' if nx == b'=' && n2 != b'=' => {
                push(2, "==", "cmp", &mut out);
                adv = 2;
            }
            b'!' if !is_ident(p) && p != b'#' && p != b'!' && (is_ident(nx) || nx == b'(') => {
                push(1, "", "not", &mut out);
            }
            b'<' if p == b' ' && nx == b'=' && n2 == b' ' => {
                push(2, ">", "cmp", &mut out);
                adv = 2;
            }
            b'<' if p == b' ' && nx == b' ' => push(1, ">=", "cmp", &mut out),
            b'>' if p == b' ' && nx == b'=' && n2 == b' ' => {
                push(2, "<", "cmp", &mut out);
                adv = 2;
            }
            b'>' if p == b' ' && nx == b' ' => push(1, "<=", "cmp", &mut out),
            b'+' if p == b' ' && nx == b' ' => push(1, "-", "arith", &mut out),
            b'-' if p == b' ' && nx == b' ' => push(1, "+", "arith", &mut out),
            b'+' if p == b' ' && nx == b'=' && n2 == b' ' => {
                push(2, "-=", "arith", &mut out);
                adv = 2;
            }
            b'-' if p == b' ' && nx == b'=' && n2 == b' ' => {
                push(2, "+=", "arith", &mut out);
                adv = 2;
            }
            b'&' if p == b' ' && nx == b'&' && n2 == b' ' => {
                push(2, "||", "logic", &mut out);
                adv = 2;
            }
            b'|' if p == b' ' && nx == b'|' && n2 == b' ' => {
                // `|| body` closure with no arguments is not a logical or.
                let mut k = i as isize - 1;
                while k >= 0 && m[k as usize] == b' ' {
                    k -= 1;
                }
                let pc = at(k);
                if !b"(,={:|".contains(&pc) && pc != 0 {
                    push(2, "&&", "logic", &mut out);
                }
                adv = 2;
            }
            b't' | b'f' if !is_ident(p) => {
                for (w, o) in [("true", "false"), ("false", "true")] {
                    let wb = w.as_bytes();
                    if i + wb.len() <= n && &m[i..i + wb.len()] == wb && !is_ident(at((i + wb.len()) as isize)) {
                        push(wb.len(), o, "bool", &mut out);
                        adv = wb.len();
                    }
                }
            }
            b'0'..=b'9' if !is_ident(p) && p != b'.' => {
                let mut j = i;
                while j < n && m[j].is_ascii_digit() {
                    j += 1;
                }
                let after = at(j as isize);
                let after2 = at(j as isize + 1);
                let float = after == b'.' && after2.is_ascii_digit();
                if !is_ident(after) && !float && j - i <= 18 {
                    let v: u128 = std::str::from_utf8(&m[i..j]).unwrap().parse().unwrap_or(0);
                    out.push(Edit { start: i, end: j, with: (v + 1).to_string().into_bytes(), kind: "int" });
                }
                adv = j - i;
            }
            b'0'..=b'9' => {
                while i + adv < n && is_ident(m[i + adv]) {
                    adv += 1;
                }
            }
            _ if is_ident(c) => {
                while i + adv < n && is_ident(m[i + adv]) {
                    adv += 1;
                }
            }
            _ => {}
        }
        i += adv.max(1);
    }
    out
}

/// Generate up to `max` mutants of the changed Rust `files`, only on lines
/// that differ from `base`. Deterministic. Returns each mutant with the
/// workspace state that contains it.
pub fn generate(state: &WorkspaceState, base: &WorkspaceState, files: &[String], max: usize) -> Vec<(Mutant, WorkspaceState)> {
    let mut files: Vec<&String> = files.iter().filter(|f| mutable_path(f)).collect();
    files.sort();
    files.dedup();
    let mut all: Vec<(Mutant, Vec<u8>)> = Vec::new();
    for f in files {
        let Ok(new) = state.read(f) else { continue };
        let old = base.read(f).ok().and_then(|b| String::from_utf8(b).ok());
        let Ok(new_s) = std::str::from_utf8(&new) else { continue };
        let lines = changed_lines(old.as_deref(), new_s);
        if lines.is_empty() {
            continue;
        }
        let m = mask(&new);
        let regions = test_regions(&m);
        // line number of each byte offset
        let mut line_of = Vec::with_capacity(new.len());
        let mut ln = 1usize;
        let mut line_start = vec![0usize];
        for (idx, b) in new.iter().enumerate() {
            line_of.push(ln);
            if *b == b'\n' {
                ln += 1;
                line_start.push(idx + 1);
            }
        }
        let src_lines: Vec<&str> = new_s.lines().collect();
        for e in candidates(&m) {
            let line = line_of[e.start];
            if !lines.contains(&line) || regions.iter().any(|(a, b)| e.start >= *a && e.start <= *b) {
                continue;
            }
            let ls = line_start[line - 1];
            if m[ls..].iter().take_while(|c| **c != b'\n').find(|c| **c != b' ' && **c != b'\t') == Some(&b'#') {
                continue;
            }
            let before = String::from_utf8_lossy(&new[e.start..e.end]).to_string();
            let mut edited = new[..e.start].to_vec();
            edited.extend_from_slice(&e.with);
            edited.extend_from_slice(&new[e.end..]);
            all.push((
                Mutant {
                    file: f.clone(),
                    line,
                    col: e.start - ls + 1,
                    kind: e.kind.to_string(),
                    before,
                    after: String::from_utf8_lossy(&e.with).to_string(),
                    text: src_lines.get(line - 1).map(|s| s.trim().to_string()).unwrap_or_default(),
                },
                edited,
            ));
        }
    }
    // Spread the cap evenly over the candidates (deterministic).
    let picked: Vec<usize> = if max == 0 {
        vec![]
    } else if all.len() <= max {
        (0..all.len()).collect()
    } else {
        (0..max).map(|k| k * all.len() / max).collect()
    };
    picked.into_iter().map(|i| (all[i].0.clone(), state.with_file(&all[i].0.file, all[i].1.clone()))).collect()
}

fn mutable_path(f: &str) -> bool {
    let f = f.replace('\\', "/");
    f.ends_with(".rs")
        && !f.starts_with("tests/")
        && !f.contains("/tests/")
        && !f.starts_with("benches/")
        && !f.contains("/benches/")
        && !f.starts_with("examples/")
        && !f.contains("/examples/")
        && !f.ends_with("build.rs")
}

// -------------------------------------------------------------------- running

fn is_build_failure(r: &CheckResult) -> bool {
    r.units.iter().any(|u| u.output.starts_with("[build failed]"))
}

/// Run the mutation check for `state` against the project's base.
pub async fn run(engine: &Engine, project: &Arc<Project>, state: &WorkspaceState, max: usize, agent: &str) -> Result<MutationReport> {
    let base = WorkspaceState::new(project.base.clone());
    let files: Vec<String> = state.changed();
    run_files(engine, project, state, &base, &files, max, agent).await
}

pub async fn run_files(engine: &Engine, project: &Arc<Project>, state: &WorkspaceState, base: &WorkspaceState, files: &[String], max: usize, agent: &str) -> Result<MutationReport> {
    let mut report = MutationReport::default();
    if project.kind != ProjectKind::Rust {
        report.note = Some("mutation checks need a Rust project".into());
        return Ok(report);
    }
    let profile = if project.profile("test").is_some() { "test".to_string() } else { project.default_profile().to_string() };
    let mutants = generate(state, base, files, max);
    if mutants.is_empty() {
        report.note = Some("no mutable changed lines".into());
        return Ok(report);
    }
    // The unmutated state must pass, or every mutant would look killed.
    let r0 = engine.check_inner(project, state, &profile, agent, Priority::Speculative, false, &Default::default(), &mut Default::default()).await?;
    if !r0.ok {
        report.note = Some("tests do not pass before mutation".into());
        return Ok(report);
    }
    let mut set = tokio::task::JoinSet::new();
    for (idx, (_, st)) in mutants.iter().enumerate() {
        let (e, p, st, prof, ag) = (engine.clone(), project.clone(), st.clone(), profile.clone(), agent.to_string());
        set.spawn(async move { (idx, e.check_inner(&p, &st, &prof, &ag, Priority::Speculative, false, &Default::default(), &mut Default::default()).await) });
    }
    let mut outcomes: Vec<Option<MutantOutcome>> = vec![None; mutants.len()];
    while let Some(j) = set.join_next().await {
        if let Ok((idx, r)) = j {
            outcomes[idx] = Some(match r {
                Ok(r) if r.ok => MutantOutcome::Survived,
                Ok(r) if is_build_failure(&r) => MutantOutcome::Invalid,
                Ok(_) => MutantOutcome::Killed,
                Err(_) => MutantOutcome::Invalid,
            });
        }
    }
    for ((m, _), o) in mutants.into_iter().zip(outcomes) {
        let o = o.unwrap_or(MutantOutcome::Invalid);
        match o {
            MutantOutcome::Killed => report.killed += 1,
            MutantOutcome::Survived => report.survived += 1,
            MutantOutcome::Invalid => report.invalid += 1,
        }
        report.results.push(MutantResult { mutant: m, outcome: o });
    }
    Ok(report)
}

/// The "mutation" check profile: a CheckResult wrapping the report.
pub(crate) async fn profile_check(engine: &Engine, project: &Arc<Project>, state: &WorkspaceState, agent: &str) -> Result<CheckResult> {
    let t0 = Instant::now();
    let report = run(engine, project, state, DEFAULT_MAX_MUTANTS, agent).await?;
    let ok = report.passes(DEFAULT_GATE);
    let text = report.text();
    let unit = UnitResult {
        src: String::new(),
        unit: "mutation".into(),
        key: String::new(),
        ok,
        exit_code: if ok { 0 } else { 1 },
        counts: None,
        failing: report.survivors().iter().map(|m| m.describe()).collect(),
        flaky: vec![],
        output: text.clone(),
        duration_ms: t0.elapsed().as_millis() as u64,
        ran_at_ms: std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0),
        ran_for: agent.to_string(),
    };
    Ok(CheckResult {
        profile: "mutation".into(),
        agent: agent.to_string(),
        ok,
        outcome: Outcome::Ran,
        units: vec![unit],
        units_cached: 0,
        units_ran: 1,
        wait_ms: t0.elapsed().as_millis() as u64,
        state_id: hex(&state.id())[..16].to_string(),
        summary: format!("{} {text}", if ok { "PASS" } else { "FAIL" }),
        sandbox: engine.sandbox_summary(project),
        cache_integrity_misses: 0,
        reverified: 0,
        evicted: 0,
        timed_out: vec![],
    })
}

/// Result for non-Rust projects: skipped with a clear note, not a failure.
pub(crate) fn skipped_result(state: &WorkspaceState, agent: &str) -> CheckResult {
    let note = "mutation skipped: mutation checks need a Rust project";
    CheckResult {
        profile: "mutation".into(),
        agent: agent.to_string(),
        ok: true,
        outcome: Outcome::Ran,
        units: vec![],
        units_cached: 0,
        units_ran: 0,
        wait_ms: 0,
        state_id: hex(&state.id())[..16].to_string(),
        summary: format!("SKIPPED {note}"),
        sandbox: String::new(),
        cache_integrity_misses: 0,
        reverified: 0,
        evicted: 0,
        timed_out: vec![],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cands(s: &str) -> Vec<(String, String)> {
        candidates(&mask(s.as_bytes())).into_iter().map(|e| (s[e.start..e.end].to_string(), String::from_utf8(e.with).unwrap())).collect()
    }

    #[test]
    fn operators() {
        let c = cands("fn f(a: i32) -> bool { if a < 3 && !ok() { a + 1 > 2 } else { true } }");
        let want = [("<", ">="), ("&&", "||"), ("!", ""), ("3", "4"), ("+", "-"), ("1", "2"), (">", "<="), ("2", "3"), ("true", "false")];
        for (a, b) in want {
            assert!(c.contains(&(a.to_string(), b.to_string())), "{a}->{b} in {c:?}");
        }
    }

    #[test]
    fn ignores_strings_comments_generics_arrows() {
        let c = cands("// a < b\nfn f() -> Vec<i32> { let s = \"1 + 2 == 3\"; x != y }\n");
        assert_eq!(c, vec![("!=".to_string(), "==".to_string())]);
    }
}
