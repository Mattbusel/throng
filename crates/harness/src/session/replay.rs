//! Replay of the lead's own test runs.
//!
//! When a repository has no configured check (`throng.toml`) and the
//! detected check cannot run (its tool or module is missing) or there is
//! none, the engine re-runs the test commands the lead ran itself through its
//! `run` tool: the most recent distinct ones that passed, at most
//! [`MAX_COMMANDS`]. They run on the final change in the engine's build slot
//! and sandbox, and once on the untouched repository for the record.
//!
//! Guard rails: only test-runner commands count ([`crate::runner::runner_of`]
//! is not `Other`: never `echo`, `true` or `python -c`); a run counts as
//! passed only when it exited 0 and its runner reported at least one test
//! and no failure; a command that leaves the workspace (`cd` to an absolute
//! path) is never replayed; the base run is recorded, never required to fail.

use super::verdict::{ReplayRun, RunCounts};
use crate::runner::{self, RunnerKind, Tally};
use std::sync::Arc;
use std::time::{Duration, Instant};
use throng_engine::cache::UnitResult;
use throng_engine::tree::{hex, WorkspaceState};
use throng_engine::{CheckResult, Engine, Outcome, Project};

/// Most commands replayed on one hand-back.
pub const MAX_COMMANDS: usize = 3;

/// Per command, as the lead's own `run` tool allows.
pub const TIMEOUT: Duration = Duration::from_secs(300);

/// A test command the lead ran and how it ended.
#[derive(Clone, Debug, PartialEq)]
pub struct AgentRun {
    pub command: String,
    pub kind: RunnerKind,
    pub exit_code: i32,
    pub tally: Option<Tally>,
}

impl AgentRun {
    /// Exited 0, and its runner reported at least one test and no failure.
    pub fn passed(&self) -> bool {
        self.exit_code == 0 && self.tally.is_some_and(|t| t.green())
    }
}

/// The `run` tool's result (`exit N in M ms` then the output) as a record,
/// when the command starts a test runner and it exited.
pub fn record(command: &str, tool_output: &str) -> Option<AgentRun> {
    let command = norm(command);
    let kind = runner::runner_of(&command);
    if kind == RunnerKind::Other || leaves_workspace(&command) {
        return None;
    }
    let rest = tool_output.strip_prefix("exit ")?;
    let (code, rest) = rest.split_once(' ')?;
    let exit_code: i32 = code.parse().ok()?;
    if !rest.starts_with("in ") {
        return None;
    }
    let output = rest.split_once('\n').map(|x| x.1).unwrap_or("");
    Some(AgentRun { command, kind, exit_code, tally: runner::tally(kind, output) })
}

/// The commands to replay: the most recent distinct test commands that
/// passed at least once, oldest first, at most [`MAX_COMMANDS`]. A command
/// that passed and later failed is still replayed (and fails the change).
pub fn pick(runs: &[AgentRun]) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for r in runs.iter().rev() {
        if out.len() >= MAX_COMMANDS {
            break;
        }
        if !out.contains(&r.command) && runs.iter().any(|x| x.command == r.command && x.passed()) {
            out.push(r.command.clone());
        }
    }
    out.reverse();
    out
}

fn norm(c: &str) -> String {
    c.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `cd /abs/path && ...`, `cd C:\repo && ...`, `pushd ~`: the command would
/// run somewhere other than the workspace it is replayed in.
fn leaves_workspace(command: &str) -> bool {
    let toks: Vec<&str> = command.split(|c: char| c.is_whitespace() || c == '&' || c == ';' || c == '|').filter(|t| !t.is_empty()).collect();
    toks.windows(2).any(|w| {
        let cd = matches!(w[0].to_ascii_lowercase().as_str(), "cd" | "pushd" | "chdir" | "set-location" | "sl");
        let t = w[1].trim_matches(['"', '\'']);
        let abs = t.starts_with('/') || t.starts_with('\\') || t.starts_with('~') || t.starts_with("/d") || t.as_bytes().get(1) == Some(&b':');
        cd && abs
    })
}

fn counts(exit_code: i32, t: Option<Tally>) -> RunCounts {
    let t2 = t.unwrap_or_default();
    RunCounts { exit_code, passed: t2.passed, failed: t2.failed + t2.errors, skipped: t2.skipped, counted: t.is_some() }
}

/// Run `cmd` on `state` in a build slot. Python bytecode goes to a fresh
/// folder each time, so bytecode from one state cannot grade another.
async fn run_one(engine: &Engine, project: &Arc<Project>, state: &WorkspaceState, cmd: &str, agent: &str) -> (i32, String, u64) {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let cache = std::env::temp_dir().join(format!("throng-replay-{}-{n}", std::process::id()));
    let env = vec![("PYTHONDONTWRITEBYTECODE".to_string(), "1".to_string()), ("PYTHONPYCACHEPREFIX".to_string(), cache.to_string_lossy().to_string())];
    let t0 = Instant::now();
    let r = engine.run_command_with(project, state, agent, vec![cmd.to_string()], env, true, TIMEOUT, false).await;
    let _ = std::fs::remove_dir_all(&cache);
    let ms = t0.elapsed().as_millis() as u64;
    match r {
        Ok(o) if o.timed_out => (-2, format!("{}\n[throng: timed out after {} s]", o.output, TIMEOUT.as_secs()), ms),
        Ok(o) => (o.exit_code, o.output, ms),
        Err(e) => (-1, format!("{e:#}"), ms),
    }
}

/// Replay `commands` on `candidate` (the verdict) and on the untouched
/// repository (the record). The result reads like an engine check of
/// profile `test`, one unit per command.
pub async fn replay(engine: &Engine, project: &Arc<Project>, candidate: &WorkspaceState, commands: &[String], agent: &str) -> (CheckResult, Vec<ReplayRun>) {
    let base = WorkspaceState::new(project.base.clone());
    let t0 = Instant::now();
    let mut units = vec![];
    let mut runs = vec![];
    for cmd in commands {
        let kind = runner::runner_of(cmd);
        // The change and the untouched repository run side by side, in two slots.
        let ((code, out, ms), (bcode, bout, _)) = tokio::join!(run_one(engine, project, candidate, cmd, agent), run_one(engine, project, &base, cmd, agent));
        let tally = runner::tally(kind, &out);
        let cand = counts(code, tally);
        let based = counts(bcode, runner::tally(kind, &bout));
        let failing = runner::classify(kind, &out).into_iter().filter(|t| matches!(t.status, runner::Status::AssertFail | runner::Status::Error)).map(|t| t.name).collect();
        units.push(UnitResult {
            unit: cmd.clone(),
            key: String::new(),
            ok: cand.passes(),
            exit_code: code,
            counts: tally.map(|t| throng_engine::rust::TestCounts { passed: t.passed as u32, failed: (t.failed + t.errors) as u32, ignored: t.skipped as u32, filtered: 0 }),
            failing,
            flaky: vec![],
            output: out,
            duration_ms: ms,
            ran_at_ms: std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0),
            ran_for: agent.to_string(),
        });
        runs.push(ReplayRun { command: cmd.clone(), runner: kind.as_str().into(), candidate: cand, base: Some(based) });
    }
    let ok = !units.is_empty() && units.iter().all(|u| u.ok);
    let summary = summary(ok, &runs);
    let n = units.len();
    let r = CheckResult {
        profile: "test".into(),
        agent: agent.to_string(),
        ok,
        outcome: Outcome::Ran,
        units,
        units_cached: 0,
        units_ran: n,
        wait_ms: t0.elapsed().as_millis() as u64,
        state_id: hex(&candidate.id())[..16].to_string(),
        summary,
        sandbox: engine.sandbox_summary(project),
        cache_integrity_misses: 0,
        reverified: 0,
        evicted: 0,
    };
    (r, runs)
}

/// "verified by replaying your agent's test run: `python tests/runtests.py aggregation` (72 passed)".
pub fn summary(ok: bool, runs: &[ReplayRun]) -> String {
    let each = runs
        .iter()
        .map(|r| {
            let c = &r.candidate;
            let what = if !c.counted {
                format!("exit {}, no test summary", c.exit_code)
            } else if c.passed + c.failed == 0 {
                "ran no tests".to_string()
            } else if c.failed == 0 && c.exit_code == 0 {
                format!("{} passed", c.passed)
            } else if c.failed == 0 {
                format!("{} passed, exit {}", c.passed, c.exit_code)
            } else {
                format!("{} passed, {} failed", c.passed, c.failed)
            };
            format!("`{}` ({what})", r.command)
        })
        .collect::<Vec<_>>()
        .join("; ");
    if ok {
        format!("verified by replaying your agent's test run: {each}")
    } else {
        format!("replayed your agent's test run, and it does not pass on the change: {each}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(cmd: &str, out: &str) -> Option<AgentRun> {
        record(cmd, &format!("exit {} in 120 ms\n{out}", if out.contains("FAILED") || out.contains("failed") { 1 } else { 0 }))
    }

    #[test]
    fn only_test_runs_that_ran_tests_count() {
        assert!(record("echo ok", "exit 0 in 3 ms\nok\n").is_none());
        assert!(record("true", "exit 0 in 3 ms\n").is_none());
        assert!(record("python -c \"print(1)\"", "exit 0 in 3 ms\n1\n").is_none());
        assert!(record("python -m pytest", "BLOCKED by guard (x): y").is_none());
        assert!(record("cd C:/Users/me/repo && python -m pytest", "exit 0 in 3 ms\n1 passed in 0.1s\n").is_none());
        assert!(record("cd /home/me/repo && python -m pytest", "exit 0 in 3 ms\n1 passed in 0.1s\n").is_none());
        let zero = run("python -m unittest", "\nRan 0 tests in 0.000s\n\nOK\n").unwrap();
        assert!(!zero.passed(), "a run of zero tests is not a pass");
        let dj = run("cd tests && python runtests.py aggregation", "Ran 72 tests in 1.2s\n\nOK\n").unwrap();
        assert!(dj.passed());
        assert_eq!(dj.kind, RunnerKind::DjangoRuntests);
        let piped = record("python -m pytest -q 2>&1 | tail -5", "exit 0 in 9 ms\n1 failed, 2 passed in 0.1s\n").unwrap();
        assert!(!piped.passed(), "a pipe's exit 0 does not hide the failures its summary reports");
        let nosummary = record("python -m pytest", "exit 0 in 9 ms\n").unwrap();
        assert!(!nosummary.passed());
    }

    #[test]
    fn pick_takes_the_latest_passing_commands_deduplicated() {
        let p = |c: &str| run(c, "Ran 3 tests in 0.1s\n\nOK\n").unwrap();
        let f = |c: &str| run(c, "Ran 3 tests in 0.1s\n\nFAILED (failures=1)\n").unwrap();
        assert!(pick(&[]).is_empty());
        assert!(pick(&[f("python -m unittest a")]).is_empty(), "never passed: not replayed");
        assert_eq!(pick(&[p("python -m unittest a"), p("python  -m unittest a")]), vec!["python -m unittest a"]);
        let runs = [p("python -m unittest a"), p("python -m unittest b"), p("python -m unittest c"), p("python -m unittest d"), p("python -m unittest b")];
        assert_eq!(pick(&runs), vec!["python -m unittest c", "python -m unittest d", "python -m unittest b"]);
        // Passed, then failed: still replayed, so the failure decides.
        assert_eq!(pick(&[p("python -m unittest a"), f("python -m unittest a")]), vec!["python -m unittest a"]);
    }

    #[test]
    fn summary_words() {
        let ok = ReplayRun { command: "python bin/test x".into(), runner: "sympy_bin_test".into(), candidate: RunCounts { exit_code: 0, passed: 4, failed: 0, skipped: 0, counted: true }, base: None };
        assert_eq!(summary(true, std::slice::from_ref(&ok)), "verified by replaying your agent's test run: `python bin/test x` (4 passed)");
        let zero = ReplayRun { candidate: RunCounts { exit_code: 0, counted: true, ..Default::default() }, ..ok };
        assert!(summary(false, &[zero]).ends_with("(ran no tests)"));
    }
}
