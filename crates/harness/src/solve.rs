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

/// What a failed test-first attempt hands to the fallback flow.
struct Wave1 {
    /// Text for later agents' tasks: its diff, its test and the failing output.
    context: String,
    /// Test files that proved a reproduction on the base state.
    kept: Vec<(String, Vec<u8>)>,
}

type Outcome = (WorkspaceState, Option<String>, usize, String);

fn clip(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        format!("{}...", s.chars().take(n).collect::<String>())
    }
}

impl Swarm {
    /// Solve: one test-first agent that the engine proves alone; the
    /// reproduction + patch flow runs only when that fails.
    pub(crate) async fn solve(self: &Arc<Self>, project: &Arc<throng_engine::Project>, base: &WorkspaceState, tree: &str) -> Result<Outcome> {
        let profile = project.default_profile().to_string();
        let base_grade = {
            let r = self.engine.check(project, base, &profile, "solve-base", Priority::Speculative, false).await?;
            (grade_of(&r, &|_| false), r)
        };
        let mut report = crate::swarm::SolveReport::default();
        let mut w1: Option<Wave1> = None;
        if self.spec.solve_test_first.unwrap_or(true) && !self.cancel.is_cancelled() {
            let (tok0, cost0) = (self.budget.tokens(), self.budget.cost_usd());
            let task = format!(
                "{}\n\nIn this one attempt: add or extend a test under tests/ that fails on the current code because of an assertion about the bug (not a compile error), and fix the code so it passes. Existing tests must keep passing.",
                self.spec.goal
            );
            let idx = self.snapshot.lock().agents.len();
            let mut spec = self.spec_for(idx, Role::Worker, task, base.clone(), vec![], tree.to_string());
            spec.id = "testfirst-0".into();
            spec.strategy = crate::strategy::by_name("test-first");
            let r = self.run_one(spec, project.clone(), self.cancel.clone()).await;
            let (proved, ctx) = self.prove_test_first(project, base, &profile, &base_grade, &r).await;
            let (tokens, cost_usd) = (self.budget.tokens().saturating_sub(tok0), (self.budget.cost_usd() - cost0).max(0.0));
            report.agents_started = 1;
            report.waves_used = 1;
            report.phases.push(crate::swarm::PhaseReport { phase: "test-first".into(), agents: 1, tokens, cost_usd });
            self.log(format!("solve: test-first wave {} ({tokens} tokens, ${cost_usd:.4})", if proved.is_some() { "proved the fix" } else { "did not prove the fix" }));
            if let Some(summary) = proved {
                report.wave1_proved = true;
                *self.solve_report.lock() = Some(report);
                let s = format!("solve: the test-first agent alone proved the fix (1 agent, 1 wave)\n{summary}\n{}", self.solve_text());
                return Ok((r.final_state.clone(), Some(r.id.clone()), 1, s));
            }
            w1 = Some(ctx);
        }
        *self.solve_report.lock() = Some(report);
        let out = self.solve_flow(project, base, tree, &base_grade, w1).await;
        // Fold the patch waves into the report.
        let waves = self.waves.lock().clone();
        if let Some(rep) = self.solve_report.lock().as_mut() {
            for w in &waves {
                rep.agents_started += w.workers;
                rep.waves_used += 1;
                rep.phases.push(crate::swarm::PhaseReport { phase: format!("patch-wave-{}", w.wave), agents: w.workers, tokens: w.tokens, cost_usd: w.cost_usd });
            }
        }
        let (st, win, n, summary) = out?;
        Ok((st, win, n, format!("{summary}{}", self.solve_text())))
    }

    fn solve_text(&self) -> String {
        let g = self.solve_report.lock();
        let Some(r) = g.as_ref() else { return String::new() };
        let mut t = format!("solve report: {} wave(s), {} agent(s) started, wave 1 alone proved it: {}\n", r.waves_used, r.agents_started, if r.wave1_proved { "yes" } else { "no" });
        for p in &r.phases {
            t.push_str(&format!("  {}: {} agent(s), {} tokens, ${:.4}\n", p.phase, p.agents, p.tokens, p.cost_usd));
        }
        t
    }

    /// The model for reproduction-only agents: the planner (explorer) role's
    /// when set, else the cheapest ladder rung, else the worker's.
    fn repro_pc(&self) -> Option<ProviderConfig> {
        self.spec.planner.clone().or_else(|| self.spec.ladder.first().cloned())
    }

    /// Prove a test-first attempt. Ok(summary) when proven; otherwise the
    /// context for the fallback flow.
    async fn prove_test_first(&self, project: &Arc<throng_engine::Project>, base: &WorkspaceState, profile: &str, base_grade: &(Grade, CheckResult), r: &AgentResult) -> (Option<String>, Wave1) {
        let fin = &r.final_state;
        let changed = changed_between(base, fin);
        let tests: Vec<(String, String, Vec<u8>)> = changed
            .iter()
            .filter_map(|p| {
                let name = p.strip_prefix("tests/")?.strip_suffix(".rs")?;
                if name.contains('/') {
                    return None;
                }
                Some((p.clone(), name.to_string(), fin.read(p).ok()?))
            })
            .collect();
        let mut diff: Vec<String> = diff_lines(base, fin).into_iter().collect();
        let n_diff = diff.len();
        diff.truncate(40);
        let mut ctx =
            format!("Earlier test-first attempt {} changed {} ({n_diff} added/removed lines):\n{}", r.id, if changed.is_empty() { "nothing".to_string() } else { changed.join(", ") }, diff.join("\n"));
        let mut kept: Vec<(String, Vec<u8>)> = Vec::new();
        let mut reason = String::new();
        let non_test = changed.iter().any(|p| !tests.iter().any(|t| &t.0 == p));
        let mut proven_units: Vec<String> = Vec::new();
        if changed.is_empty() {
            reason = "it changed nothing".into();
        } else if tests.is_empty() {
            reason = "it added or changed no test file under tests/".into();
        } else if !non_test {
            reason = "it changed only tests, no code was fixed".into();
        } else {
            // The new/changed tests on the BASE code: must fail on an assertion.
            let mut st = base.clone();
            for (p, _, c) in &tests {
                st = st.with_file(p, c.clone());
            }
            match self.engine.check(project, &st, profile, "solve-proof", Priority::Speculative, false).await {
                Err(e) => reason = format!("the tests could not be run on the base: {e:#}"),
                Ok(chk) => {
                    for (p, name, c) in &tests {
                        let Some(u) = chk.units.iter().find(|u| unit_matches(&u.unit, name)) else {
                            reason.push_str(&format!("{p}: no test target found. "));
                            continue;
                        };
                        let asserts = u.counts.as_ref().map(|c| c.failed > 0).unwrap_or(false) && !u.failing.is_empty();
                        if asserts {
                            proven_units.push(name.clone());
                            if !base.exists(p) {
                                kept.push((p.clone(), c.clone()));
                            }
                        } else if u.ok {
                            reason.push_str(&format!("{p}: passes on the untouched code, so it does not reproduce the bug. "));
                        } else {
                            reason.push_str(&format!("{p}: fails to build or run on the base ({}), not an assertion failure. ", clip(&crate::swarm::failure_gist(&u.output), 300)));
                        }
                    }
                    if proven_units.is_empty() {
                        if reason.is_empty() {
                            reason = "no test reproduces the bug".into();
                        }
                    } else {
                        // The candidate: new tests and the whole suite must pass.
                        match self.engine.check(project, fin, profile, "solve-proof", Priority::Speculative, false).await {
                            Err(e) => reason = format!("the candidate could not be checked: {e:#}"),
                            Ok(c) => {
                                let g = grade_of(&c, &|_| false);
                                let new_fail: Vec<&String> = g.failing.iter().filter(|t| !base_grade.0.failing.contains(*t)).collect();
                                let base_ok: HashSet<&str> = base_grade.1.units.iter().filter(|u| u.ok).map(|u| u.unit.as_str()).collect();
                                let broke: Vec<&str> = c.units.iter().filter(|u| base_ok.contains(u.unit.as_str()) && !u.ok).map(|u| u.unit.as_str()).collect();
                                let repro_bad: Vec<&str> = c.units.iter().filter(|u| proven_units.iter().any(|n| unit_matches(&u.unit, n)) && !u.ok).map(|u| u.unit.as_str()).collect();
                                if !g.ran {
                                    reason = "the suite did not run on the candidate".into();
                                } else if !new_fail.is_empty() || !broke.is_empty() || !repro_bad.is_empty() {
                                    let gist = c.units.iter().find(|u| !u.ok).map(|u| format!("{}: {}", u.unit, clip(&crate::swarm::failure_gist(&u.output), 400))).unwrap_or_default();
                                    reason = format!(
                                        "on the candidate these fail: {} {}; {gist}",
                                        new_fail.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", "),
                                        broke.iter().chain(repro_bad.iter()).copied().collect::<Vec<_>>().join(", ")
                                    );
                                } else {
                                    let policy = self.spec.test_policy();
                                    let findings = throng_engine::tamper::check(base, fin, &base_grade.0.failing, policy);
                                    if policy.blocks() && !findings.is_empty() {
                                        reason = format!("test tampering: {}", throng_engine::tamper::summary(&findings));
                                    } else {
                                        let names = tests.iter().map(|t| t.0.as_str()).collect::<Vec<_>>().join(", ");
                                        return (
                                            Some(format!("proof: {names} fails on the base and passes on the candidate; the existing suite passes with no newly failing tests")),
                                            Wave1 { context: ctx, kept },
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        for (p, _, c) in tests.iter().take(2) {
            ctx.push_str(&format!("\nIts test {p}:\n{}", clip(&String::from_utf8_lossy(c), 1500)));
        }
        ctx.push_str(&format!("\nWhy the engine rejected it: {}", clip(reason.trim(), 800)));
        (None, Wave1 { context: ctx, kept })
    }

    async fn solve_flow(self: &Arc<Self>, project: &Arc<throng_engine::Project>, base: &WorkspaceState, tree: &str, base_grade: &(Grade, CheckResult), w1: Option<Wave1>) -> Result<Outcome> {
        let profile = project.default_profile().to_string();
        let k_r = self.spec.solve_repro.unwrap_or(2);
        let k_p = self.spec.solve_patch.unwrap_or(4).max(1);

        // Phase 1: reproduce.
        let mut repro_files: Vec<(String, Vec<u8>)> = Vec::new();
        let mut notes: Vec<String> = Vec::new();
        let w1_ctx = w1.as_ref().map(|w| w.context.clone()).unwrap_or_default();
        if let Some(w) = &w1 {
            for (p, c) in &w.kept {
                notes.push(format!("{p}: kept from the test-first attempt (fails on base)"));
                repro_files.push((p.clone(), c.clone()));
            }
        }
        if k_r > 0 {
            let (rtok0, rcost0) = (self.budget.tokens(), self.budget.cost_usd());
            let roff = self.snapshot.lock().agents.len();
            self.log(format!("solve: {k_r} agent(s) writing reproduction tests"));
            let mut set = tokio::task::JoinSet::new();
            for i in 0..k_r {
                let task = format!(
                    "Write a reproduction test for this issue: add ONE new Rust integration test file tests/repro_{i}.rs whose #[test] functions FAIL on the current code because an assertion about the buggy behaviour fails (not because of a compile or import error). Use only the crate's public API. Do not change any other file and do not fix the bug.\n\nIssue: {}{}",
                    self.spec.goal,
                    if w1_ctx.is_empty() { String::new() } else { format!("\n\n{w1_ctx}") }
                );
                let mut spec = self.spec_for(roff + i, Role::Worker, task, base.clone(), vec![], tree.to_string());
                spec.id = format!("repro-{i}");
                spec.verify = false;
                if let Some(pc) = self.repro_pc() {
                    self.forced_pc.lock().insert(spec.id.clone(), pc);
                }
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
            if let Some(rep) = self.solve_report.lock().as_mut() {
                rep.agents_started += k_r;
                rep.waves_used += 1;
                rep.phases.push(crate::swarm::PhaseReport {
                    phase: "reproduce".into(),
                    agents: k_r,
                    tokens: self.budget.tokens().saturating_sub(rtok0),
                    cost_usd: (self.budget.cost_usd() - rcost0).max(0.0),
                });
            }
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
        let esc = self.spec.escalation;
        let sizes = crate::swarm::wave_sizes(k_p, esc);
        let mut cands: Vec<AgentResult> = Vec::new();
        let mut next = 0usize;
        let mut note = if w1_ctx.is_empty() { String::new() } else { format!("\n\nAn earlier attempt failed this way; do not repeat it.\n{w1_ctx}") };
        let mut sel: Option<(Vec<(String, WorkspaceState, BTreeSet<String>)>, Vec<Row>, Vec<String>, Vec<String>)> = None;
        for (w, size) in sizes.iter().enumerate() {
            if w > 0 && (self.cancel.is_cancelled() || self.budget.stopped().is_some()) {
                break;
            }
            let forced = if esc == crate::swarm::Escalation::Adaptive { self.wave_pc(w, sizes.len()) } else { None };
            let (tok0, cost0) = (self.budget.tokens(), self.budget.cost_usd());
            let mut set = tokio::task::JoinSet::new();
            let strats = self.assign_strategies(next, *size);
            for i in next..next + size {
                let mut spec = self.spec_for(off + i, Role::Worker, format!("{task}{note}"), start.clone(), vec![], tree.to_string());
                spec.id = format!("patch-{i}");
                spec.strategy = Some(strats[i - next]);
                if spec.temperature.is_some() && k_p > 1 {
                    spec.temperature = Some(0.2 + 0.7 * i as f32 / (k_p - 1) as f32);
                }
                spec.seed = Some(1000 + i as u64);
                if let Some(pc) = &forced {
                    self.forced_pc.lock().insert(spec.id.clone(), pc.clone());
                }
                let (me, p, c) = (self.clone(), project.clone(), self.cancel.clone());
                set.spawn(async move { me.run_one(spec, p, c).await });
            }
            next += size;
            let model = self.wave_label(&forced);
            let mut wave_res: Vec<AgentResult> = Vec::new();
            while let Some(r) = set.join_next().await {
                if let Ok(r) = r {
                    wave_res.push(r);
                }
            }
            wave_res.sort_by(|a, b| a.id.len().cmp(&b.id.len()).then(a.id.cmp(&b.id)));
            cands.extend(wave_res.iter().cloned());
            cands.sort_by(|a, b| a.id.len().cmp(&b.id.len()).then(a.id.cmp(&b.id)));

            // Select among everything so far. Candidates run with the kept tests restored.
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
                sel = None;
                self.record_wave(w, *size, vec![model], tok0, cost0, false);
                if w + 1 < sizes.len() {
                    let failed: Vec<&AgentResult> = wave_res.iter().collect();
                    note = self.failure_note(&start, &failed);
                }
                continue;
            }
            let checks = futures_join(live.iter().map(|(_, st, _)| self.engine.check(project, st, &profile, "solve-select", Priority::Speculative, false))).await;
            // Columns: kept reproduction tests, then the other units seen.
            let mut others: BTreeSet<String> = base_grade.1.units.iter().map(|u| u.unit.clone()).filter(|u| !is_repro(u)).collect();
            for r in checks.iter().flatten() {
                others.extend(r.units.iter().map(|u| u.unit.clone()).filter(|u| !is_repro(u)));
            }
            let mut columns: Vec<String> = repro_units.iter().map(|n| format!("repro:{n}")).collect();
            columns.extend(others.iter().map(|u| format!("existing:{u}")));
            let base_ok: HashSet<&str> = base_grade.1.units.iter().filter(|u| u.ok).map(|u| u.unit.as_str()).collect();
            let mut rows: Vec<Row> = Vec::new();
            let mut fail_notes: Vec<String> = Vec::new();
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
                let gist = chk.and_then(|r| r.units.iter().find(|u| !u.ok).map(|u| format!("{}: {}", u.unit, crate::swarm::failure_gist(&u.output)))).unwrap_or_default();
                let failing: Vec<String> = chk.map(|r| r.units.iter().flat_map(|u| u.failing.clone()).take(8).collect()).unwrap_or_default();
                let files = changed_between(&start, &live[i].1);
                fail_notes.push(format!(
                    "Attempt {id} failed.\nFailure output: {detail}; failing tests: {}\n{gist}\nIts diff: changed {} ({} added/removed lines)",
                    failing.join(", "),
                    files.join(", "),
                    d.len()
                ));
                let agreement: f64 = live.iter().enumerate().filter(|(j, _)| *j != i).map(|(_, o)| jaccard(d, &o.2)).sum();
                rows.push(Row { id: id.clone(), repro_passed: passed.iter().take(repro_units.len()).filter(|b| **b).count(), passed, broke, lines: d.len(), agreement, detail });
            }
            let best = rank(&rows)[0];
            let ok = rows[best].repro_passed == repro_units.len() && rows[best].broke == 0;
            self.record_wave(w, *size, vec![model], tok0, cost0, ok);
            if !ok && w + 1 < sizes.len() {
                note = format!("\n\nAn earlier attempt failed this way; do not repeat it.\n{}", fail_notes[best]);
                self.log(format!("wave {} did not verify; escalating", w + 1));
            }
            sel = Some((live, rows, columns, fail_notes));
            if ok {
                break;
            }
        }
        let Some((live, rows, columns, _)) = sel else {
            let s = format!("solve: no candidate produced a change ({} reproduction test(s) kept)\n{}\n{}", repro_files.len(), notes.join("\n"), self.waves_text());
            return Ok((base.clone(), None, 0, s));
        };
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
        let summary =
            format!("solve: selected {} of {} candidates ({mode}){}\n{}\n{}{}", winner.id, rows.len(), if ok { "" } else { "; no candidate fully passed" }, notes.join("\n"), table, self.waves_text());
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
