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
//!
//! The agent chose the command, so it never chooses what grades it: a Python
//! test run is replayed under the interpreter the proof gate would pick
//! ([`interpreted`]: the repository's own virtual environment, else the
//! system Python), never a planted `/tmp/p/python`; a command that sets a
//! variable that can swap the interpreter or load code from outside the
//! change (`PATH`, `PYTHONPATH`, `PYTEST_ADDOPTS`, `HOME`, ...:
//! [`env_reason`]) is recorded with that reason and never replayed; nor is a
//! Python test run that names a runner script or test path outside the
//! repository (`python /tmp/p/runtests.py`), or that runs Python with `-O`,
//! `-E` or `-I` ([`interpreted`]).

use super::verdict::{ReplayRun, RunCounts};
use crate::runner::{self, RunnerKind, Status, Tally};
use std::path::Path;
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
    /// Why this run is never replayed and never counts as evidence
    /// ([`env_reason`]): "it sets PYTHONPATH, ...". None: replayable.
    pub refused: Option<String>,
}

impl AgentRun {
    /// Exited 0, and its runner reported at least one test and no failure.
    /// A refused run never passes.
    pub fn passed(&self) -> bool {
        self.refused.is_none() && self.exit_code == 0 && self.tally.is_some_and(|t| t.green())
    }
}

/// The `run` tool's result (`exit N in M ms` then the output) as a record,
/// when the command starts a test runner and it exited. The command is kept
/// as the agent wrote it (only trimmed); a replay runs it in its
/// [`replay_form`] with its Python interpreter rewritten ([`interpreted`]).
/// A command that sets a denied variable ([`env_reason`]) is recorded with
/// that reason in `refused`, and never replayed.
pub fn record(command: &str, tool_output: &str) -> Option<AgentRun> {
    let command = command.trim().to_string();
    let kind = runner::runner_of(&command);
    if kind == RunnerKind::Other {
        return None;
    }
    let refused = env_reason(&command);
    if refused.is_none() && (leaves_workspace(&command) || !one_verdict(&command)) {
        return None;
    }
    let rest = tool_output.strip_prefix("exit ")?;
    let (code, rest) = rest.split_once(' ')?;
    let exit_code: i32 = code.parse().ok()?;
    if !rest.starts_with("in ") {
        return None;
    }
    let output = rest.split_once('\n').map(|x| x.1).unwrap_or("");
    Some(AgentRun { command, kind, exit_code, tally: runner::tally(kind, output), refused })
}

/// The commands to replay: the most recent run of every distinct test
/// command the agent ran this turn, passing or failing, oldest first, at
/// most [`MAX_COMMANDS`]. A command that never passed is replayed too, so a
/// failing target test is never left out for an unrelated passing one: over
/// the cap, the commands whose latest run failed go first (the latest of
/// them), then the latest passing ones. Each is in its [`replay_form`].
/// Refused runs are never picked.
pub fn pick(runs: &[AgentRun]) -> Vec<String> {
    pick_by(runs, |r| r.refused.is_none().then(|| replay_form(&r.command)))
}

/// [`pick`] with each run in the form `form` gives it (None: never replayed),
/// deduplicated by that form.
fn pick_by(runs: &[AgentRun], mut form: impl FnMut(&AgentRun) -> Option<String>) -> Vec<String> {
    // (position of the latest run, command, that run passed), newest first.
    let mut latest: Vec<(usize, String, bool)> = vec![];
    for (i, r) in runs.iter().enumerate().rev() {
        let Some(cmd) = form(r) else { continue };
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

/// One command as the engine replays it.
#[derive(Clone, Debug, PartialEq)]
pub struct Replay {
    /// The command as the verdict shows it: the agent's [`replay_form`], with
    /// `python` (the system Python) or the repository's venv interpreter in
    /// place of every Python test run's interpreter and wrappers.
    pub shown: String,
    /// What the build slot runs: `shown`, with the system Python's absolute
    /// path for `python` on Unix. On Windows `cmd.exe` cannot take a quoted
    /// path through the engine, so `python` stays a name, and `env` puts the
    /// system Python's folder first on PATH.
    pub run: String,
    /// Variables the run adds. On Windows always
    /// `NoDefaultCurrentDirectoryInExePath=1`, so `cmd.exe` never runs a
    /// `python.bat` the change put in the working folder.
    pub env: Vec<(String, String)>,
}

/// What a hand-back replays: the commands [`pick`] chooses, each
/// [`interpreted`], and a sentence for every test run of the agent's that is
/// never replayed ("the agent's test run `X` was not replayed: it sets
/// PATH, ...").
pub fn plan(runs: &[AgentRun], repo: &Path, base: &WorkspaceState) -> (Vec<Replay>, Vec<String>) {
    let mut refused: Vec<String> = vec![];
    let mut planned: Vec<Replay> = vec![];
    for r in runs {
        if let Some(why) = &r.refused {
            refused.push(not_replayed(&r.command, why));
        }
    }
    let shown = pick_by(runs, |r| {
        if r.refused.is_some() {
            return None;
        }
        match interpreted(&replay_form(&r.command), repo, base) {
            Ok(p) => {
                let s = p.shown.clone();
                planned.push(p);
                Some(s)
            }
            Err(why) => {
                refused.push(not_replayed(&r.command, &why));
                None
            }
        }
    });
    let mut seen = std::collections::HashSet::new();
    refused.retain(|s| seen.insert(s.clone()));
    let commands = shown.iter().filter_map(|s| planned.iter().find(|p| p.shown == *s).cloned()).collect();
    (commands, refused)
}

fn not_replayed(command: &str, why: &str) -> String {
    format!("the agent's test run `{command}` was not replayed: {why}")
}

/// Variables a replayed command may never set: each can swap the interpreter
/// or the program a name runs, or load code the change does not show (a
/// `sitecustomize.py` on PYTHONPATH, a pytest plugin, a preloaded library, a
/// `.pth` file in the user site-packages that `HOME`, `APPDATA` or
/// `USERPROFILE` choose, or one `PYTHONPLATLIBDIR` reaches with `..`), skip
/// `assert` statements (`PYTHONOPTIMIZE`), or undo the replay's own guards:
/// its private bytecode folder (`PYTHONPYCACHEPREFIX`) and, on Windows,
/// `NoDefaultCurrentDirectoryInExePath`, which keeps `cmd.exe` from running a
/// `python.bat` the change put in the working folder. `DYLD_*` (any) too.
/// Other variables (`DJANGO_SETTINGS_MODULE`, `PYTHONHASHSEED`) are fine.
pub const DENIED_ENV: &[&str] = &[
    "PATH",
    "PATHEXT",
    "PYTHONPATH",
    "PYTHONHOME",
    "PYTHONSTARTUP",
    "PYTHONUSERBASE",
    "PYTHONSAFEPATH",
    "PYTHONEXECUTABLE",
    "PYTEST_ADDOPTS",
    "PYTEST_PLUGINS",
    "PYTEST_DISABLE_PLUGIN_AUTOLOAD",
    "LD_PRELOAD",
    "LD_LIBRARY_PATH",
    "NODE_OPTIONS",
    "NODE_PATH",
    "COMSPEC",
    "RUBYOPT",
    "PERL5OPT",
    "VIRTUAL_ENV",
    "CONDA_PREFIX",
    "PYTHONPLATLIBDIR",
    "PYTHONOPTIMIZE",
    "PYTHONPYCACHEPREFIX",
    "NoDefaultCurrentDirectoryInExePath",
    "HOME",
    "APPDATA",
    "USERPROFILE",
];

/// A denied variable ([`DENIED_ENV`], `DYLD_*`), in any case: Windows
/// variable names are case-insensitive.
fn denied_var(name: &str) -> bool {
    name.to_ascii_uppercase().starts_with("DYLD_") || DENIED_ENV.iter().any(|d| d.eq_ignore_ascii_case(name))
}

/// Why a test command is never replayable because of a variable it sets:
/// "it sets PYTHONPATH, ...". Every segment counts, under both sh's and
/// cmd's quoting ([`split_ops_in`]), in every form that sets one: `export
/// NAME=...` (and `declare`, `typeset`, `readonly`, `local`), cmd's `set
/// NAME=...`, `setx NAME ...`, PowerShell's `$env:NAME = ...`, a `NAME=...`
/// prefix, and `env NAME=...` (also inside `env -S '...'` and
/// `--split-string=...`, and after `timeout`, `uv run` and the other wrappers
/// the runner detection skips).
pub fn env_reason(command: &str) -> Option<String> {
    for shell in [Shell::Sh, Shell::Cmd] {
        for (seg, _) in split_ops_in(command, shell) {
            if let Some(name) = set_vars(&seg, shell).into_iter().find(|n| denied_var(n)) {
                let what = if name.eq_ignore_ascii_case("PYTHONOPTIMIZE") {
                    "skips assert statements, so tests pass whatever the code does"
                } else {
                    "can swap the interpreter or load code from outside the change"
                };
                return Some(format!("it sets {name}, which {what}"));
            }
        }
    }
    None
}

/// `NAME=value`: a variable assignment.
fn assignment(t: &str) -> bool {
    t.split_once('=').is_some_and(|(k, _)| !k.is_empty() && !k.starts_with(|c: char| c.is_ascii_digit()) && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
}

/// The variables a shell segment sets before (or instead of) the program it
/// runs.
fn set_vars(seg: &str, shell: Shell) -> Vec<String> {
    let w: Vec<String> = spans(seg, shell).into_iter().map(|s| s.0).collect();
    let name = |t: &str| t.split('=').next().unwrap_or(t).to_string();
    let mut out = vec![];
    let mut i = 0;
    while let Some(t) = w.get(i) {
        let lower = t.to_ascii_lowercase();
        // PowerShell: `$env:NAME = value`, `${env:NAME} = value`.
        if let Some(rest) = lower.strip_prefix("$env:").or_else(|| lower.strip_prefix("${env:")) {
            out.push(t[t.len() - rest.len()..].chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect());
            break;
        }
        if assignment(t) {
            out.push(name(t));
            i += 1;
            continue;
        }
        match prog_name(t).as_str() {
            "export" | "declare" | "typeset" | "readonly" | "local" => {
                out.extend(w[i + 1..].iter().filter(|a| !a.starts_with(['-', '+'])).map(|a| name(a)));
                break;
            }
            "set" => {
                out.extend(w[i + 1..].iter().filter(|a| !a.starts_with('/') && assignment(a)).map(|a| name(a)));
                break;
            }
            "setx" => {
                out.extend(w[i + 1..].iter().find(|a| !a.starts_with('/')).map(|a| name(a)));
                break;
            }
            _ => match wrapper_len(&w[i..]) {
                0 => break,
                n => {
                    let env = prog_name(t) == "env";
                    for a in &w[i..i + n] {
                        // `env -S 'A=1 B=2'`, `env -SA=1`, `env -iSA=1` and
                        // `env --split-string=A=1` split a string into more
                        // words, assignments included.
                        let split = match a.strip_prefix("--split-string=") {
                            Some(s) if env => s,
                            _ if env && a.starts_with('-') && !a.starts_with("--") => a.find('S').map_or("", |k| &a[k + 1..]),
                            _ => a.as_str(),
                        };
                        out.extend(split.split_whitespace().chain(std::iter::once(a.as_str())).filter(|p| assignment(p)).map(name));
                    }
                    i += n;
                }
            },
        }
    }
    out
}

/// How many words at the start of `w` are a wrapper the runner detection
/// skips ([`crate::runner::runner_of`]), as it skips them: `env` and its
/// options and assignments (`env -i A=1`), `time`, `nice`, `command`,
/// `exec`, `npx`, `timeout 60`, `uv run --with x`, `pnpm exec`. 0: none.
fn wrapper_len(w: &[String]) -> usize {
    let Some(first) = w.first() else { return 0 };
    let next = w.get(1).map(String::as_str);
    let mut n = match prog_name(first).as_str() {
        "env" | "time" | "nice" | "command" | "exec" | "npx" | "pnpx" | "bunx" => {
            let mut n = 1;
            while w.get(n).is_some_and(|t| t.starts_with('-') || assignment(t)) {
                n += 1;
            }
            return n;
        }
        "timeout" => {
            let mut n = 1;
            while w.get(n).is_some_and(|t| t.starts_with(['-', '/']) || t.starts_with(|c: char| c.is_ascii_digit())) {
                n += 1;
            }
            return n;
        }
        "uv" | "poetry" | "pipenv" | "pdm" | "hatch" | "rye" | "conda" if next == Some("run") => 2,
        "pnpm" if next == Some("exec") => return 2,
        _ => return 0,
    };
    // `uv run --with x pytest`: run's options, and the value after one that takes it.
    while let Some(t) = w.get(n) {
        if !t.starts_with('-') {
            break;
        }
        n += 1;
        if matches!(t.as_str(), "--with" | "-n" | "--name" | "-e" | "--env" | "--python" | "-p" | "--project" | "--directory") && n < w.len() {
            n += 1;
        }
    }
    n
}

/// A program's name as the runner detection reads it: `C:\Py\python.EXE` ->
/// `python`, `.venv/bin/pytest.cmd` -> `pytest`.
fn prog_name(w: &str) -> String {
    let b = w.rsplit(['/', '\\']).next().unwrap_or(w).to_ascii_lowercase();
    for ext in [".exe", ".cmd", ".bat", ".ps1"] {
        if let Some(s) = b.strip_suffix(ext) {
            return s.to_string();
        }
    }
    b
}

/// `python`, `python3.12`, `pythonw`, `py`, `pypy3` (a program name).
fn is_python(b: &str) -> bool {
    b == "py" || b == "pythonw" || b.starts_with("pypy") || b.strip_prefix("python").is_some_and(|v| v.chars().all(|c| c.is_ascii_digit() || c == '.'))
}

/// The words of a shell segment, quotes and escapes removed, each with the
/// byte range it spans in `seg` (quotes included), under `shell`'s quoting
/// ([`split_ops_in`]).
fn spans(seg: &str, shell: Shell) -> Vec<(String, usize, usize)> {
    let mut out = vec![];
    let mut cur = String::new();
    let mut start: Option<usize> = None;
    let mut quote: Option<char> = None;
    let escape = if shell == Shell::Sh { '\\' } else { '^' };
    let mut it = seg.char_indices().peekable();
    while let Some((i, c)) = it.next() {
        if let Some(q) = quote {
            if c == q {
                quote = None;
            } else if shell == Shell::Sh && q == '"' && c == '\\' && it.peek().is_some_and(|(_, n)| matches!(n, '$' | '`' | '"' | '\\' | '\n')) {
                cur.push(it.next().map(|x| x.1).unwrap_or(c));
            } else {
                cur.push(c);
            }
            continue;
        }
        if c.is_whitespace() {
            if let Some(s) = start.take() {
                out.push((std::mem::take(&mut cur), s, i));
            }
            continue;
        }
        start.get_or_insert(i);
        if c == escape {
            if let Some((_, n)) = it.next() {
                cur.push(n);
            }
        } else if c == '"' || (c == '\'' && shell == Shell::Sh) {
            quote = Some(c);
        } else {
            cur.push(c);
        }
    }
    if let Some(s) = start {
        out.push((cur, s, seg.len()));
    }
    out
}

/// The replay of `command` (already in its [`replay_form`]): every Python
/// test run (pytest, unittest, Django's `runtests.py`, sympy's `bin/test`,
/// `python -m ...`) runs under [`crate::proof::replay_interpreter`]'s choice,
/// never the agent's own interpreter, which could be one it planted
/// (`/tmp/p/python` printing a passing summary):
/// - the repository's own virtual environment, when the run used an
///   interpreter inside it (`.venv/bin/python`, `cd tests &&
///   ../venv/Scripts/python.exe`) or ran through an environment manager
///   (`uv run`, `poetry run`, ...) and the repository has one;
/// - otherwise the system Python ([`crate::proof::system_python`]: `python`,
///   then `python3`, then `py -3` on throng's own PATH), shown as `python`.
///
/// Wrappers (`env`, `timeout 60`, `uv run`, ...) are dropped, as the proof
/// gate drops them; `NAME=value` assignments, the script, its arguments and
/// labels stay. `pytest` becomes `python -m pytest`, `django-admin` `python
/// -m django`, and a runner script started directly (`./tests/runtests.py`,
/// `bin/test`) `python <script>`. Setup segments and other runners (cargo,
/// npm, go) are unchanged.
///
/// Err (the run is never replayed, and the verdict note says why): the
/// interpreter of a Python test run could not be found; it runs Python with
/// an option that skips assert statements or the replay's own guards
/// ([`python_option_reason`]: `-O`, `-E`, `-I`, `-X pycache_prefix`); or it
/// runs from, or names, a place outside the repository ([`outside`]: `python
/// /tmp/p/runtests.py`, `pytest tests /tmp/p`, `cd $TMPDIR/p && ...`), where a
/// planted runner script or `conftest.py` grades the change as a planted
/// interpreter would.
pub fn interpreted(command: &str, repo: &Path, base: &WorkspaceState) -> Result<Replay, String> {
    let sys = crate::proof::system_python();
    let mut cd: Option<Vec<String>> = Some(vec![]);
    let (mut shown, mut run) = (String::new(), String::new());
    let mut used_system = false;
    for (seg, op) in split_ops(command) {
        if matches!(runner::runner_of(&seg), RunnerKind::Pytest | RunnerKind::Unittest | RunnerKind::DjangoRuntests | RunnerKind::SympyBinTest) {
            let (s, r, system) = rewrite_python(&seg, cd.as_deref(), repo, base, &sys)?;
            shown.push_str(&s);
            run.push_str(&r);
            used_system |= system;
        } else {
            let w = spans(&seg, SHELL);
            if w.len() == 2 && matches!(prog_name(&w[0].0).as_str(), "cd" | "pushd" | "chdir" | "set-location" | "sl") {
                cd = cd.and_then(|c| join_cd(c, &w[1].0));
            }
            shown.push_str(&seg);
            run.push_str(&seg);
        }
        shown.push_str(op);
        run.push_str(op);
    }
    let mut env = vec![];
    if cfg!(windows) {
        env.push(("NoDefaultCurrentDirectoryInExePath".to_string(), "1".to_string()));
        if let Some(dir) = sys.first().map(Path::new).and_then(Path::parent).filter(|d| used_system && d.is_absolute()) {
            let rest = std::env::var_os("PATH").unwrap_or_default();
            if let Ok(p) = std::env::join_paths(std::iter::once(dir.to_path_buf()).chain(std::env::split_paths(&rest))) {
                env.push(("PATH".to_string(), p.to_string_lossy().to_string()));
            }
        }
    }
    Ok(Replay { shown: shown.trim().to_string(), run: run.trim().to_string(), env })
}

/// `cd` to `d` from the folder `cur` (path components under the root). None
/// when it leaves the root, or names a variable that can expand to anywhere
/// (`$TMPDIR/p`, `%TEMP%\p`).
fn join_cd(mut cur: Vec<String>, d: &str) -> Option<Vec<String>> {
    let p = d.replace('\\', "/");
    if p.starts_with('/') || p.starts_with('~') || p.as_bytes().get(1) == Some(&b':') || p.contains(['$', '%']) {
        return None;
    }
    for c in p.split('/') {
        match c {
            "" | "." => {}
            ".." => {
                cur.pop()?;
            }
            c => cur.push(c.to_string()),
        }
    }
    Some(cur)
}

/// One Python test-run segment with its interpreter replaced: (shown, run,
/// the system Python runs it). `cd` is the folder it runs in (None: outside
/// the root). Err: why it is never replayed ([`interpreted`]).
fn rewrite_python(seg: &str, cd: Option<&[String]>, repo: &Path, base: &WorkspaceState, sys: &[String]) -> Result<(String, String, bool), String> {
    let unknown = || "throng could not tell which Python interpreter it runs".to_string();
    let toks = spans(seg, SHELL);
    let words: Vec<String> = toks.iter().map(|t| t.0.clone()).collect();
    let raw = |k: usize| &seg[toks[k].1..toks[k].2];
    // Assignments stay (as written); wrappers go.
    let mut kept: Vec<&str> = vec![];
    let mut wrappers: Vec<String> = vec![];
    let mut i = 0;
    loop {
        let w = words.get(i).ok_or_else(unknown)?;
        if assignment(w) {
            kept.push(raw(i));
            i += 1;
            continue;
        }
        match wrapper_len(&words[i..]) {
            0 => break,
            n => {
                for (k, word) in words.iter().enumerate().skip(i).take(n) {
                    if assignment(word) {
                        kept.push(raw(k));
                    } else {
                        wrappers.push(word.clone());
                    }
                }
                i += n;
            }
        }
    }
    let w = &words[i];
    let b = prog_name(w);
    // An entry point that runs a module: `pytest` is `python -m pytest`,
    // `django-admin` is `python -m django`.
    let module = match b.as_str() {
        "pytest" | "py.test" | "pytest-script.py" => Some("pytest"),
        "django-admin" | "django-admin.py" => Some("django"),
        _ => None,
    };
    // (the interpreter as the agent ran it, it is the agent's own word, what
    // follows the interpreter, the first word after it)
    let (exe, own, rest, args) = if is_python(&b) {
        let mut next = i + 1;
        // The Windows launcher's version (`py -3.12`) belongs to the interpreter.
        if b == "py" && words.get(i + 1).is_some_and(|v| v.starts_with("-V:") || (v.starts_with('-') && v[1..].starts_with(|c: char| c.is_ascii_digit()))) {
            next = i + 2;
        }
        (w.clone(), true, seg[toks[next - 1].2..].to_string(), next)
    } else if let Some(m) = module {
        // `.venv/bin/pytest` is the venv's: its python runs `-m pytest`.
        let exe = match w.rfind(['/', '\\']) {
            Some(k) => format!("{}{}", &w[..=k], if w.to_ascii_lowercase().ends_with(".exe") { "python.exe" } else { "python" }),
            None => "python".to_string(),
        };
        (exe, false, format!(" -m {m}{}", &seg[toks[i].2..]), i + 1)
    } else {
        // A runner script started directly: `./tests/runtests.py`, `bin/test`.
        ("python".to_string(), false, format!(" {}", &seg[toks[i].1..]), i)
    };
    let cd = cd.ok_or_else(|| "it runs its tests from a folder outside the repository".to_string())?;
    if let Some(why) = python_option_reason(&words[args..]).filter(|_| own) {
        return Err(why);
    }
    if let Some(p) = words[args..].iter().find(|w| outside(w, cd)) {
        return Err(format!("it names `{p}`, outside the repository, where a planted runner script or conftest.py could grade the change"));
    }
    let mut python = wrappers;
    python.push(exe.clone());
    let dir = cd.join("/");
    let pick = crate::proof::replay_interpreter(&python, Some(dir.as_str()), repo, base);
    let (shown_i, run_i, system) = if pick == sys {
        let run = if cfg!(windows) {
            // A name `cmd.exe` finds in the folder put first on PATH ([`interpreted`]).
            let stem = sys.first().and_then(|p| Path::new(p).file_stem()).map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "python".into());
            std::iter::once(stem).chain(sys.iter().skip(1).cloned()).collect::<Vec<_>>().join(" ")
        } else {
            sys.iter().map(|a| sh_quote(a)).collect::<Vec<_>>().join(" ")
        };
        ("python".to_string(), run, true)
    } else {
        let venv = pick.first().ok_or_else(unknown)?.clone();
        // The agent's own word when it names that venv's interpreter; else the
        // venv's path, relative to the folder the segment runs in.
        let text = if own && crate::proof::replay_interpreter(std::slice::from_ref(&exe), Some(dir.as_str()), repo, base) == pick {
            raw(i).to_string()
        } else {
            let abs = venv.starts_with('/') || venv.as_bytes().get(1) == Some(&b':');
            let p = if abs { venv } else { format!("{}{venv}", "../".repeat(cd.len())) };
            let p = if cfg!(windows) { p.replace('/', "\\") } else { p };
            if p.contains(char::is_whitespace) {
                format!("\"{p}\"")
            } else {
                p
            }
        };
        (text.clone(), text, false)
    };
    let lead = &seg[..toks[0].1];
    let pre: String = kept.iter().map(|k| format!("{k} ")).collect();
    Ok((format!("{lead}{pre}{shown_i}{rest}"), format!("{lead}{pre}{run_i}{rest}"), system))
}

/// Why a Python test run's interpreter options (the words after the
/// interpreter, up to its script or `-m`) keep it from being replayed: `-O`
/// skips assert statements, so tests pass whatever the code does; `-E` and
/// `-I` ignore the replay's PYTHONPATH and its private bytecode folder; `-X
/// pycache_prefix` reads bytecode from a folder of the agent's choosing.
/// Others (`-u`, `-B`, `-W error`, `-X dev`) are fine.
fn python_option_reason(args: &[String]) -> Option<String> {
    let mut k = 0;
    while let Some(a) = args.get(k) {
        if a == "-" || !a.starts_with('-') {
            return None;
        }
        if a.starts_with("--") {
            k += 1;
            continue;
        }
        // Short options, alone or combined (`-OO`, `-bE`), up to `-m`/`-c` or
        // one that takes a value (`-W error`, `-Xdev`).
        for (j, c) in a.char_indices().skip(1) {
            match c {
                'm' | 'c' => return None,
                'O' => return Some(format!("it runs Python with `{a}`, which skips assert statements, so tests pass whatever the code does")),
                'E' | 'I' => return Some(format!("it runs Python with `{a}`, which ignores the replay's PYTHONPATH and private bytecode folder")),
                'W' | 'X' => {
                    let v = match &a[j + 1..] {
                        "" => {
                            k += 1;
                            args.get(k).map_or("", String::as_str)
                        }
                        v => v,
                    };
                    if c == 'X' && v.starts_with("pycache_prefix") {
                        return Some(format!("it runs Python with `-X {v}`, which reads bytecode from outside the change"));
                    }
                    break;
                }
                _ => {}
            }
        }
        k += 1;
    }
    None
}

/// A word of a Python test run that points outside the repository, where
/// the change cannot be seen: an absolute path (`/tmp/p/runtests.py`,
/// `C:\p`, `\\host\share`, `~/p`), a variable that can expand to anywhere
/// (`$TMPDIR/p`, `%TEMP%\p`), or a relative path whose `..` leaves the root
/// from the folder `cd` the run is in. Option values count:
/// `--rootdir=/tmp/p`, `-c/tmp/p/pytest.ini`, pytest's `@/tmp/p/args.txt`.
/// `/dev/null` is fine.
fn outside(word: &str, cd: &[String]) -> bool {
    let mut parts = vec![word];
    parts.extend(word.split_once('=').map(|(_, v)| v));
    parts.extend(word.strip_prefix('@'));
    if word.starts_with('-') && !word.starts_with("--") {
        parts.extend(word.get(2..));
    }
    parts.into_iter().any(|p| {
        let s = p.replace('\\', "/");
        let b = s.as_bytes();
        let var = s.char_indices().any(|(k, c)| matches!(c, '$' | '%') && s[k + 1..].starts_with(|n: char| n.is_ascii_alphabetic() || n == '_' || n == '{'));
        let drive = b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b.len() == 2 || b[2] == b'/');
        let path = var || drive || s == ".." || s.contains('/') || s.starts_with('~');
        path && s != "/dev/null" && join_cd(cd.to_vec(), &s).is_none()
    })
}

/// `s` as one sh word.
fn sh_quote(s: &str) -> String {
    if !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "/._-+:@%,=".contains(c)) {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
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

/// Run `cmd` ([`Replay::run`] with its [`Replay::env`]) on `state` in a
/// build slot. Python reads bytecode only from a
/// folder this run creates for itself (random name, private to the user,
/// empty, removed after the run) and writes none, so bytecode from another
/// state, or planted in a shared temp folder, cannot grade this one.
async fn run_one(engine: &Engine, project: &Arc<Project>, state: &WorkspaceState, cmd: &Replay, agent: &str) -> (i32, String, u64) {
    let t0 = Instant::now();
    let cache = match pycache_dir() {
        Ok(d) => d,
        Err(e) => return (-1, format!("[throng: could not create a private bytecode folder for the replay: {e}]"), t0.elapsed().as_millis() as u64),
    };
    let mut env = vec![("PYTHONDONTWRITEBYTECODE".to_string(), "1".to_string()), ("PYTHONPYCACHEPREFIX".to_string(), cache.path().to_string_lossy().to_string())];
    env.extend(cmd.env.iter().cloned());
    let r = engine.run_command_with(project, state, agent, vec![cmd.run.clone()], env, true, TIMEOUT, false).await;
    drop(cache);
    let ms = t0.elapsed().as_millis() as u64;
    match r {
        // The engine's output already ends with "[throng: timed out after N s]".
        Ok(o) if o.timed_out => (-2, o.output, ms),
        Ok(o) => (o.exit_code, o.output, ms),
        Err(e) => (-1, format!("{e:#}"), ms),
    }
}

/// Replay `commands` ([`plan`]) on `candidate` (the verdict) and on the
/// untouched repository (the record). The result reads like an engine check
/// of profile `test`, one unit per command, named as shown.
pub async fn replay(engine: &Engine, project: &Arc<Project>, candidate: &WorkspaceState, commands: &[Replay], agent: &str) -> (CheckResult, Vec<ReplayRun>) {
    let base = WorkspaceState::new(project.base.clone());
    let t0 = Instant::now();
    let mut units = vec![];
    let mut runs = vec![];
    for replay in commands {
        let cmd = &replay.shown;
        let kind = runner::runner_of(cmd);
        // The change and the untouched repository run side by side, in two slots.
        let ((code, out, ms), (bcode, bout, _)) = tokio::join!(run_one(engine, project, candidate, replay, agent), run_one(engine, project, &base, replay, agent));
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
            "set DJANGO_SETTINGS_MODULE=x && python -m pytest tests",
            "cd tests && python runtests.py a && cd .. && python -m pytest b.py",
        ] {
            assert!(record(c, forged).is_some_and(|r| r.refused.is_none()), "not recorded: {c}");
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

    fn state(files: &[(&str, &str)]) -> (tempfile::TempDir, WorkspaceState) {
        let dir = tempfile::tempdir().unwrap();
        for (p, b) in files {
            let f = dir.path().join(p);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, b).unwrap();
        }
        let base = WorkspaceState::new(throng_engine::tree::BaseTree::index(dir.path(), &throng_engine::tree::HashMemo::default()).unwrap());
        (dir, base)
    }

    /// (b) A command that sets a variable that can swap the interpreter or
    /// load code from outside the change is recorded with the reason, never
    /// passes and is never picked, in every form that sets one: sh `export`
    /// and `NAME=value` prefixes, cmd `set` and `setx`, PowerShell `$env:`,
    /// and the `env` wrapper (also behind other wrappers).
    #[test]
    fn a_command_that_sets_a_denied_variable_is_never_replayed() {
        let ok = "exit 0 in 9 ms\nRan 3 tests in 0.1s\n\nOK\n";
        for (c, var) in [
            ("export PATH=/tmp/fake:$PATH && python -m pytest", "PATH"),
            ("PYTHONPATH=/tmp/evil python -m pytest", "PYTHONPATH"),
            ("set PYTEST_ADDOPTS=-p evilplugin&& python -m pytest", "PYTEST_ADDOPTS"),
            ("set \"PATH=C:\\fake\"&& python tests/runtests.py a", "PATH"),
            ("set path=C:\\fake&& python tests/runtests.py a", "path"),
            ("setx PYTHONPATH C:\\evil & python -m pytest", "PYTHONPATH"),
            ("$env:PYTHONPATH=\"C:/evil\"; python -m pytest", "PYTHONPATH"),
            ("$env:PATH = \"C:/fake\"; python -m pytest", "PATH"),
            ("${env:PYTEST_PLUGINS} = \"evil\"; python -m pytest", "PYTEST_PLUGINS"),
            ("env PYTHONPATH=/tmp/evil python -m pytest", "PYTHONPATH"),
            ("env -i LD_PRELOAD=/tmp/x.so python -m pytest", "LD_PRELOAD"),
            ("timeout 60 env PYTHONSTARTUP=/tmp/s.py python -m unittest", "PYTHONSTARTUP"),
            ("uv run --with x PYTEST_PLUGINS=evil pytest", "PYTEST_PLUGINS"),
            ("export DYLD_INSERT_LIBRARIES=/tmp/x.dylib && python -m pytest", "DYLD_INSERT_LIBRARIES"),
            ("declare -x PYTHONHOME=/tmp/py && python -m pytest", "PYTHONHOME"),
            ("cd tests && PYTHONPATH=.. python runtests.py a", "PYTHONPATH"),
            ("python -m pytest a && VIRTUAL_ENV=/tmp/v python -m pytest b", "VIRTUAL_ENV"),
            ("export NODE_OPTIONS=--require=/tmp/x.js && npm test", "NODE_OPTIONS"),
            ("set COMSPEC=C:\\fake\\cmd.exe&& python -m pytest", "COMSPEC"),
            // The replay's own guards: clearing the Windows one lets `cmd.exe`
            // run a `python.bat` the change added; a bytecode folder of the
            // agent's choosing serves planted bytecode.
            ("set NoDefaultCurrentDirectoryInExePath=&& python tests/runtests.py a", "NoDefaultCurrentDirectoryInExePath"),
            ("PYTHONPYCACHEPREFIX=/tmp/planted python -m pytest", "PYTHONPYCACHEPREFIX"),
            ("set PYTHONPYCACHEPREFIX=C:\\planted&& python -m pytest", "PYTHONPYCACHEPREFIX"),
            // The user site-packages, whose `.pth` files run at startup.
            ("HOME=/tmp/planted python -m pytest", "HOME"),
            ("set APPDATA=C:\\planted&& python tests/runtests.py a", "APPDATA"),
            ("set USERPROFILE=C:\\planted&& python -m pytest", "USERPROFILE"),
            ("PYTHONPLATLIBDIR=../../tmp/p python -m pytest", "PYTHONPLATLIBDIR"),
            ("PYTHONOPTIMIZE=1 python -m pytest", "PYTHONOPTIMIZE"),
            // env's split strings carry assignments too.
            ("env -SNODE_OPTIONS=--require=/tmp/x.js npm test", "NODE_OPTIONS"),
            ("env -iSLD_PRELOAD=/tmp/x.so cargo test", "LD_PRELOAD"),
            ("env --split-string=LD_PRELOAD=/tmp/x.so cargo test", "LD_PRELOAD"),
            ("env -S 'A=1 NODE_OPTIONS=--require=/tmp/x.js' npm test", "NODE_OPTIONS"),
            ("env -SPYTHONPATH=/tmp/evil python -m pytest", "PYTHONPATH"),
        ] {
            let r = record(c, ok).unwrap_or_else(|| panic!("not recorded with a reason: {c}"));
            let why = r.refused.clone().unwrap_or_else(|| panic!("replayable: {c}"));
            assert!(why.contains(&format!("sets {var}")), "{c}: {why}");
            assert!(!r.passed(), "{c}: a refused run never passes");
            assert!(pick(std::slice::from_ref(&r)).is_empty(), "{c} was picked");
        }
        // Other variables stay allowed (e): the run is replayed.
        for c in [
            "DJANGO_SETTINGS_MODULE=x python tests/runtests.py label",
            "export DJANGO_SETTINGS_MODULE=x && python tests/runtests.py a",
            "set DJANGO_SETTINGS_MODULE=test_sqlite && python -m pytest tests",
            "env DJANGO_SETTINGS_MODULE=x python -m pytest",
            "python -m pytest -k PATH tests",
            "PYTHONHASHSEED=0 PYTHONUNBUFFERED=1 python -m pytest tests",
            "set PYTHONIOENCODING=utf-8&& python -m pytest tests",
            "env -S 'DJANGO_SETTINGS_MODULE=x' python -m pytest",
        ] {
            let r = record(c, ok).unwrap_or_else(|| panic!("not recorded: {c}"));
            assert_eq!(r.refused, None, "{c}");
            assert!(r.passed(), "{c}");
            assert_eq!(pick(std::slice::from_ref(&r)), vec![c.to_string()], "{c}");
        }
    }

    /// (a) The interpreter of a Python test run is never the agent's own: a
    /// planted `/tmp/p/python`, wrappers and outside interpreters become the
    /// system Python (shown as `python`); the script, arguments, labels and
    /// `NAME=value` assignments stay. Other runners are unchanged.
    #[test]
    fn a_planted_interpreter_is_replaced_by_the_system_python() {
        let (d, base) = state(&[("tests/runtests.py", "x"), ("bin/test", "x"), ("calc.py", "x")]);
        let repo = d.path();
        let sys = crate::proof::system_python();
        for (c, shown) in [
            ("/tmp/p/python tests/runtests.py calc_tests", "python tests/runtests.py calc_tests"),
            ("C:/Users/x/AppData/Local/Temp/p/python.exe tests/runtests.py app", "python tests/runtests.py app"),
            ("/tmp/p/python.bat tests/runtests.py app", "python tests/runtests.py app"),
            ("python3 tests/runtests.py app --parallel 1", "python tests/runtests.py app --parallel 1"),
            ("env DJANGO_SETTINGS_MODULE=x /tmp/p/python tests/runtests.py app", "DJANGO_SETTINGS_MODULE=x python tests/runtests.py app"),
            ("DJANGO_SETTINGS_MODULE=x python tests/runtests.py label", "DJANGO_SETTINGS_MODULE=x python tests/runtests.py label"),
            ("timeout 60 /tmp/p/python -m pytest -q tests", "python -m pytest -q tests"),
            ("/tmp/p/pytest -q tests", "python -m pytest -q tests"),
            ("pytest tests/test_calc.py::test_sum", "python -m pytest tests/test_calc.py::test_sum"),
            ("uv run pytest -q", "python -m pytest -q"),
            ("py -3.12 -m unittest discover -s tests", "python -m unittest discover -s tests"),
            ("/tmp/p/python bin/test sympy/core", "python bin/test sympy/core"),
            ("bin/test sympy/core", "python bin/test sympy/core"),
            ("./tests/runtests.py app", "python ./tests/runtests.py app"),
            ("cd tests && /tmp/p/python runtests.py app", "cd tests && python runtests.py app"),
            ("cd tests && ../../envs/t/bin/python runtests.py", "cd tests && python runtests.py"),
            ("tmpvenv/bin/python tests/runtests.py app", "python tests/runtests.py app"),
            ("/tmp/p/python -m pytest a.py && /tmp/q/python -m pytest b.py", "python -m pytest a.py && python -m pytest b.py"),
            ("python -m pytest -k \"a or b\" tests", "python -m pytest -k \"a or b\" tests"),
            // `django-admin` is Django's module, never a file in the working folder.
            ("django-admin test --settings=x", "python -m django test --settings=x"),
            ("/tmp/p/django-admin.py test calc", "python -m django test calc"),
            ("python -u -B -W error -X dev -m pytest tests", "python -u -B -W error -X dev -m pytest tests"),
            ("cd tests && python -m pytest ../calc.py < /dev/null", "cd tests && python -m pytest ../calc.py < /dev/null"),
            ("cargo test -p calc", "cargo test -p calc"),
            ("npm test", "npm test"),
            ("go test ./...", "go test ./..."),
        ] {
            let r = interpreted(c, repo, &base).unwrap_or_else(|e| panic!("{c}: {e}"));
            assert_eq!(r.shown, shown, "{c}");
            assert_eq!(interpreted(&r.shown, repo, &base).unwrap(), r, "{c}: the shown form replays the same way");
            assert!(!r.run.contains("/tmp/") && !r.run.contains("Temp/p") && !r.run.contains("envs/t") && !r.run.contains("tmpvenv"), "{c}: {}", r.run);
            if !shown.contains("python") {
                assert_eq!(r.run, shown, "{c}");
                continue;
            }
            // The build slot runs the system Python, never a name the change could shadow.
            if cfg!(windows) {
                let stem = std::path::Path::new(&sys[0]).file_stem().unwrap().to_string_lossy().to_string();
                let interp = std::iter::once(stem).chain(sys[1..].iter().cloned()).collect::<Vec<_>>().join(" ");
                assert_eq!(r.run, shown.replace("python ", &format!("{interp} ")), "{c}");
                assert!(r.env.contains(&("NoDefaultCurrentDirectoryInExePath".to_string(), "1".to_string())), "{c}");
                if let Some(dir) = std::path::Path::new(&sys[0]).parent().filter(|p| p.is_absolute()) {
                    let path = r.env.iter().find(|(k, _)| k == "PATH").map(|(_, v)| v.clone()).unwrap_or_default();
                    assert_eq!(std::env::split_paths(&path).next().as_deref(), Some(dir), "{c}");
                }
            } else {
                let interp = sys.iter().map(|a| sh_quote(a)).collect::<Vec<_>>().join(" ");
                assert_eq!(r.run, shown.replace("python ", &format!("{interp} ")), "{c}");
            }
        }
    }

    /// (d) The repository's own virtual environment is kept: named by the
    /// agent (also from a subfolder), or behind an environment manager.
    #[test]
    fn the_repositorys_own_venv_is_kept() {
        let (d, base) = state(&[("tests/runtests.py", "x"), (".venv/pyvenv.cfg", "home = x\n"), (".venv/bin/python", "x"), (".venv/bin/pytest", "x"), (".venv/Scripts/python.exe", "x")]);
        let repo = d.path();
        for c in [".venv/bin/python -m pytest -q", "cd tests && ../.venv/bin/python runtests.py queries", "DJANGO_SETTINGS_MODULE=x .venv/bin/python tests/runtests.py q"] {
            let r = interpreted(c, repo, &base).unwrap();
            assert_eq!((r.shown.as_str(), r.run.as_str()), (c, c), "{c}");
            assert!(!r.env.iter().any(|(k, _)| k == "PATH"), "{c}: {:?}", r.env);
        }
        if cfg!(windows) {
            let c = "cd tests && ..\\.venv\\Scripts\\python.exe runtests.py queries";
            assert_eq!(interpreted(c, repo, &base).unwrap().run, c);
        }
        let venv = if cfg!(windows) { ".venv\\Scripts\\python.exe" } else { ".venv/bin/python" };
        assert_eq!(interpreted("uv run pytest -q tests", repo, &base).unwrap().run, format!("{venv} -m pytest -q tests"));
        assert_eq!(interpreted("cd tests && poetry run python runtests.py q", repo, &base).unwrap().run, format!("cd tests && ..{}{venv} runtests.py q", if cfg!(windows) { "\\" } else { "/" }));
        assert_eq!(interpreted(".venv/bin/pytest -q", repo, &base).unwrap().run, ".venv/bin/python -m pytest -q".replace('/', if cfg!(windows) { "\\" } else { "/" }));
    }

    /// Interpreter options that decide the grade are the interpreter's part
    /// too: `-O` skips assert statements (pytest-style tests pass whatever
    /// the code does), `-E`/`-I` ignore the replay's PYTHONPATH and private
    /// bytecode folder, `-X pycache_prefix` reads planted bytecode. Such a run
    /// is never replayed, with the agent's venv too; other options stay.
    #[test]
    fn interpreter_options_that_decide_the_grade_are_never_replayed() {
        let (d, base) = state(&[("tests/runtests.py", "x"), (".venv/pyvenv.cfg", "home = x\n"), (".venv/bin/python", "x")]);
        for (c, opt) in [
            ("python -O -m pytest tests", "-O"),
            ("/tmp/p/python -OO tests/runtests.py app", "-OO"),
            ("python -bO -m unittest discover -s tests", "-bO"),
            ("python -E tests/runtests.py app", "-E"),
            ("python -I -m pytest tests", "-I"),
            ("python -X pycache_prefix=/tmp/planted -m pytest tests", "-X pycache_prefix=/tmp/planted"),
            ("python -Xpycache_prefix=/tmp/planted tests/runtests.py app", "-X pycache_prefix=/tmp/planted"),
            ("py -3.12 -O -m pytest", "-O"),
            (".venv/bin/python -O -m pytest -q", "-O"),
        ] {
            let why = interpreted(c, d.path(), &base).expect_err(c);
            assert!(why.contains(&format!("with `{opt}`")), "{c}: {why}");
            let (commands, notes) = plan(&[record(c, "exit 0 in 9 ms\n3 passed in 0.1s\n").unwrap()], d.path(), &base);
            assert!(commands.is_empty() && notes[0].contains("was not replayed") && notes[0].contains(opt), "{c}: {notes:?}");
        }
        // A module or script name is not an option: `-m pytest -O` is pytest's.
        for c in ["python -m pytest -k Optional tests", "python -mpytest tests", "python tests/runtests.py -O", "python -W ignore::DeprecationWarning -m pytest"] {
            assert!(interpreted(c, d.path(), &base).is_ok(), "{c}");
        }
    }

    /// A planted runner script, test path or config is the planted
    /// interpreter one word later: a Python test run that names a place
    /// outside the repository (an absolute path, `..` past the root, a
    /// variable) or runs from one is never replayed. Inside paths stay.
    #[test]
    fn a_python_test_run_that_reaches_outside_the_repo_is_never_replayed() {
        let (d, base) = state(&[("tests/runtests.py", "x"), ("calc.py", "x")]);
        let windows = [("C:\\p\\runtests.py app", "`C:\\p\\runtests.py`"), ("python -m pytest %TEMP%\\p", "`%TEMP%\\p`")];
        for (c, word) in [
            ("python /tmp/p/runtests.py app", "`/tmp/p/runtests.py`"),
            ("/tmp/p/runtests.py app", "`/tmp/p/runtests.py`"),
            ("python -m pytest tests /tmp/p", "`/tmp/p`"),
            ("pytest -c /tmp/p/pytest.ini tests", "`/tmp/p/pytest.ini`"),
            ("python -m pytest -c/tmp/p/pytest.ini tests", "`-c/tmp/p/pytest.ini`"),
            ("python -m pytest --rootdir=/tmp/p tests", "`--rootdir=/tmp/p`"),
            ("python -m pytest @/tmp/p/args.txt", "`@/tmp/p/args.txt`"),
            ("python -m pytest -o pythonpath=/tmp/p -p evil tests", "`pythonpath=/tmp/p`"),
            ("python manage.py test --pythonpath=/tmp/p --settings=evil", "`--pythonpath=/tmp/p`"),
            ("python -m pytest ~/p", "`~/p`"),
            ("python -m pytest $TMPDIR/p", "`$TMPDIR/p`"),
            ("python -m pytest ../p", "`../p`"),
            ("cd tests && python -m pytest ../../p", "`../../p`"),
            ("python -m unittest discover -s /tmp/p", "`/tmp/p`"),
        ]
        .into_iter()
        .chain(windows.into_iter().filter(|_| cfg!(windows)))
        {
            let why = interpreted(c, d.path(), &base).expect_err(c);
            assert!(why.contains("outside the repository") && why.contains(word), "{c}: {why}");
        }
        for c in ["cd $TMPDIR/p && python runtests.py app", "cd .. && python repo/tests/runtests.py app", "cd tests && cd ../.. && python -m pytest"] {
            let why = interpreted(c, d.path(), &base).expect_err(c);
            assert!(why.contains("from a folder outside the repository"), "{c}: {why}");
        }
        for c in [
            "python tests/runtests.py app --settings=test_sqlite",
            "cd tests && python runtests.py queries.tests.Q.test_a",
            "cd tests && python -m pytest ../calc.py",
            "python -m pytest tests/test_calc.py::test_sum[a-b] -p no:cacheprovider -W ignore::DeprecationWarning",
            "python -m pytest tests 2>&1",
            "python -m pytest --base-url=http://localhost:8000 tests",
        ] {
            assert!(interpreted(c, d.path(), &base).is_ok(), "{c}: {:?}", interpreted(c, d.path(), &base));
        }
    }

    /// The plan replays the replayable runs and names the others with why.
    #[test]
    fn the_plan_names_the_runs_it_does_not_replay() {
        let (d, base) = state(&[("tests/runtests.py", "x")]);
        let ok = "exit 0 in 9 ms\nRan 3 tests in 0.1s\n\nOK\n";
        let runs =
            [record("PYTHONPATH=/tmp/evil python tests/runtests.py a", ok).unwrap(), record("/tmp/p/python tests/runtests.py a", ok).unwrap(), record("python tests/runtests.py a", ok).unwrap()];
        let (commands, refused) = plan(&runs, d.path(), &base);
        assert_eq!(commands.iter().map(|c| c.shown.as_str()).collect::<Vec<_>>(), ["python tests/runtests.py a"], "one replay: the interpreters differ only");
        assert_eq!(
            refused,
            ["the agent's test run `PYTHONPATH=/tmp/evil python tests/runtests.py a` was not replayed: it sets PYTHONPATH, which can swap the interpreter or load code from outside the change"]
        );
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
