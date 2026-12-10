//! Solve pattern: issue resolution in three phases.
//!
//! 1. Reproduce: K_r agents each write a reproduction test (a new
//!    `tests/<name>.rs`). The engine runs each on the untouched workspace and
//!    keeps only tests that fail there for an assertion reason (the test
//!    target built and ran, and a test failed), never a compile or import error.
//! 2. Patch: K_p agents, at different temperatures and seeds, each produce a
//!    candidate patch, told about the kept reproduction tests.
//! 3. Select: every candidate (with the kept tests restored) runs through the
//!    engine's default profile (cached, coalesced, speculative priority). The
//!    matrix candidate x test is scored by reproduction tests passed, then
//!    fewest newly failing existing tests against the base grade, then fewest
//!    changed lines, then agreement with the other candidates' diffs.

use super::*;
use crate::agent::Grade;
use std::collections::BTreeSet;

/// A candidate's outcome on one test unit.
#[derive(Clone, Debug)]
pub struct Row {
    pub id: String,
    pub passed: Vec<bool>,
    pub repro_passed: usize,
    pub broke: usize,
    pub lines: usize,
    pub agreement: f64,
    pub detail: String,
}

fn unit_matches(unit: &str, name: &str) -> bool {
    unit.starts_with("test:") && (unit == format!("test:{name}") || unit.ends_with(&format!(":{name}")))
}

fn grade_of(r: &CheckResult, skip: &dyn Fn(&str) -> bool) -> Grade {
    let (mut passed, mut failing, mut ran) = (0u64, std::collections::BTreeSet::new(), false);
    for u in r.units.iter().filter(|u| !skip(&u.unit)) {
        if let Some(c) = &u.counts {
            passed += c.passed as u64;
            ran = true;
        }
        failing.extend(u.failing.iter().cloned());
    }
    Grade { passed, failing, ran }
}

/// Added and removed lines (prefixed with the path) between two states.
pub fn diff_lines(start: &WorkspaceState, end: &WorkspaceState) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for p in changed_between(start, end) {
        let old = start.read(&p).map(|b| String::from_utf8_lossy(&b).to_string()).unwrap_or_default();
        let new = end.read(&p).map(|b| String::from_utf8_lossy(&b).to_string()).unwrap_or_default();
        let patch = diffy::create_patch(&old, &new);
        for h in patch.hunks() {
            for l in h.lines() {
                match l {
                    diffy::Line::Insert(s) => {
                        out.insert(format!("{p}+{s}"));
                    }
                    diffy::Line::Delete(s) => {
                        out.insert(format!("{p}-{s}"));
                    }
                    _ => {}
                }
            }
        }
    }
    out
}

fn jaccard(a: &BTreeSet<String>, b: &BTreeSet<String>) -> f64 {
    let u = a.union(b).count();
    if u == 0 {
        0.0
    } else {
        a.intersection(b).count() as f64 / u as f64
    }
}

/// Order of preference: more reproduction tests passed, fewer newly failing
/// existing tests, fewer changed lines, more agreement, then lowest index.
pub fn rank(rows: &[Row]) -> Vec<usize> {
    let mut idx: Vec<usize> = (0..rows.len()).collect();
    idx.sort_by(|&a, &b| {
        let (x, y) = (&rows[a], &rows[b]);
        y.repro_passed.cmp(&x.repro_passed).then(x.broke.cmp(&y.broke)).then(x.lines.cmp(&y.lines)).then(y.agreement.partial_cmp(&x.agreement).unwrap_or(std::cmp::Ordering::Equal)).then(a.cmp(&b))
    });
    idx
}

impl Swarm {
    pub(crate) async fn solve(self: &Arc<Self>, project: &Arc<throng_engine::Project>, base: &WorkspaceState, tree: &str) -> Result<(WorkspaceState, Option<String>, usize, String)> {
        let profile = project.default_profile().to_string();
        let k_r = self.spec.solve_repro.unwrap_or(2);
        let k_p = self.spec.solve_patch.unwrap_or(4).max(1);

        // Phase 1: reproduce.
        let mut repro_files: Vec<(String, Vec<u8>)> = Vec::new();
        let mut notes: Vec<String> = Vec::new();
        if k_r > 0 {
            self.log(format!("solve: {k_r} agent(s) writing reproduction tests"));
            let mut set = tokio::task::JoinSet::new();
            for i in 0..k_r {
                let task = format!(
                    "Write a reproduction test for this issue: add ONE new Rust integration test file tests/repro_{i}.rs whose #[test] functions FAIL on the current code because an assertion about the buggy behaviour fails (not because of a compile or import error). Use only the crate's public API. Do not change any other file and do not fix the bug.\n\nIssue: {}",
                    self.spec.goal
                );
                let mut spec = self.spec_for(i, Role::Worker, task, base.clone(), vec![], tree.to_string());
                spec.id = format!("repro-{i}");
                spec.verify = false;
                let (me, p, c) = (self.clone(), project.clone(), self.cancel.clone());
                set.spawn(async move { me.run_one(spec, p, c).await });
            }
            let mut results = Vec::new();
            while let Some(r) = set.join_next().await {
                if let Ok(r) = r {
                    results.push(r);
                }
            }
            results.sort_by(|a, b| a.id.cmp(&b.id));
            for r in &results {
                for p in changed_between(base, &r.final_state) {
                    let Some(name) = p.strip_prefix("tests/").and_then(|x| x.strip_suffix(".rs")) else { continue };
                    if name.contains('/') || base.exists(&p) {
                        continue;
                    }
                    let Ok(content) = r.final_state.read(&p) else { continue };
                    let st = base.with_file(&p, content.clone());
                    let chk = match self.engine.check(project, &st, &profile, "solve-repro", Priority::Speculative, false).await {
                        Ok(c) => c,
                        Err(e) => {
                            notes.push(format!("{p}: could not be run: {e:#}"));
                            continue;
                        }
                    };
                    let Some(u) = chk.units.iter().find(|u| unit_matches(&u.unit, name)) else {
                        notes.push(format!("{p}: discarded (no test target)"));
                        continue;
                    };
                    let asserts = u.counts.as_ref().map(|c| c.failed > 0).unwrap_or(false) && !u.failing.is_empty();
                    if !asserts {
                        notes.push(format!("{p}: discarded ({})", if u.ok { "passes on the untouched workspace" } else { "fails to build or run, not an assertion failure" }));
                        continue;
                    }
                    // Keep names unique across reproduction agents.
                    let mut path = p.clone();
                    let mut n = 1;
                    while repro_files.iter().any(|(q, _)| *q == path) {
                        path = format!("tests/{name}_{n}.rs");
                        n += 1;
                    }
                    notes.push(format!("{path}: kept (fails on base: {})", u.failing.iter().take(3).cloned().collect::<Vec<_>>().join(", ")));
                    repro_files.push((path, content));
                }
            }
        }
        let mut start = base.clone();
        for (p, c) in &repro_files {
            start = start.with_file(p, c.clone());
        }
        let repro_units: Vec<String> = repro_files.iter().map(|(p, _)| p.trim_start_matches("tests/").trim_end_matches(".rs").to_string()).collect();
        let is_repro = |u: &str| repro_units.iter().any(|n| unit_matches(u, n));
        self.log(format!("solve: {} reproduction test(s) kept", repro_files.len()));

        // Phase 2: patch.
        let mut task = self.spec.goal.clone();
        if repro_files.is_empty() {
            task.push_str("\n\n(No reproduction test is available; the existing test suite must keep passing.)");
        } else {
            task.push_str(&format!(
                "\n\nThese reproduction tests currently FAIL and must pass after your fix. They are already in your workspace; do not edit them: {}.",
                repro_files.iter().map(|f| f.0.as_str()).collect::<Vec<_>>().join(", ")
            ));
        }
        let off = self.snapshot.lock().agents.len();
        let mut set = tokio::task::JoinSet::new();
        for i in 0..k_p {
            let mut spec = self.spec_for(off + i, Role::Worker, task.clone(), start.clone(), vec![], tree.to_string());
            spec.id = format!("patch-{i}");
            if spec.temperature.is_some() && k_p > 1 {
                spec.temperature = Some(0.2 + 0.7 * i as f32 / (k_p - 1) as f32);
            }
            spec.seed = Some(1000 + i as u64);
            let (me, p, c) = (self.clone(), project.clone(), self.cancel.clone());
            set.spawn(async move { me.run_one(spec, p, c).await });
        }
        let mut cands: Vec<AgentResult> = Vec::new();
        while let Some(r) = set.join_next().await {
            if let Ok(r) = r {
                cands.push(r);
            }
        }
        cands.sort_by(|a, b| a.id.cmp(&b.id));

        // Phase 3: select. Candidates run with the kept tests restored.
        let base_grade = {
            let r = self.engine.check(project, base, &profile, "solve-base", Priority::Speculative, false).await?;
            (grade_of(&r, &|_| false), r)
        };
        let mut live: Vec<(String, WorkspaceState, BTreeSet<String>)> = Vec::new();
        for c in &cands {
            let mut st = c.final_state.clone();
            for (p, content) in &repro_files {
                st = st.with_file(p, content.clone());
            }
            let d = diff_lines(&start, &st);
            if d.is_empty() {
                continue;
            }
            live.push((c.id.clone(), st, d));
        }
        if live.is_empty() {
            let s = format!("solve: no candidate produced a change ({} reproduction test(s) kept)\n{}", repro_files.len(), notes.join("\n"));
            return Ok((base.clone(), None, 0, s));
        }
        let checks = futures_join(live.iter().map(|(id, st, _)| self.engine.check(project, st, &profile, "solve-select", Priority::Speculative, false))).await;
        // Columns: kept reproduction tests, then the other units seen.
        let mut others: BTreeSet<String> = base_grade.1.units.iter().map(|u| u.unit.clone()).filter(|u| !is_repro(u)).collect();
        for r in checks.iter().flatten() {
            others.extend(r.units.iter().map(|u| u.unit.clone()).filter(|u| !is_repro(u)));
        }
        let mut columns: Vec<String> = repro_units.iter().map(|n| format!("repro:{n}")).collect();
        columns.extend(others.iter().map(|u| format!("existing:{u}")));
        let base_ok: HashSet<&str> = base_grade.1.units.iter().filter(|u| u.ok).map(|u| u.unit.as_str()).collect();
        let mut rows: Vec<Row> = Vec::new();
        for (i, (id, _, d)) in live.iter().enumerate() {
            let chk = checks[i].as_ref().ok();
            let mut passed = Vec::new();
            for n in &repro_units {
                passed.push(chk.map(|r| r.units.iter().any(|u| unit_matches(&u.unit, n) && u.ok)).unwrap_or(false));
            }
            for o in &others {
                passed.push(chk.map(|r| r.units.iter().any(|u| &u.unit == o && u.ok)).unwrap_or(false));
            }
            let (broke, detail) = match chk {
                Some(r) => {
                    let g = grade_of(r, &is_repro);
                    let new_fail = g.failing.iter().filter(|t| !base_grade.0.failing.contains(*t)).count();
                    let units_broke = r.units.iter().filter(|u| !is_repro(&u.unit) && base_ok.contains(u.unit.as_str()) && !u.ok).count();
                    let b = if g.ran { new_fail.max(units_broke) } else { usize::MAX };
                    (b, base_grade.0.improved_by(&g).1)
                }
                None => (usize::MAX, "check failed".to_string()),
            };
            let agreement: f64 = live.iter().enumerate().filter(|(j, _)| *j != i).map(|(_, o)| jaccard(d, &o.2)).sum();
            rows.push(Row { id: id.clone(), repro_passed: passed.iter().take(repro_units.len()).filter(|b| **b).count(), passed, broke, lines: d.len(), agreement, detail });
        }
        let order = rank(&rows);
        let best = order[0];
        let winner = &rows[best];
        let ok = winner.repro_passed == repro_units.len() && winner.broke == 0;
        let verified_n = rows.iter().filter(|r| r.repro_passed == repro_units.len() && r.broke == 0).count();
        let scores: Vec<String> = rows
            .iter()
            .map(|r| {
                format!(
                    "{}/{} repro, {} newly failing, {} changed lines, agreement {:.2}; {}",
                    r.repro_passed,
                    repro_units.len(),
                    if r.broke == usize::MAX { "suite did not run".into() } else { r.broke.to_string() },
                    r.lines,
                    r.agreement,
                    r.detail
                )
            })
            .collect();
        self.emit(SwarmEvent::Selection {
            swarm: self.id.clone(),
            candidates: rows.iter().map(|r| r.id.clone()).collect(),
            tests: columns.clone(),
            matrix: rows.iter().map(|r| r.passed.clone()).collect(),
            scores: scores.clone(),
            selected: Some(winner.id.clone()),
        });
        let mut table = format!("selection matrix (candidate x test; . = pass, X = fail):\n{:<10}", "");
        for (i, c) in columns.iter().enumerate() {
            table.push_str(&format!(" [{i}]"));
            let _ = c;
        }
        table.push('\n');
        for (r, s) in rows.iter().zip(&scores) {
            table.push_str(&format!("{:<10}", r.id));
            for b in &r.passed {
                table.push_str(if *b { "  . " } else { "  X " });
            }
            table.push_str(&format!("  {s}\n"));
        }
        for (i, c) in columns.iter().enumerate() {
            table.push_str(&format!("[{i}] {c}\n"));
        }
        let mode = if repro_units.is_empty() { "no reproduction test was kept; selected on the existing test profile" } else { "selected on reproduction tests, then regressions, then diff size" };
        let summary = format!("solve: selected {} of {} candidates ({mode}){}\n{}\n{}", winner.id, rows.len(), if ok { "" } else { "; no candidate fully passed" }, notes.join("\n"), table);
        let st = live.iter().find(|l| l.0 == winner.id).map(|l| l.1.clone()).unwrap_or_else(|| base.clone());
        Ok((st, Some(winner.id.clone()), verified_n, summary))
    }
}

async fn futures_join<F: std::future::Future>(it: impl Iterator<Item = F>) -> Vec<F::Output> {
    let mut set = Vec::new();
    for f in it {
        set.push(f);
    }
    futures::future::join_all(set).await
}
