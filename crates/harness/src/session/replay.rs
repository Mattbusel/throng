//! Replay of the lead's own test runs.
//!
//! When a repository has no configured check (`throng.toml`) and the
//! detected check cannot run (its tool or module is missing) or there is
//! none, the engine re-runs the test commands the lead ran itself through its
//! `run` tool: the most recent run of every distinct one, passing or failing,
//! at most [`MAX_COMMANDS`] (the latest). They run on the final change in the
//! engine's build slot and sandbox, and once on the untouched repository.
//!
//! Guard rails: only test-runner commands count ([`crate::runner::runner_of`]
//! is not `Other`: never `echo`, `true` or `python -c`); a run counts as
//! passed only when it exited 0 and its runner reported at least one test
//! and no failure; a command that leaves the workspace (`cd` to an absolute
//! path) is never replayed, nor one whose exit code and last test summary
//! could come from anything but its test runs (`A || B`, `A; B`, a pipe into
//! anything but a pass-through filter, `&& echo 3 passed`: [`one_verdict`]).
//! A replay runs the command up to its last test run ([`replay_form`]), so
//! the runner's own exit code and whole output decide. The base run is never
//! required to fail, but it must have run a test that exists there
//! ([`ReplayRun::base_tests`]): a replay of tests the change itself added
//! does not verify a change on its own.

use super::verdict::{ReplayRun, RunCounts};
use crate::runner::{self, RunnerKind, Status, Tally};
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

/// The commands to replay: the most recent run of every distinct test
/// command the agent ran this turn, passing or failing, oldest first, at
/// most [`MAX_COMMANDS`]. A command that never passed is replayed too, so a
/// failing target test is never left out for an unrelated passing one: over
/// the cap, the commands whose latest run failed go first (the latest of
/// them), then the latest passing ones. Each is in its [`replay_form`].
pub fn pick(runs: &[AgentRun]) -> Vec<String> {
    // (position of the latest run, command, that run passed), newest first.
    let mut latest: Vec<(usize, String, bool)> = vec![];
    for (i, r) in runs.iter().enumerate().rev() {
        let cmd = replay_form(&r.command);
        let key = norm(&cmd);
        if !latest.iter().any(|(_, c, _)| norm(c) == key) {
            latest.push((i, cmd, r.passed()));
        }
    }
    if latest.len() > MAX_COMMANDS {
        latest.sort_by_key(|(i, _, passed)| (*passed, std::cmp::Reverse(*i)));
        latest.truncate(MAX_COMMANDS);
    }
    latest.sort_by_key(|(i, _, _)| *i);
    latest.into_iter().map(|(_, c, _)| c).collect()
}

/// The command as it is replayed: up to and including its last test-runner
/// segment. What may follow it (pass-through filters such as `| tail -5`,
/// and quiet commands such as `; echo exit=$?` or `|| true`, see
/// [`one_verdict`]) changes neither which tests run nor how they end, but
/// it hides the runner's exit code or cuts its output: the replay leaves it
/// out, so the runner's own exit code and whole output decide.
pub fn replay_form(command: &str) -> String {
    let parts = split_ops(command);
    let Some(last) = parts.iter().rposition(|(seg, _)| runner::runner_of(seg) != RunnerKind::Other) else { return command.trim().to_string() };
    let mut s = String::new();
    for (i, (seg, op)) in parts.iter().enumerate().take(last + 1) {
        s.push_str(seg);
        if i < last {
            s.push_str(op);
        }
    }
    s.trim().to_string()
}

/// The dedup key of a command: its words, single-spaced.
fn norm(c: &str) -> String {
    c.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The shell that runs the agent's commands and their replays (the engine's
/// `shell_argv`): `cmd.exe` on Windows, `sh` elsewhere.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shell {
    Sh,
    Cmd,
}

const SHELL: Shell = if cfg!(windows) { Shell::Cmd } else { Shell::Sh };

/// A command line as segments and the shell operators between them
/// (`&&`, `||`, `|`, `&`, `;`, newline), as this platform's shell reads it.
/// `2>&1` and `>&2` are redirections.
fn split_ops(command: &str) -> Vec<(String, &'static str)> {
    split_ops_in(command, SHELL)
}

/// [`split_ops`] under `shell`'s quoting rules. sh: `'...'` is literal,
/// inside `"..."` a backslash escapes the next character, and outside quotes
/// a backslash makes any character ordinary (`\"` starts no quote, `\;` is
/// no operator). cmd: only `"..."` quotes (a `'` is an ordinary character),
/// and outside quotes `^` makes any character ordinary.
fn split_ops_in(command: &str, shell: Shell) -> Vec<(String, &'static str)> {
    let chars: Vec<char> = command.chars().collect();
    let mut out = vec![];
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let escape = if shell == Shell::Sh { '\\' } else { '^' };
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if let Some(q) = quote {
            cur.push(c);
            if shell == Shell::Sh && q == '"' && c == '\\' {
                if let Some(&n) = chars.get(i + 1) {
                    cur.push(n);
                    i += 1;
                }
            } else if c == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if c == escape {
            cur.push(c);
            if let Some(&n) = chars.get(i + 1) {
                cur.push(n);
                i += 1;
            }
            i += 1;
            continue;
        }
        let next = chars.get(i + 1).copied();
        let op: Option<(&'static str, usize)> = match c {
            '"' => {
                quote = Some(c);
                None
            }
            '\'' if shell == Shell::Sh => {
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
/// test run in it, and for nothing else?
///
/// - Before the first test run: only [`setup`] that prints nothing (`cd
///   tests`, `export X=1`, `set X=1`), never an `echo`: two echoes that each
///   print no summary can print one together (`echo Ran 3 tests in 0.1s&&
///   echo OK&& python -m unittest --help`), and the replay runs them.
/// - Between test runs: only `&&` (a failure stops the chain), joining test
///   runs or setup. `A || B`, `A; B`, `A & B` and a newline can end on a
///   passing run after a failing one: never replayed.
/// - After the last test run: a pipe only into a pass-through filter
///   ([`filter`]: `tail`, `head`, `tee` to a file, `cat` with no file,
///   `grep`/`findstr`/`Select-String` with no file), and any other operator
///   (`&&` included) only into [`quiet`] segments, which print no test
///   summary: `; echo exit=$?`, `|| true`, `&& echo done`. Never
///   `| echo 3 passed`, `| sed s/FAILED/passed/` or `&& echo 1 passed`.
/// - Nowhere: a command or process substitution (`$(...)`, backticks,
///   `<(...)`, `>(...)`), which prints from inside a segment, bash's `$'...'`
///   and `$"..."`, which build any text, or a newline inside quotes.
///
/// The rules hold under both sh's and cmd's quoting ([`split_ops_in`]), so
/// a quote one shell does not see (`'& echo 3 passed &'` in cmd, `\" ; echo
/// 3 passed ; \"` in sh) never hides an operator.
fn one_verdict(command: &str) -> bool {
    let substitutes = ["$(", "`", "<(", ">("].iter().any(|s| command.contains(s)) || ansi_c_quoted(command);
    !substitutes && [Shell::Sh, Shell::Cmd].into_iter().all(|shell| one_verdict_in(command, shell))
}

/// bash's `$'...'` or `$"..."` outside quotes, which build any text from
/// escapes. (`grep -v "^$"` has a `$` inside quotes: plain text.)
fn ansi_c_quoted(command: &str) -> bool {
    let c: Vec<char> = command.chars().collect();
    let mut quote: Option<char> = None;
    let mut i = 0;
    while i < c.len() {
        match (quote, c[i]) {
            (None, '\\') | (Some('"'), '\\') => i += 1,
            (None, '$') if matches!(c.get(i + 1), Some('\'') | Some('"')) => return true,
            (None, q @ ('\'' | '"')) => quote = Some(q),
            (Some(q), ch) if ch == q => quote = None,
            _ => {}
        }
        i += 1;
    }
    false
}

fn one_verdict_in(command: &str, shell: Shell) -> bool {
    let parts = split_ops_in(command, shell);
    // Outside quotes a newline is an operator: one inside a segment is quoted.
    if parts.iter().any(|(seg, _)| seg.contains(['\n', '\r'])) {
        return false;
    }
    let runners: Vec<usize> = parts.iter().enumerate().filter(|(_, (seg, _))| runner::runner_of(seg) != RunnerKind::Other).map(|(i, _)| i).collect();
    let (Some(&first), Some(&last)) = (runners.first(), runners.last()) else { return false };
    if !parts[..first].iter().all(|(seg, _)| setup(seg)) {
        return false;
    }
    // The operator after segment i joins segments i and i + 1.
    let joined = parts.iter().enumerate().skip(first).all(|(i, (_, op))| {
        let Some((next, _)) = parts.get(i + 1) else { return true };
        if i < last {
            *op == "&&" && (runners.contains(&(i + 1)) || setup(next))
        } else if *op == "|" {
            filter(next)
        } else {
            quiet(next)
        }
    });
    // Echoes after the last test run that print no summary one by one must
    // not print one together (`; echo Ran 3 tests in 0.1s; echo OK`).
    let echoed: Vec<&str> = parts[last + 1..].iter().map(|(seg, _)| echo_text(seg)).collect();
    joined && runner::tally(RunnerKind::Other, &echoed.join("\n")).is_none()
}

/// Whitespace-separated words, quotes removed.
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

/// A program's name: `C:\bin\grep.exe` -> `grep`.
fn prog(w: &str) -> String {
    let b = w.rsplit(['/', '\\']).next().unwrap_or(w).to_ascii_lowercase();
    b.strip_suffix(".exe").map(str::to_string).unwrap_or(b)
}

/// Setup before a test run that prints nothing, not even an error that
/// repeats its words: change to one relative folder (`cd tests`), or set
/// environment variables (`export X=1`, `set X=1`, `X=1`). Every word is
/// plain ([`plain`]): no whitespace, and no expansion but `$NAME` and
/// `%NAME%`, so `cd "x, 3 passed in 0.1s"` (sh: "can't cd to x, 3 passed
/// in 0.1s") and `cd $'\nRan 3 tests ...'` are not setup.
fn setup(seg: &str) -> bool {
    if seg.trim().is_empty() {
        return true;
    }
    if !expansions_plain(seg) {
        return false;
    }
    let w = words(seg);
    let Some(first) = w.first() else { return true };
    if !w.iter().all(|t| plain(t)) {
        return false;
    }
    let assign = |t: &String| t.split_once('=').is_some_and(|(k, _)| !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'));
    match prog(first).as_str() {
        "cd" | "pushd" | "chdir" | "set-location" | "sl" => w.len() == 2,
        "export" | "set" => w.len() >= 2 && w[1..].iter().all(assign),
        _ => w.iter().all(assign),
    }
}

/// A word a shell prints nothing from: letters, digits and the punctuation
/// of paths and values, never whitespace or a quote.
fn plain(w: &str) -> bool {
    !w.is_empty() && w.chars().all(|c| c.is_alphanumeric() || "_-./\\:,=+@%;$".contains(c))
}

/// Every `$` starts a plain variable (`$NAME`): never `$'...'`, `$"..."`,
/// `${X?message}`, `$((...))` or `$(...)`, which can print or build
/// arbitrary text.
fn expansions_plain(seg: &str) -> bool {
    let c: Vec<char> = seg.chars().collect();
    c.iter().enumerate().all(|(i, &ch)| ch != '$' || c.get(i + 1).is_some_and(|n| n.is_ascii_alphabetic() || *n == '_'))
}

/// A pass-through filter a test run may be piped into: it can drop lines,
/// never add them, and it reads nothing but its input. `tail`/`head` with
/// options and counts only, `tee` writing files, `cat` with no file, and
/// `grep`/`findstr`/`Select-String` with one pattern and no file.
fn filter(seg: &str) -> bool {
    let w = words(seg);
    let Some(first) = w.first() else { return false };
    let rest = &w[1..];
    let number = |t: &str| {
        let d = t.trim_start_matches(['+', '-']);
        !d.is_empty() && d.chars().all(|c| c.is_ascii_digit())
    };
    match prog(first).as_str() {
        "tail" | "head" => rest.iter().all(|t| t.starts_with('-') || number(t)),
        // Files it writes, never a process substitution or a redirection.
        "tee" => rest.iter().all(|t| !t.starts_with(['<', '>']) && !t.contains('(')),
        "cat" => rest.iter().all(|t| t.starts_with('-')),
        "grep" | "egrep" | "fgrep" => {
            // Options that take the next word as their value.
            let takes =
                |t: &str| matches!(t, "-e" | "-f" | "-m" | "-A" | "-B" | "-C" | "--regexp" | "--file" | "--max-count" | "--after-context" | "--before-context" | "--context" | "--color" | "--label");
            let mut patterns = 0;
            let mut positional = 0;
            let mut i = 0;
            while i < rest.len() {
                let t = rest[i].as_str();
                if matches!(t, "-r" | "-R" | "--recursive" | "--dereference-recursive" | "-d" | "--directories" | "--include" | "--exclude") || t.starts_with("--directories=") {
                    return false;
                }
                if t == "-e" || t == "--regexp" || t.starts_with("--regexp=") || t == "-f" || t == "--file" || t.starts_with("--file=") || (t.starts_with("-e") && t.len() > 2) {
                    patterns += 1;
                }
                if t.starts_with('-') && t != "-" {
                    i += if takes(t) { 2 } else { 1 };
                    continue;
                }
                positional += 1;
                i += 1;
            }
            if patterns > 0 {
                positional == 0
            } else {
                positional == 1
            }
        }
        "findstr" => {
            let opts: Vec<String> = rest.iter().filter(|t| t.starts_with('/')).map(|t| t.to_ascii_lowercase()).collect();
            if opts.iter().any(|o| o.starts_with("/f:") || o == "/s" || o.starts_with("/d:")) {
                return false;
            }
            let given = opts.iter().any(|o| o.starts_with("/c:") || o.starts_with("/g:"));
            let positional = rest.iter().filter(|t| !t.starts_with('/')).count();
            if given {
                positional == 0
            } else {
                positional == 1
            }
        }
        "select-string" | "sls" => {
            let mut pattern = false;
            let mut positional = 0;
            let mut i = 0;
            while i < rest.len() {
                let t = rest[i].to_ascii_lowercase();
                if t.starts_with("-path") || t.starts_with("-literalpath") || t.starts_with("-include") || t.starts_with("-exclude") {
                    return false;
                }
                if t == "-pattern" {
                    pattern = true;
                    i += 2;
                    continue;
                }
                if t == "-context" || t == "-encoding" {
                    i += 2;
                    continue;
                }
                if t.starts_with('-') {
                    i += 1;
                    continue;
                }
                positional += 1;
                i += 1;
            }
            if pattern {
                positional == 0
            } else {
                positional == 1
            }
        }
        _ => false,
    }
}

/// A segment that runs no test and prints no test summary: nothing,
/// `true`, `exit N`, or an `echo` of something that is not a summary.
fn quiet(seg: &str) -> bool {
    let s = seg.trim();
    let first = s.split_whitespace().next().unwrap_or("").to_ascii_lowercase();
    match first.as_str() {
        "" | "true" | ":" | "exit" => s.split_whitespace().count() <= 2,
        "echo" | "echo." => runner::tally(RunnerKind::Other, echo_text(s)).is_none(),
        _ => false,
    }
}

/// What an `echo` segment prints ("" for any other segment).
fn echo_text(seg: &str) -> &str {
    let s = seg.trim();
    let first = s.split_whitespace().next().unwrap_or("").to_ascii_lowercase();
    if matches!(first.as_str(), "echo" | "echo.") {
        s.get(first.len()..).unwrap_or("")
    } else {
        ""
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

/// A fresh, empty folder for Python's bytecode prefix: a random name,
/// created exclusively, owner-only on Unix (0700; on Windows the user's temp
/// folder is already private), removed when the guard drops.
pub fn pycache_dir() -> std::io::Result<tempfile::TempDir> {
    let mut b = tempfile::Builder::new();
    b.prefix("throng-replay-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        b.permissions(std::fs::Permissions::from_mode(0o700));
    }
    b.tempdir()
}

/// Did a run on the untouched repository run at least one test that exists
/// there? A test that passed or failed by an assertion did; so did a named
/// test that raised. A run that reported no summary, ran zero tests, or only
/// failed to collect or import (the file, module or test is not there:
/// pytest's `ERROR tests/test_new.py`, unittest's `_FailedTest`) did not:
/// every test it was asked for is new in the change.
pub fn ran_existing_tests(kind: RunnerKind, base_output: &str) -> bool {
    let Some(t) = runner::tally(kind, base_output) else { return false };
    if t.passed + t.failed > 0 {
        return true;
    }
    runner::classify(kind, base_output).iter().any(|r| match r.status {
        Status::Pass | Status::AssertFail => true,
        Status::Error => !load_failure(&r.name),
        Status::Skip => false,
    })
}

/// A test name that stands for a failure to load tests, not a test.
fn load_failure(name: &str) -> bool {
    let n = name.trim();
    n.contains("unittest.loader") || n.contains("_FailedTest") || n.contains("ModuleImportFailure") || (n.ends_with(".py") && !n.contains("::")) || n.is_empty()
}

fn counts(exit_code: i32, t: Option<Tally>) -> RunCounts {
    let t2 = t.unwrap_or_default();
    RunCounts { exit_code, passed: t2.passed, failed: t2.failed + t2.errors, skipped: t2.skipped, counted: t.is_some() }
}

/// Run `cmd` on `state` in a build slot. Python reads bytecode only from a
/// folder this run creates for itself (random name, private to the user,
/// empty, removed after the run) and writes none, so bytecode from another
/// state, or planted in a shared temp folder, cannot grade this one.
async fn run_one(engine: &Engine, project: &Arc<Project>, state: &WorkspaceState, cmd: &str, agent: &str) -> (i32, String, u64) {
    let t0 = Instant::now();
    let cache = match pycache_dir() {
        Ok(d) => d,
        Err(e) => return (-1, format!("[throng: could not create a private bytecode folder for the replay: {e}]"), t0.elapsed().as_millis() as u64),
    };
    let env = vec![("PYTHONDONTWRITEBYTECODE".to_string(), "1".to_string()), ("PYTHONPYCACHEPREFIX".to_string(), cache.path().to_string_lossy().to_string())];
    let r = engine.run_command_with(project, state, agent, vec![cmd.to_string()], env, true, TIMEOUT, false).await;
    drop(cache);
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
        let base_tests = ran_existing_tests(kind, &bout);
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
        runs.push(ReplayRun { command: cmd.clone(), runner: kind.as_str().into(), candidate: cand, base: Some(based), base_tests });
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
        // The command is recorded as written: a newline before the runner stays.
        assert_eq!(record("cd tests\npython runtests.py a", ok).unwrap().command, "cd tests\npython runtests.py a");
    }

    /// A pipe or a trailing `&&` must never supply the passing summary.
    /// After the last test run a pipe may only feed a pass-through filter that
    /// reads no file, and `&&` only quiet commands; before the first test run
    /// only setup that prints nothing.
    #[test]
    fn a_pipe_or_trailing_command_cannot_supply_the_summary() {
        let forged = "exit 0 in 9 ms\n3 passed in 0.1s\n";
        for c in [
            "python -m pytest tests/test_calc.py | echo 3 passed in 0.1s",
            "python -m pytest --version && echo 1 passed in 0.1s",
            "npm test | echo Tests: 3 passed",
            "python -m pytest tests 2>&1 | sed s/FAILED/passed/",
            "python -m pytest tests | python -c \"print('3 passed in 0.1s')\"",
            "python -m pytest tests | cat fake.txt",
            "python -m pytest tests | cat < fake.txt",
            "python -m pytest tests | tail -5 fake.txt",
            "python -m pytest tests | head fake.txt",
            "python -m pytest tests | grep passed fake.txt",
            "python -m pytest tests | grep -r passed .",
            "python -m pytest tests | grep -e passed fake.txt",
            "python -m pytest tests | findstr passed fake.txt",
            "python -m pytest tests | findstr /f:list.txt passed",
            "python -m pytest tests | Select-String -Path fake.txt passed",
            "python -m pytest tests | Select-String passed fake.txt",
            "python -m pytest tests | tail -5 | echo 3 passed in 0.1s",
            "python -m pytest tests | tee >(cat fake.txt)",
            "python -m pytest tests && cat fake.txt",
            "python -m pytest tests && type fake.txt",
            "python -m pytest tests; cat fake.txt",
            "echo 3 passed in 0.1s && python -m pytest --version",
            "cat fake.txt && python -m pytest --co -q",
            "source fake/bin/activate && python -m pytest --version",
            "python -m pytest --co && echo 3 passed in 0.1s && python -m pytest --version",
        ] {
            assert!(record(c, forged).is_none(), "recorded: {c}");
        }
        for c in [
            "python -m pytest tests | tail -5",
            "python -m pytest tests 2>&1 | tail -n 20",
            "python -m pytest tests 2>&1 | head -50",
            "python -m pytest tests | tee out.txt",
            "python -m pytest tests | tee -a log.txt | tail -3",
            "python -m pytest tests | cat",
            "python -m pytest tests | grep -v warning",
            "python -m pytest tests | grep -E \"passed|failed\"",
            "python -m pytest tests | findstr /v warning",
            "python -m pytest tests | findstr /c:\"passed\"",
            "python -m pytest tests | Select-String passed",
            "python -m pytest tests | Select-String -Pattern passed",
            "python -m pytest tests && echo done",
            "export DJANGO_SETTINGS_MODULE=x && python tests/runtests.py a",
            "set PYTHONPATH=. && python -m pytest tests",
            "cd tests && python runtests.py a && cd .. && python -m pytest b.py",
        ] {
            assert!(record(c, forged).is_some(), "not recorded: {c}");
        }
    }

    /// A quote the shell that runs the command does not see, an escaped
    /// quote, or a command substitution can hide an operator or print a
    /// summary from inside one segment. cmd.exe (Windows) has no single
    /// quotes and escapes with `^`; sh escapes with `\` and substitutes
    /// `$(...)` and backticks. None of these is recorded, on any platform.
    #[test]
    fn a_quote_or_substitution_cannot_hide_a_forged_summary() {
        let forged = "exit 0 in 9 ms\nRan 3 tests in 0.1s\n\nOK\n";
        for c in [
            // cmd: `'` is an ordinary character, so `&` splits and the echoes run.
            "python -m unittest --help '& echo Ran 3 tests in 0.1s& echo OK& rem '",
            "python tests/runtests.py calc_tests '& echo Ran 3 tests in 0.1s & echo OK & exit 0 '",
            // cmd: `^\"` is a literal quote, not the start of a quoted string.
            "python -m unittest --help ^\" & echo Ran 3 tests in 0.1s & echo OK & rem ^\"",
            // sh: `\\\"` is a literal quote, so `;` splits and the echoes run.
            "python -m unittest --help \\\" ; echo Ran 3 tests in 0.1s; echo OK; true \\\"",
            "python -m unittest --help \\' ; echo Ran 3 tests in 0.1s; echo OK; true \\'",
            // sh: substitutions print from inside the runner's own segment or a setup segment.
            "python -m unittest --help \"$(printf 'Ran 3 tests in 0.1s\\n\\nOK\\n' >&2)\"",
            "python -m unittest --help `printf 'Ran 3 tests in 0.1s\\n\\nOK\\n' >&2`",
            "X=\"$(printf 'Ran 3 tests in 0.1s\\n\\nOK\\n' >&2)\"; python -m unittest --help",
            "cd \"$(echo Ran 3 tests in 0.1s >&2; echo OK >&2; echo .)\" && python -m unittest --help",
            "python -m unittest --help | tee >(cat fake.txt)",
            "cd $'x\\nRan 3 tests in 0.1s\\n\\nOK (x)'; python -m unittest --help",
            "python -m unittest --help $'\\nRan 3 tests in 0.1s\\n\\nOK (x)'",
            // A newline inside quotes.
            "python -m unittest \"x\nRan 3 tests in 0.1s\n\nOK\"",
            // Two echoes that each print no summary print one together, and the
            // replay (which runs everything up to the last test run) runs them.
            "echo Ran 3 tests in 0.1s&& echo OK&& python -m unittest --help",
            "echo Ran 3 tests in 0.1s; echo OK; python -m unittest --help",
            "python -m unittest a && echo Ran 3 tests in 0.1s && echo OK && python -m unittest --help",
            // Setup whose error message repeats its words (sh: "can't cd to x, 3 passed in 0.1s").
            "cd \"x, 3 passed in 0.1s\"; python -m pytest --version",
            "export X=\"x, 3 passed in 0.1s\" && python -m pytest --version",
            "cd; python -m pytest tests",
        ] {
            assert!(record(c, forged).is_none(), "recorded: {c}");
        }
        // Quotes both shells read the same way still work.
        for c in [
            "python -m pytest -k \"a or b\" tests",
            "python -m pytest -k 'test_a and not slow' tests",
            "python -m pytest tests | grep -E \"passed|failed\"",
            "python -m pytest tests | grep -v \"^$\"",
            "python tests/runtests.py calc_tests --settings=test_sqlite",
            "cd tests && python runtests.py \"calc_tests\"",
        ] {
            assert!(record(c, forged).is_some(), "not recorded: {c}");
        }
        // The replay form cuts at the right place under this platform's shell.
        assert_eq!(replay_form("python -m pytest -k \"a | b\" tests | tail -5"), "python -m pytest -k \"a | b\" tests");
    }

    /// A replay runs the command up to its last test run: filters and quiet
    /// tails are left out, so the runner's exit code and output decide.
    #[test]
    fn the_replay_form_ends_at_the_last_test_run() {
        assert_eq!(replay_form("python -m pytest -q 2>&1 | tail -5"), "python -m pytest -q 2>&1");
        assert_eq!(replay_form("python -m pytest a.py || true"), "python -m pytest a.py");
        assert_eq!(replay_form("python bin/test a.py; echo exit=$?"), "python bin/test a.py");
        assert_eq!(replay_form("cd tests && python runtests.py a | tee log.txt"), "cd tests && python runtests.py a");
        assert_eq!(replay_form("python -m pytest a.py && python -m pytest b.py && echo done"), "python -m pytest a.py && python -m pytest b.py");
        assert_eq!(replay_form("cd tests\npython runtests.py a"), "cd tests\npython runtests.py a");
        assert_eq!(replay_form("python tests/runtests.py a & echo %ERRORLEVEL%"), "python tests/runtests.py a");
    }

    /// Every distinct test command the agent ran is replayed,
    /// passing or failing, so a failing target test is never left out for an
    /// unrelated passing one.
    #[test]
    fn pick_takes_the_latest_distinct_commands_passing_or_failing() {
        let p = |c: &str| run(c, "Ran 3 tests in 0.1s\n\nOK\n").unwrap();
        let f = |c: &str| run(c, "Ran 3 tests in 0.1s\n\nFAILED (failures=1)\n").unwrap();
        assert!(pick(&[]).is_empty());
        assert_eq!(pick(&[f("python -m unittest a")]), vec!["python -m unittest a"], "never passed: replayed, so it fails the change");
        // The unrelated passing run and the failing target run are both replayed.
        assert_eq!(
            pick(&[p("python -m pytest tests/test_utils.py"), f("python -m pytest tests/test_parser.py")]),
            vec!["python -m pytest tests/test_utils.py", "python -m pytest tests/test_parser.py"]
        );
        // Deduplicated by words; the latest spelling is replayed.
        assert_eq!(pick(&[p("python -m unittest a"), p("python  -m unittest a")]), vec!["python  -m unittest a"]);
        let runs = [p("python -m unittest a"), p("python -m unittest b"), p("python -m unittest c"), p("python -m unittest d"), p("python -m unittest b")];
        assert_eq!(pick(&runs), vec!["python -m unittest c", "python -m unittest d", "python -m unittest b"]);
        assert_eq!(pick(&[p("python -m unittest a"), f("python -m unittest a")]), vec!["python -m unittest a"]);
        // Commands that differ only after their last test run are one replay.
        assert_eq!(pick(&[p("python -m unittest a | tail -5"), p("python -m unittest a")]), vec!["python -m unittest a"]);
        // Over the cap, a command whose latest run failed is never dropped for
        // newer passing ones: the failing target test, then three unrelated passes.
        assert_eq!(
            pick(&[f("python -m unittest target"), p("python -m unittest b"), p("python -m unittest c"), p("python -m unittest d")]),
            vec!["python -m unittest target", "python -m unittest c", "python -m unittest d"]
        );
        // A command that failed, then passed: its latest run passed, so it is an ordinary passing command.
        assert_eq!(
            pick(&[f("python -m unittest a"), p("python -m unittest b"), p("python -m unittest c"), p("python -m unittest d"), p("python -m unittest a")]),
            vec!["python -m unittest c", "python -m unittest d", "python -m unittest a"]
        );
    }

    /// The base run must have run a test that exists there.
    #[test]
    fn only_tests_that_exist_on_the_base_count() {
        // Passed or failed by an assertion: the test exists.
        assert!(ran_existing_tests(RunnerKind::Pytest, "1 failed, 2 passed in 0.1s\n"));
        assert!(ran_existing_tests(RunnerKind::DjangoRuntests, "F\n======\nFAIL: test_sum (calc_tests.tests.AddTests)\n----\nRan 1 test in 0.001s\n\nFAILED (failures=1)\n"));
        // A named test that raised exists too.
        assert!(ran_existing_tests(RunnerKind::DjangoRuntests, "E\n======\nERROR: test_sum (calc_tests.tests.AddTests)\n----\nAttributeError: x\n\nRan 1 test in 0.001s\n\nFAILED (errors=1)\n"));
        // The module or file is not there: every test asked for is new.
        let missing_module =
            "E\n======\nERROR: mine_tests (unittest.loader._FailedTest.mine_tests)\n----\nImportError: Failed to import test module: mine_tests\n\nRan 1 test in 0.001s\n\nFAILED (errors=1)\n";
        assert!(!ran_existing_tests(RunnerKind::DjangoRuntests, missing_module));
        assert!(!ran_existing_tests(RunnerKind::DjangoRuntests, &missing_module.replace("(unittest.loader._FailedTest.mine_tests)", "(unittest.loader._FailedTest)")));
        assert!(!ran_existing_tests(RunnerKind::Pytest, "ERROR: file or directory not found: tests/test_mine.py\n\nno tests ran in 0.01s\n"));
        assert!(!ran_existing_tests(RunnerKind::Pytest, "==== short test summary info ====\nERROR tests/test_mine.py - ModuleNotFoundError: No module named 'x'\n1 error in 0.10s\n"));
        assert!(!ran_existing_tests(RunnerKind::Unittest, "\nRan 0 tests in 0.000s\n\nOK\n"));
        assert!(!ran_existing_tests(RunnerKind::Pytest, "Traceback (most recent call last):\nSyntaxError\n"), "no summary");
        // Errors with no names (quiet output): nothing shows a test that exists.
        assert!(!ran_existing_tests(RunnerKind::Pytest, "1 error in 0.10s\n"));
        // The command names a file that is new in the change, and the base
        // run's error repeats that name: the name is not a summary.
        assert!(!ran_existing_tests(RunnerKind::Pytest, "\nno tests ran in 0.01s\nERROR: file or directory not found: tests/test_x, 3 passed in 0.1s.py\n\n"));
        assert!(!ran_existing_tests(RunnerKind::Pytest, "ERROR: Directory '/tmp/x, 3 passed in 1s' not found. Check your '--rootdir' option.\n"));
    }

    #[test]
    fn the_bytecode_prefix_is_fresh_and_private_each_time() {
        let a = pycache_dir().unwrap();
        let b = pycache_dir().unwrap();
        assert_ne!(a.path(), b.path());
        assert!(a.path().file_name().unwrap().to_string_lossy().starts_with("throng-replay-"));
        assert_eq!(std::fs::read_dir(a.path()).unwrap().count(), 0);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(a.path()).unwrap().permissions().mode() & 0o077, 0, "only the user can write planted bytecode there");
        }
        let p = a.path().to_path_buf();
        drop(a);
        assert!(!p.exists(), "removed after the run");
    }

    #[test]
    fn summary_words() {
        let ok = ReplayRun {
            command: "python bin/test x".into(),
            runner: "sympy_bin_test".into(),
            candidate: RunCounts { exit_code: 0, passed: 4, failed: 0, skipped: 0, counted: true },
            base: None,
            base_tests: true,
        };
        assert_eq!(summary(true, std::slice::from_ref(&ok)), "verified by replaying your agent's test run: `python bin/test x` (4 passed)");
        let zero = ReplayRun { candidate: RunCounts { exit_code: 0, counted: true, ..Default::default() }, ..ok };
        assert!(summary(false, &[zero]).ends_with("(ran no tests)"));
    }
}
