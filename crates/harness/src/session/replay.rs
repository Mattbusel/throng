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
//! path) is never replayed, nor one whose exit code and last test summary
//! could hide a failing test run (`A || B`, `A; B`: [`one_verdict`]); the
//! base run is recorded, never required to fail.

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
/// when the command starts a test runner and it exited. The command is kept
/// as the agent wrote it (only trimmed), so a replay runs that command.
pub fn record(command: &str, tool_output: &str) -> Option<AgentRun> {
    let command = command.trim().to_string();
    let kind = runner::runner_of(&command);
    if kind == RunnerKind::Other || leaves_workspace(&command) || !one_verdict(&command) {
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
        let key = norm(&r.command);
        if !out.iter().any(|c| norm(c) == key) && runs.iter().any(|x| norm(&x.command) == key && x.passed()) {
            out.push(r.command.clone());
        }
    }
    out.reverse();
    out
}

/// The dedup key of a command: its words, single-spaced.
fn norm(c: &str) -> String {
    c.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A command line as segments and the shell operators between them
/// (`&&`, `||`, `|`, `&`, `;`, newline). `2>&1` and `>&2` are redirections.
fn split_ops(command: &str) -> Vec<(String, &'static str)> {
    let chars: Vec<char> = command.chars().collect();
    let mut out = vec![];
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if let Some(q) = quote {
            if c == q {
                quote = None;
            }
            cur.push(c);
            i += 1;
            continue;
        }
        let next = chars.get(i + 1).copied();
        let op: Option<(&'static str, usize)> = match c {
            '"' | '\'' => {
                quote = Some(c);
                None
            }
            '&' if cur.ends_with('>') || cur.ends_with('<') => None,
            '&' if next == Some('&') => Some(("&&", 2)),
            '&' => Some(("&", 1)),
            '|' if next == Some('|') => Some(("||", 2)),
            '|' => Some(("|", 1)),
            ';' => Some((";", 1)),
            '\n' | '\r' => Some(("\n", 1)),
            _ => None,
        };
        match op {
            Some((o, n)) => {
                out.push((std::mem::take(&mut cur), o));
                i += n;
            }
            None => {
                cur.push(c);
                i += 1;
            }
        }
    }
    out.push((cur, ""));
    out
}

/// Do the command's exit code and its last test summary speak for every
/// test run in it? From the first test-runner segment on, segments may only
/// be joined by `&&` (a failure stops the chain) or piped into a filter
/// (`| tail -5`), and two test runs only by `&&`. `A || B`, `A; B`, `A & B`
/// and a newline can end on a passing run, or on any command printing a
/// passing summary, after a failing one: never replayed. After the last
/// test run, `; echo exit=$?`, `|| true` and the like are fine: they print
/// no test summary, and the runner's own summary still decides.
fn one_verdict(command: &str) -> bool {
    let parts = split_ops(command);
    let runners: Vec<usize> = parts.iter().enumerate().filter(|(_, (seg, _))| runner::runner_of(seg) != RunnerKind::Other).map(|(i, _)| i).collect();
    let (Some(&first), Some(&last)) = (runners.first(), runners.last()) else { return false };
    // The operator after segment i joins segments i and i + 1.
    parts.iter().enumerate().skip(first).all(|(i, (_, op))| match *op {
        "" | "&&" => true,
        "|" => i >= last,
        _ => i >= last && parts[i + 1..].iter().all(|(seg, _)| quiet(seg)),
    })
}

/// A segment that runs no test and prints no test summary: nothing,
/// `true`, `exit N`, or an `echo` of something that is not a summary.
fn quiet(seg: &str) -> bool {
    let s = seg.trim();
    let first = s.split_whitespace().next().unwrap_or("").to_ascii_lowercase();
    match first.as_str() {
        "" | "true" | ":" | "exit" => s.split_whitespace().count() <= 2,
        "echo" | "echo." => runner::tally(RunnerKind::Other, s.get(first.len()..).unwrap_or("")).is_none(),
        _ => false,
    }
}

/// The tool a check's runner needed and did not find: every failing unit
/// (`(exit code, output)`) says its runner could not start
/// ([`runner::unavailable`]). One unit with a real failure beside an
/// unavailable one is a failing check, never an unavailable one.
pub fn unavailable_tool<'a>(command: &str, failing: impl IntoIterator<Item = (i32, &'a str)>) -> Option<String> {
    let mut tool = None;
    for (code, out) in failing {
        let t = runner::unavailable(command, code, out)?;
        tool.get_or_insert(t);
    }
    tool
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
        // The engine's output already ends with "[throng: timed out after N s]".
        Ok(o) if o.timed_out => (-2, o.output, ms),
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
            src: String::new(),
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
    let timed_out = units.iter().filter(|u| u.exit_code == -2).map(|u| u.unit.clone()).collect();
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
        timed_out,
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
    fn unavailable_only_when_every_failing_unit_could_not_start() {
        let missing = "'eslint' is not recognized as an internal or external command,\noperable program or batch file.\n";
        let failed = "Ran 3 tests in 0.1s\n\nFAILED (failures=1)\n";
        assert_eq!(unavailable_tool("npm test", [(1, missing)]), Some("eslint".into()));
        assert_eq!(unavailable_tool("npm test", [(1, missing), (1, missing)]), Some("eslint".into()));
        assert_eq!(unavailable_tool("python -m unittest", [(1, missing), (1, failed)]), None, "a real failure beside it");
        assert_eq!(unavailable_tool("python -m unittest", [(1, failed), (1, missing)]), None);
        assert_eq!(unavailable_tool("npm test", std::iter::empty()), None);
    }

    #[test]
    fn chains_that_could_hide_a_failing_run_are_never_recorded() {
        let ok = "exit 0 in 9 ms\n1 failed in 0.1s\n...\n3 passed in 0.1s\n";
        for c in [
            "python -m pytest a.py || python -m pytest b.py",
            "python -m pytest a.py; python -m pytest b.py",
            "python -m pytest a.py & python -m pytest b.py",
            "python -m pytest a.py\npython -m pytest b.py",
            "python -m pytest a.py | tail -3 && python -m pytest b.py",
            "python tests/runtests.py a || true; python -c \"print('3 passed in 0.1s')\"",
            "python -m pytest a.py; tox -e py",
            "python -m pytest a.py; echo 3 passed in 0.1s",
            "python -m pytest a.py || python -c \"print(1)\"",
            "cd tests || python runtests.py a; python -m pytest b.py",
        ] {
            assert!(record(c, ok).is_none(), "{c}");
        }
        for c in [
            "python -m pytest a.py && python -m pytest b.py",
            "python -m pytest a.py 2>&1 | tail -5",
            "cd tests && python runtests.py a",
            "cd tests; python runtests.py a",
            "python -m pytest -q;",
            "python -m pytest -k \"a or b\" && echo done",
            "python -m pytest a.py || true",
            "python bin/test a.py; echo exit=$?",
            "python tests/runtests.py a & echo %ERRORLEVEL%",
            "python -m pytest a.py 2>&1 | tail -5; exit 0",
        ] {
            assert!(record(c, ok).is_some(), "{c}");
        }
        // The command is replayed as written: a newline before the runner stays.
        assert_eq!(record("cd tests\npython runtests.py a", ok).unwrap().command, "cd tests\npython runtests.py a");
    }

    #[test]
    fn pick_takes_the_latest_passing_commands_deduplicated() {
        let p = |c: &str| run(c, "Ran 3 tests in 0.1s\n\nOK\n").unwrap();
        let f = |c: &str| run(c, "Ran 3 tests in 0.1s\n\nFAILED (failures=1)\n").unwrap();
        assert!(pick(&[]).is_empty());
        assert!(pick(&[f("python -m unittest a")]).is_empty(), "never passed: not replayed");
        // Deduplicated by words; the latest spelling is replayed as written.
        assert_eq!(pick(&[p("python -m unittest a"), p("python  -m unittest a")]), vec!["python  -m unittest a"]);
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
