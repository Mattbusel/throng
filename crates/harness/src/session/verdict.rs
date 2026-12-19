//! The verdict a turn, a swarm or a check ends with: one honest outcome, the
//! exit code that goes with it, and the evidence behind it (which checks ran
//! and what they found, which gates passed, which files changed, what it
//! cost). Schema `throng.verdict/1`. Every surface emits the same object:
//! `throng -p --json` (the `result` line), the `throng ci` summary and
//! receipt, the MCP tools `throng_result` and `throng_verify`, and the
//! `session.turn` end event of the `throng serve` bridge.
//!
//! | outcome | exit | meaning |
//! | --- | --- | --- |
//! | `verified_change` | 0 | files changed, the checks pass on the result, and (in a session) the change was applied |
//! | `answered` | 0 | an ask or plan turn answered without changing files |
//! | `not_verified` | 3 | files changed but a check failed or did not finish, the change was not applied (ask mode, or verified mode could not write it), or nothing changed while the last check failed |
//! | `unchecked_change` | 3 | files changed and no check could vouch for them: the repository has no check to run, or the only check was the agent's replayed test run of tests that are new in the change |
//! | `no_change` | 3 | a change was asked for (verified mode) and no file changed |
//! | `error` | 1 | no model, a provider failure, bad arguments (2: usage errors) |
//!
//! `applied` says whether the change is in the user's files when the turn
//! ends. In verified mode, apply policy `best` (the default) writes the
//! turn's best attempt even when it is not verified: the outcome stays
//! `not_verified` or `unchecked_change` (exit 3), `applied` is true, the
//! line says `applied: yes (not verified)` and the note says why. Policy
//! `verified` writes only a verified change.

use super::cost::{self, Tally};
use super::Mode;
use crate::events::CheckBrief;
use serde::{Deserialize, Serialize};

pub const SCHEMA: &str = "throng.verdict/1";

/// Verified change, or an answer.
pub const EXIT_OK: i32 = 0;
/// No model, a provider failure, bad arguments.
pub const EXIT_ERROR: i32 = 1;
/// The command line itself is wrong (missing prompt, no terminal for a session).
pub const EXIT_USAGE: i32 = 2;
/// Not verified, unchecked, or no change.
pub const EXIT_NOT_DONE: i32 = 3;

/// The one line that tells people how to give a repository a check.
pub const ADD_CHECK_HINT: &str = "no check is configured for this repository, so the change could not be verified. Add one to throng.toml: [check.test] then run = \"<your test command>\"";

/// How to choose the check yourself, appended to the note when the check
/// could not run.
pub const CONFIGURE_HINT: &str = "Set your test command in throng.toml: [check.test] then run = \"<your test command>\"";

/// `checks.source`: the check came from the repository's `throng.toml`.
pub const SOURCE_CONFIGURED: &str = "configured";
/// `checks.source`: throng detected the check (built-in Rust profiles, ecosystem detection).
pub const SOURCE_DETECTED: &str = "detected";
/// `checks.source`: no configured check and the detected one could not run
/// (or there was none), so the engine re-ran the agent's own test commands.
pub const SOURCE_REPLAY: &str = "agent_replay";

/// The note of an ask-mode change whose checks pass: it stays pending (ask
/// mode never applies), so it is not a verified change.
pub const NOTE_ASK_PENDING: &str = "the change passed its checks and is pending: ask mode does not apply changes";

/// The note of a verified-mode change whose checks pass but that could not
/// be written to the files.
pub const NOTE_NOT_APPLIED: &str = "the change passed its checks but was not applied";

/// Appended to the note of a change that is not verified and was written to
/// the files anyway as the turn's best attempt (apply policy `best`).
pub const NOTE_APPLIED_BEST: &str = "written to your files as the turn's best attempt";

/// The note of a change whose only check was the agent's replayed test run
/// of tests the change itself added, with no independent proof test passed.
pub const NOTE_NEW_TESTS_ONLY: &str =
    "the replayed test run ran only tests that are new in this change (none of them ran on the untouched repository), and no independent proof test passed, so no existing test checked the change";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Hash)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    VerifiedChange,
    NotVerified,
    UncheckedChange,
    NoChange,
    Answered,
    Error,
}

impl Outcome {
    pub fn exit_code(self) -> i32 {
        match self {
            Outcome::VerifiedChange | Outcome::Answered => EXIT_OK,
            Outcome::NotVerified | Outcome::UncheckedChange | Outcome::NoChange => EXIT_NOT_DONE,
            Outcome::Error => EXIT_ERROR,
        }
    }

    /// The schema name, e.g. `not_verified`.
    pub fn as_str(self) -> &'static str {
        match self {
            Outcome::VerifiedChange => "verified_change",
            Outcome::NotVerified => "not_verified",
            Outcome::UncheckedChange => "unchecked_change",
            Outcome::NoChange => "no_change",
            Outcome::Answered => "answered",
            Outcome::Error => "error",
        }
    }

    /// Words for people, e.g. "not verified".
    pub fn words(self) -> &'static str {
        match self {
            Outcome::VerifiedChange => "verified",
            Outcome::NotVerified => "NOT verified",
            Outcome::UncheckedChange => "changed, not checked",
            Outcome::NoChange => "no change",
            Outcome::Answered => "answered",
            Outcome::Error => "error",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Gate {
    pub name: String,
    /// pass | fail | not_installed
    pub status: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Checks {
    /// The check's command (or profile name when the command is not known).
    /// For `agent_replay`, the replayed commands joined by `; `.
    pub command: String,
    pub ran: bool,
    /// Tests passed and failed, summed over the check's units. A unit whose
    /// output has no test counts counts as one test.
    pub passed: u64,
    pub failed: u64,
    /// configured | detected | agent_replay (see the `SOURCE_*` constants).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub source: String,
    /// The tool or module the detected check needed and did not find (its
    /// runner could not start). The check did not run: `ran` is false.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unavailable: Option<String>,
    /// `agent_replay`: each replayed command, on the change and, for the
    /// record, on the untouched repository.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub replay: Vec<ReplayRun>,
}

/// One of the agent's test commands, replayed by the engine.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ReplayRun {
    pub command: String,
    /// The runner it starts (`crate::runner::RunnerKind`), e.g. `django_runtests`.
    pub runner: String,
    /// On the change: decides the verdict.
    pub candidate: RunCounts,
    /// On the untouched repository: never required to fail (the goal may be
    /// a refactor).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<RunCounts>,
    /// The run on the untouched repository ran at least one test that exists
    /// there (`replay::ran_existing_tests`). When no replayed command did,
    /// every test the replay ran is new in the change, and the replay alone
    /// does not verify it.
    #[serde(skip)]
    pub base_tests: bool,
}

/// A command's exit code and the tests its runner reported.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RunCounts {
    pub exit_code: i32,
    pub passed: u64,
    /// Failed by assertion or by error.
    pub failed: u64,
    pub skipped: u64,
    /// The runner reported its tests (false: no summary, so no test counts).
    pub counted: bool,
}

impl RunCounts {
    /// Exited 0 and ran at least one test, none failing.
    pub fn passes(&self) -> bool {
        self.exit_code == 0 && self.counted && self.passed > 0 && self.failed == 0
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Cost {
    pub tokens_in: u64,
    pub tokens_out: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    /// What the calls cost at API list prices. On a plan lane (Claude Code on
    /// your Claude login) the plan pays, and this is the list-price equivalent.
    pub usd_list_equivalent: f64,
    /// claude-plan | chatgpt-plan | api | local
    pub billed_to: String,
}

impl Cost {
    pub fn from_tally(t: &Tally, billed_to: &str) -> Cost {
        Cost {
            tokens_in: t.input_tokens,
            tokens_out: t.output_tokens,
            cache_read: t.cache_read_tokens,
            cache_write: t.cache_write_tokens,
            usd_list_equivalent: t.usd,
            billed_to: billed_to.to_string(),
        }
    }

    pub fn tokens(&self) -> u64 {
        self.tokens_in + self.tokens_out + self.cache_read + self.cache_write
    }

    /// "$0.0012 list-price equivalent, billed to your Claude plan · 6,951 tokens".
    pub fn label(&self) -> String {
        format!("{} · {} tokens", cost::usd_label(self.usd_list_equivalent, &self.billed_to), cost::thousands(self.tokens()))
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Verdict {
    pub schema: String,
    pub outcome: Outcome,
    pub exit_code: i32,
    /// existing_tests | proof | none. `proof`: the change passed the existing
    /// checks AND every kept examiner-written test (tests that failed on the
    /// untouched code by an assertion). When no examiner test was kept the
    /// evidence stays `existing_tests` and the proof gate reads `none_kept`.
    pub evidence: String,
    pub gates: Vec<Gate>,
    pub checks: Checks,
    pub files_changed: Vec<String>,
    pub cost: Cost,
    pub model: String,
    pub duration_ms: u64,
    /// Why, in one line, when the outcome needs explaining.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// The proof gate's tests, when it ran: the examiner's model, the tests
    /// kept and discarded (with the reason), and the kept tests that fail on
    /// the change. Its status is the `proof` entry in `gates`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proof: Option<crate::proof::ProofReport>,
    /// The change is in the user's files at the end of the turn: a verified
    /// change, or (apply policy `best`, the default) the turn's best attempt
    /// that is not verified. With exit 3 it means "written, not verified".
    #[serde(default)]
    pub applied: bool,
}

impl Verdict {
    pub fn new(outcome: Outcome) -> Verdict {
        Verdict {
            schema: SCHEMA.into(),
            outcome,
            exit_code: outcome.exit_code(),
            evidence: "none".into(),
            gates: vec![],
            checks: Checks::default(),
            files_changed: vec![],
            cost: Cost::default(),
            model: String::new(),
            duration_ms: 0,
            note: None,
            proof: None,
            applied: false,
        }
    }

    /// An error verdict: no model, a provider failure, bad arguments (exit 1),
    /// or a usage error (exit 2).
    pub fn error(message: impl Into<String>, exit_code: i32) -> Verdict {
        let mut v = Verdict::new(Outcome::Error);
        v.exit_code = exit_code;
        let m: String = message.into();
        v.note = Some(m.lines().next().unwrap_or("").chars().take(400).collect());
        v
    }

    /// Fill checks, gates and evidence from a check result. `command` is the
    /// check's command line (or its profile name).
    pub fn with_check(mut self, c: &CheckBrief, command: &str) -> Verdict {
        self.checks = checks_of(c, command);
        self.gates = gates_of(c);
        self.evidence = "existing_tests".into();
        self
    }

    pub fn with_note(mut self, note: impl Into<String>) -> Verdict {
        let n: String = note.into();
        if !n.trim().is_empty() {
            self.note = Some(n);
        }
        self
    }

    /// One line for people: "NOT verified (1 test still failing) · README.md · $0.0012 ...".
    pub fn line(&self) -> String {
        let mut s = self.outcome.words().to_string();
        if let Some(n) = &self.note {
            s.push_str(&format!(" ({n})"));
        }
        if self.applied && self.outcome != Outcome::VerifiedChange {
            s.push_str(" · applied: yes (not verified)");
        }
        let kept = self.proof.as_ref().map(|p| p.kept.len()).unwrap_or(0);
        let tests = |n: usize| format!("{n} independent proof test{}", if n == 1 { "" } else { "s" });
        // A replayed check with proof: the agent's tests were replayed AND the
        // examiner's tests passed on the change.
        let replay_proof = self.checks.source == SOURCE_REPLAY && self.evidence == "proof";
        if self.checks.source == SOURCE_REPLAY {
            let verb = if self.outcome == Outcome::VerifiedChange { "verified by replaying" } else { "replayed" };
            s.push_str(&format!(" · {verb} your agent's test run: {}", self.checks.command));
            if replay_proof {
                s.push_str(&format!(", and {} passed", tests(kept)));
            }
        }
        if self.checks.ran {
            s.push_str(&format!(" · check: {} passed, {} failed", self.checks.passed, self.checks.failed));
        }
        if let (Some(g), false) = (self.gates.iter().find(|g| g.name == "proof"), replay_proof) {
            s.push_str(&match g.status.as_str() {
                "none_kept" => " · proof: none kept".to_string(),
                "not_run" => " · proof: not run".to_string(),
                st => format!(" · proof: {st} ({kept} independent test{})", if kept == 1 { "" } else { "s" }),
            });
        }
        s.push_str(&format!(" · {}", self.cost.label()));
        s
    }

    /// Record the proof gate: its `gates` entry, the `proof` field, and
    /// evidence `proof` when a verified change passed kept examiner tests.
    pub fn with_proof(mut self, status: crate::proof::Status, report: crate::proof::ProofReport) -> Verdict {
        use crate::proof::Status;
        self.gates.retain(|g| g.name != "proof");
        self.gates.push(Gate { name: "proof".into(), status: status.as_str().into() });
        if self.outcome == Outcome::VerifiedChange {
            match status {
                Status::Pass if !report.kept.is_empty() => self.evidence = "proof".into(),
                Status::NoneKept => {
                    let n = report.discarded.len();
                    let why = if n == 0 { String::new() } else { format!(", {n} discarded") };
                    self.note = Some(match self.note.take() {
                        Some(x) => format!("{x}; proof: none kept{why}"),
                        None => format!("proof: none kept{why}"),
                    });
                }
                _ => {}
            }
        }
        if status == Status::Fail && !report.candidate_failures.is_empty() {
            let names = report.candidate_failures.iter().map(|n| n.rsplit("::").next().unwrap_or(n)).collect::<Vec<_>>().join(", ");
            let one = report.candidate_failures.len() == 1;
            self.note = Some(format!("independent proof test{} {} on the change: {names}", if one { "" } else { "s" }, if one { "fails" } else { "fail" }));
        }
        self.proof = Some(report);
        self
    }
}

/// Tests passed and failed in a check; a unit without test counts is one test.
pub fn checks_of(c: &CheckBrief, command: &str) -> Checks {
    let mut passed = 0u64;
    let mut failed = 0u64;
    for u in &c.units {
        let (p, f) = (u.passed as u64, u.failed as u64);
        if p + f == 0 {
            if u.ok {
                passed += 1;
            } else {
                failed += 1;
            }
        } else {
            passed += p;
            failed += if u.ok { f } else { f.max(1) };
        }
    }
    Checks { command: if command.is_empty() { c.profile.clone() } else { command.to_string() }, ran: true, passed, failed, ..Default::default() }
}

/// The line `-p` prints on stderr for an `unchecked_change`: how to give the
/// repository a check. The note already says it when the check could not run.
pub fn unchecked_hint(v: &Verdict) -> Option<String> {
    if v.outcome != Outcome::UncheckedChange {
        return None;
    }
    if v.note.as_deref().is_some_and(|n| n.contains("throng.toml")) {
        return None;
    }
    Some(ADD_CHECK_HINT.to_string())
}

/// The main check and each gate profile with its status.
pub fn gates_of(c: &CheckBrief) -> Vec<Gate> {
    let main_ok = !c.units.is_empty() && c.units.iter().all(|u| u.ok);
    let mut g = vec![Gate { name: c.profile.clone(), status: if main_ok { "pass" } else { "fail" }.into() }];
    for r in &c.gates {
        if r.profile == c.profile {
            continue;
        }
        g.push(Gate {
            name: r.profile.clone(),
            status: if !r.installed {
                "not_installed"
            } else if r.ok {
                "pass"
            } else {
                "fail"
            }
            .into(),
        });
    }
    g
}

/// Did the check pass outright: every unit of the main check and every gate?
/// Pre-existing failures still count as failures: a change is verified only
/// when the checks pass on the result.
pub fn passes(c: &CheckBrief) -> bool {
    c.ok && !c.units.is_empty() && c.units.iter().all(|u| u.ok) && c.gates.iter().all(|g| g.ok)
}

/// What a session turn did, as far as its verdict goes.
#[derive(Clone, Debug)]
pub struct TurnFacts<'a> {
    pub mode: Mode,
    /// The turn stopped with an error (model call failed).
    pub error: bool,
    /// Files the turn changed, applied or not.
    pub files: Vec<String>,
    /// Files were written to the user's repository.
    pub applied: bool,
    /// The repository has a check profile.
    pub has_check: bool,
    /// The hand-back check of the final state, if it ran.
    pub final_check: Option<&'a CheckBrief>,
    /// The final check belongs to an earlier state (the turn stopped early).
    pub final_stale: bool,
    /// The last check the lead ran itself during the turn.
    pub lead_check: Option<&'a CheckBrief>,
    /// Why the turn stopped early, if it did.
    pub stopped: Option<&'a str>,
    /// Why no check could run on the change (its runner is missing, or the
    /// suite is too large to run whole) when nothing stood in for it. The
    /// change is then unchecked, never "failing".
    pub unavailable: Option<&'a str>,
}

/// The outcome of a session turn and a one-line reason.
pub fn decide(f: &TurnFacts) -> (Outcome, Option<String>) {
    if f.error {
        return (Outcome::Error, f.stopped.map(String::from));
    }
    if f.mode == Mode::Plan || (f.mode == Mode::Ask && f.files.is_empty()) {
        return (Outcome::Answered, None);
    }
    if f.files.is_empty() {
        let last = f.final_check.or(f.lead_check);
        return match last {
            Some(c) if !passes(c) && f.unavailable.is_none() => (Outcome::NotVerified, Some(format!("the check fails ({}) and no file was changed", failing_words(c)))),
            _ => (Outcome::NoChange, Some(stopped_or("no file was changed", f.stopped))),
        };
    }
    if f.final_check.is_none() {
        if let Some(why) = f.unavailable {
            return (Outcome::UncheckedChange, Some(why.to_string()));
        }
    }
    if !f.has_check {
        return (Outcome::UncheckedChange, Some("no check is configured for this repository".into()));
    }
    let Some(c) = f.final_check else {
        return (Outcome::NotVerified, Some(stopped_or("the check did not run on the change", f.stopped)));
    };
    if f.final_stale {
        return (Outcome::NotVerified, Some(stopped_or("the check did not finish on the final change", f.stopped)));
    }
    if !passes(c) {
        return (Outcome::NotVerified, Some(not_passing(c)));
    }
    if !f.applied {
        // Exit 0 means the change is in the files: a change that passed and
        // stayed pending is not verified (ask mode never applies one).
        return (Outcome::NotVerified, Some(if f.mode == Mode::Ask { NOTE_ASK_PENDING } else { NOTE_NOT_APPLIED }.into()));
    }
    (Outcome::VerifiedChange, None)
}

fn stopped_or(what: &str, stopped: Option<&str>) -> String {
    match stopped {
        Some(s) => format!("{what}; stopped: {s}"),
        None => what.to_string(),
    }
}

/// "the check fails on the change: 1 test failing", or "the check did not
/// finish on the change: test timed out after 1200 s (...)".
fn not_passing(c: &CheckBrief) -> String {
    let what = if c.units.iter().any(|u| u.timed_out) { "the check did not finish on the change" } else { "the check fails on the change" };
    format!("{what}: {}", failing_words(c))
}

/// "`test` timed out after 1200 s (not retried: no test had run when the
/// limit hit)", from the lines the engine ends a timed-out unit with.
fn timeout_words(u: &crate::events::UnitBrief) -> String {
    let line = |prefix: &str| u.output_tail.lines().rev().find_map(|l| l.trim().strip_prefix(prefix).map(|r| r.trim_end_matches(']').to_string()));
    let mut s = match line("[throng: timed out after ") {
        Some(t) => format!("{} timed out after {t}", u.unit),
        None => format!("{} timed out", u.unit),
    };
    if let Some(r) = line("[throng: not retried").map(|r| format!("not retried{r}")).or_else(|| line("[throng: retried once").map(|r| format!("retried once{r}"))) {
        s.push_str(&format!(" ({r})"));
    }
    s
}

/// "1 test failing" / "gate secrets failed" / "the suite did not run" /
/// "test timed out after 1200 s (...)".
fn failing_words(c: &CheckBrief) -> String {
    // A unit that timed out has no test outcome: it is named, not counted as a failing test.
    let finished = CheckBrief { units: c.units.iter().filter(|u| !u.timed_out).cloned().collect(), ..c.clone() };
    let ch = checks_of(&finished, "");
    let mut parts = vec![];
    if ch.failed > 0 {
        parts.push(format!("{} test{} failing", ch.failed, if ch.failed == 1 { "" } else { "s" }));
    }
    for u in c.units.iter().filter(|u| u.timed_out) {
        parts.push(timeout_words(u));
    }
    for g in c.gates.iter().filter(|g| !g.ok) {
        parts.push(format!("gate {} failed", g.profile));
    }
    if parts.is_empty() {
        parts.push(if c.units.is_empty() { "nothing ran".into() } else { "not accepted".into() });
    }
    parts.join(", ")
}

/// The verdict of a swarm's result (`throng ci`, MCP `throng_result`).
/// `verified`: the swarm handed back a change its final check passed (a
/// swarm's check has no pre-existing-failure allowance).
pub fn for_swarm(verified: bool, check: Option<&CheckBrief>, files: Vec<String>, cost: Cost, model: &str, duration_ms: u64) -> Verdict {
    let outcome = if verified {
        Outcome::VerifiedChange
    } else if files.is_empty() {
        Outcome::NoChange
    } else {
        Outcome::NotVerified
    };
    let mut v = Verdict::new(outcome);
    if let Some(c) = check {
        v = v.with_check(c, &c.profile.clone());
    }
    v.files_changed = files;
    v.cost = cost;
    v.model = model.to_string();
    v.duration_ms = duration_ms;
    if outcome == Outcome::NotVerified {
        v.note = check.map(not_passing).or(Some("no change passed the check".into()));
    }
    v
}

/// Paths a unified diff touches (`+++ b/<path>`, or `--- a/<path>` for deletions).
pub fn files_in_patch(patch: &str) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    let mut minus: Option<String> = None;
    for l in patch.lines() {
        if let Some(p) = l.strip_prefix("--- a/") {
            minus = Some(p.trim().to_string());
        } else if let Some(p) = l.strip_prefix("+++ ") {
            let p = p.trim();
            let path = if p == "/dev/null" { minus.take() } else { Some(p.strip_prefix("b/").unwrap_or(p).to_string()) };
            if let Some(p) = path {
                if !out.contains(&p) {
                    out.push(p);
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::UnitBrief;

    fn unit(ok: bool, passed: u32, failed: u32) -> UnitBrief {
        UnitBrief {
            unit: "u".into(),
            ok,
            exit_code: if ok { 0 } else { 1 },
            passed,
            failed,
            cached: false,
            ran_for: "x".into(),
            ran_at_ms: 0,
            failing: vec![],
            flaky: vec![],
            output_tail: String::new(),
            timed_out: false,
        }
    }

    #[test]
    fn a_timed_out_check_says_so_in_the_note() {
        let mut t = unit(false, 0, 0);
        t.unit = "test".into();
        t.exit_code = -2;
        t.timed_out = true;
        t.output_tail = "Found 1 test(s).\n[throng: timed out after 1200 s]\n[throng: not retried: no test had run when the limit hit]".into();
        let c = check(false, vec![t.clone()]);
        let (o, note) = decide(&facts(Mode::Verified, &["a.py"], Some(&c), None));
        assert_eq!(o, Outcome::NotVerified);
        assert_eq!(note.as_deref(), Some("the check did not finish on the change: test timed out after 1200 s (not retried: no test had run when the limit hit)"));
        // Next to a real failure, both are named; the timeout is not counted as a failing test.
        let c = check(false, vec![t, unit(false, 3, 1)]);
        let (_, note) = decide(&facts(Mode::Verified, &["a.py"], Some(&c), None));
        assert_eq!(note.as_deref(), Some("the check did not finish on the change: 1 test failing, test timed out after 1200 s (not retried: no test had run when the limit hit)"));
        let v = for_swarm(false, Some(&c), vec!["a.py".into()], Cost::default(), "m", 0);
        assert!(v.note.as_deref().unwrap_or("").contains("timed out after 1200 s"), "{:?}", v.note);
        // The flag stays out of the JSON of units that finished.
        let j = serde_json::to_value(unit(true, 1, 0)).unwrap();
        assert!(j.get("timed_out").is_none(), "{j}");
    }

    fn check(ok: bool, units: Vec<UnitBrief>) -> CheckBrief {
        CheckBrief { profile: "test".into(), ok, outcome: "ran".into(), summary: String::new(), wait_ms: 0, state_id: String::new(), units, gates: vec![] }
    }

    fn facts<'a>(mode: Mode, files: &[&str], fc: Option<&'a CheckBrief>, lc: Option<&'a CheckBrief>) -> TurnFacts<'a> {
        TurnFacts {
            mode,
            error: false,
            files: files.iter().map(|s| s.to_string()).collect(),
            applied: !files.is_empty(),
            has_check: true,
            final_check: fc,
            final_stale: false,
            lead_check: lc,
            stopped: None,
            unavailable: None,
        }
    }

    #[test]
    fn outcomes_and_exit_codes() {
        let pass = check(true, vec![unit(true, 2, 0)]);
        let fail = check(false, vec![unit(false, 1, 1)]);
        // A gate-accepted check with pre-existing failures is not verified.
        let preexisting = check(true, vec![unit(false, 1, 1)]);
        assert_eq!(decide(&facts(Mode::Verified, &[], None, None)).0, Outcome::NoChange);
        assert_eq!(decide(&facts(Mode::Verified, &[], None, Some(&fail))).0, Outcome::NotVerified);
        assert_eq!(decide(&facts(Mode::Verified, &[], None, Some(&pass))).0, Outcome::NoChange);
        assert_eq!(decide(&facts(Mode::Verified, &["a"], Some(&pass), None)).0, Outcome::VerifiedChange);
        assert_eq!(decide(&facts(Mode::Verified, &["a"], Some(&fail), None)).0, Outcome::NotVerified);
        assert_eq!(decide(&facts(Mode::Verified, &["README.md"], Some(&preexisting), None)).0, Outcome::NotVerified);
        assert_eq!(decide(&facts(Mode::Verified, &["a"], None, None)).0, Outcome::NotVerified);
        assert_eq!(decide(&facts(Mode::Ask, &[], None, None)).0, Outcome::Answered);
        assert_eq!(decide(&facts(Mode::Plan, &[], None, Some(&fail))).0, Outcome::Answered);
        let mut f = facts(Mode::Verified, &["a"], Some(&pass), None);
        f.has_check = false;
        assert_eq!(decide(&f).0, Outcome::UncheckedChange);
        let mut f = facts(Mode::Verified, &["a"], Some(&pass), None);
        f.applied = false;
        assert_eq!(decide(&f), (Outcome::NotVerified, Some(NOTE_NOT_APPLIED.into())));
        // Ask mode never gives a verified change: a passing change stays pending.
        let mut f = facts(Mode::Ask, &["a"], Some(&pass), None);
        f.applied = false;
        assert_eq!(decide(&f), (Outcome::NotVerified, Some(NOTE_ASK_PENDING.into())));
        assert_eq!(decide(&f).0.exit_code(), 3);
        let mut f = facts(Mode::Verified, &["a"], Some(&pass), None);
        f.final_stale = true;
        assert_eq!(decide(&f).0, Outcome::NotVerified);
        let mut f = facts(Mode::Verified, &[], None, None);
        f.error = true;
        assert_eq!(decide(&f).0, Outcome::Error);
        // A check whose runner could not start: unchecked, never failing.
        let mut f = facts(Mode::Verified, &["a"], None, Some(&fail));
        f.unavailable = Some("the check `python -m pytest -q` could not run: pytest is not installed");
        assert_eq!(decide(&f), (Outcome::UncheckedChange, Some("the check `python -m pytest -q` could not run: pytest is not installed".into())));
        let mut f = facts(Mode::Verified, &[], None, Some(&fail));
        f.unavailable = Some("x");
        assert_eq!(decide(&f).0, Outcome::NoChange);
        for (o, c) in [(Outcome::VerifiedChange, 0), (Outcome::Answered, 0), (Outcome::NotVerified, 3), (Outcome::UncheckedChange, 3), (Outcome::NoChange, 3), (Outcome::Error, 1)] {
            assert_eq!(o.exit_code(), c, "{o:?}");
            assert_eq!(serde_json::to_value(o).unwrap(), serde_json::json!(o.as_str()));
        }
    }

    #[test]
    fn verdict_json_shape() {
        let c = check(false, vec![unit(false, 3, 1), unit(true, 0, 0)]);
        let v = Verdict::new(Outcome::NotVerified).with_check(&c, "pytest -q");
        let j = serde_json::to_value(&v).unwrap();
        assert_eq!(j["schema"], "throng.verdict/1");
        assert_eq!(j["outcome"], "not_verified");
        assert_eq!(j["exit_code"], 3);
        assert_eq!(j["evidence"], "existing_tests");
        assert_eq!(j["checks"], serde_json::json!({"command": "pytest -q", "ran": true, "passed": 4, "failed": 1}));
        let mut r = Verdict::new(Outcome::VerifiedChange).with_check(&check(true, vec![unit(true, 72, 0)]), "python tests/runtests.py aggregation");
        r.checks.source = SOURCE_REPLAY.into();
        let j2 = serde_json::to_value(&r).unwrap();
        assert_eq!(j2["checks"]["source"], "agent_replay");
        assert!(r.line().contains("verified by replaying your agent's test run: python tests/runtests.py aggregation"), "{}", r.line());
        r.outcome = Outcome::NotVerified;
        assert!(r.line().contains("replayed your agent's test run: python tests/runtests.py aggregation") && !r.line().contains("verified by"), "{}", r.line());
        assert_eq!(j["gates"][0], serde_json::json!({"name": "test", "status": "fail"}));
        for k in ["tokens_in", "tokens_out", "cache_read", "cache_write", "usd_list_equivalent", "billed_to"] {
            assert!(j["cost"].get(k).is_some(), "cost.{k}");
        }
        for k in ["files_changed", "model", "duration_ms"] {
            assert!(j.get(k).is_some(), "{k}");
        }
        let e = Verdict::error("no model found. Use one of:\n  - ...", EXIT_ERROR);
        assert_eq!((e.outcome, e.exit_code, e.note.as_deref()), (Outcome::Error, 1, Some("no model found. Use one of:")));
    }

    /// A replayed check with kept proof tests that pass: the line says the
    /// agent's tests were replayed and how many independent tests passed;
    /// the source stays agent_replay. No proof template: not run, no claim.
    #[test]
    fn replayed_check_with_proof_says_both() {
        use crate::proof::{Kept, ProofReport, Status};
        let cmd = "python tests/runtests.py calc_tests";
        let replayed = |o: Outcome| {
            let mut v = Verdict::new(o).with_check(&check(o == Outcome::VerifiedChange, vec![unit(o == Outcome::VerifiedChange, 1, 0)]), cmd);
            v.checks.source = SOURCE_REPLAY.into();
            v
        };
        let kept = vec![Kept::new("AddTests.test_sum", "tests/calc_tests/test_throng_proof_0.py")];
        let v = replayed(Outcome::VerifiedChange).with_proof(Status::Pass, ProofReport { kept: kept.clone(), ..Default::default() });
        assert_eq!((v.evidence.as_str(), v.checks.source.as_str()), ("proof", SOURCE_REPLAY));
        assert!(v.line().contains("verified by replaying your agent's test run: python tests/runtests.py calc_tests, and 1 independent proof test passed"), "{}", v.line());
        assert_eq!(v.line().matches("independent").count(), 1, "said once: {}", v.line());
        let two = replayed(Outcome::VerifiedChange).with_proof(Status::Pass, ProofReport { kept: vec![kept[0].clone(), kept[0].clone()], ..Default::default() });
        assert!(two.line().contains(", and 2 independent proof tests passed"), "{}", two.line());
        // A kept test that fails on the change: replayed, never "verified by", and the test is named.
        let f = replayed(Outcome::NotVerified)
            .with_proof(Status::Fail, ProofReport { kept: kept.clone(), candidate_failures: vec!["tests/calc_tests/test_throng_proof_0.py::AddTests.test_sum".into()], ..Default::default() });
        assert_ne!(f.evidence, "proof");
        assert!(f.line().contains("replayed your agent's test run") && !f.line().contains("verified by") && !f.line().contains("passed, and"), "{}", f.line());
        assert!(f.line().contains("independent proof test fails on the change: AddTests.test_sum") && f.line().contains("proof: fail (1 independent test)"), "{}", f.line());
        // No template for the replayed command: the gate did not run, and nothing claims proof.
        let n = replayed(Outcome::VerifiedChange).with_proof(Status::NotRun, ProofReport::default());
        assert_eq!(n.evidence, "existing_tests");
        assert!(n.line().ends_with(&format!(" · proof: not run · {}", n.cost.label())), "{}", n.line());
        assert!(!n.line().contains("independent"), "{}", n.line());
    }

    /// A best attempt written while not verified: exit 3 stays, and the line
    /// and the JSON say plainly that it is in the files and not verified.
    #[test]
    fn an_applied_change_that_is_not_verified_says_so() {
        let mut v = Verdict::new(Outcome::NotVerified).with_note("independent proof test fails on the change: test_x");
        assert_eq!(serde_json::to_value(&v).unwrap()["applied"], false, "not applied by default");
        assert!(!v.line().contains("applied"), "{}", v.line());
        v.applied = true;
        let j = serde_json::to_value(&v).unwrap();
        assert_eq!((j["applied"].as_bool(), j["exit_code"].as_i64(), j["outcome"].as_str()), (Some(true), Some(3), Some("not_verified")));
        assert!(v.line().starts_with("NOT verified (independent proof test fails on the change: test_x) · applied: yes (not verified)"), "{}", v.line());
        let mut ok = Verdict::new(Outcome::VerifiedChange);
        ok.applied = true;
        assert!(!ok.line().contains("not verified"), "{}", ok.line());
    }

    #[test]
    fn patch_files() {
        let p = "--- a/src/x.rs\n+++ b/src/x.rs\n@@ -1 +1 @@\n-a\n+b\n--- /dev/null\n+++ b/new.txt\n@@ -0,0 +1 @@\n+n\n--- a/gone.txt\n+++ /dev/null\n";
        assert_eq!(files_in_patch(p), vec!["src/x.rs", "new.txt", "gone.txt"]);
    }
}
