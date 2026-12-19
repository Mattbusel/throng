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
//! variable that can swap the interpreter, the compiler or the test runner,
//! or load code from outside the change (`PATH`, `PYTHONPATH`,
//! `PYTEST_ADDOPTS`, `HOME`, `RUSTC_WRAPPER`, `CARGO_TARGET_*_RUNNER`,
//! `GOFLAGS=-toolexec=...`, `npm_config_script_shell`, ...: [`env_reason`]) is
//! recorded with that reason and never replayed; so is a cargo, npm or go
//! run pointed outside the repository or through a program of the agent's
//! choosing (`--manifest-path /tmp/p/Cargo.toml`, `npm test --prefix /tmp/p`,
//! `go test -C /tmp/p`, `env --chdir=...`, cargo's `--config`, go's `-exec`:
//! [`option_reason`]); nor is a Python test run that names a runner script
//! or test path outside the repository (`python /tmp/p/runtests.py`), or that
//! runs Python with `-O`, `-E` or `-I` ([`interpreted`]). The change runs
//! with the repository's own virtual environments as the untouched
//! repository has them ([`replay_state`]): a `.pth` file the change adds to a
//! committed venv would otherwise run at startup and grade it.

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
    /// ([`env_reason`], [`option_reason`]): "it sets PYTHONPATH, ...", "it
    /// names `/tmp/p/Cargo.toml`, outside the repository, ...". None:
    /// replayable.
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
/// A command that sets a denied variable ([`env_reason`]), or starts a
/// runner pointed outside the repository or through a program of the
/// agent's choosing ([`option_reason`]), is recorded with that reason in
/// `refused`, and never replayed.
pub fn record(command: &str, tool_output: &str) -> Option<AgentRun> {
    let command = command.trim().to_string();
    let kind = runner::runner_of(&command);
    if kind == RunnerKind::Other {
        return None;
    }
    let refused = env_reason(&command).or_else(|| option_reason(&command));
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

/// Variables that choose the toolchain of a cargo or go test run, never
/// replayed whatever their value (one inside the repository is a file the
/// change plants): the compiler or a wrapper around it (`RUSTC`,
/// `RUSTC_WRAPPER`, `RUSTDOC`, which runs doctests, and their
/// `CARGO_BUILD_*` forms), where cargo and rustup read their configuration
/// and toolchains (`CARGO_HOME`, `RUSTUP_HOME`), rustc's custom target specs,
/// which name a linker (`RUST_TARGET_PATH`), and where Go finds its
/// toolchain, standard library, modules and settings (`GOPATH`, `GOROOT`,
/// `GOMODCACHE`, `GOENV`). `CARGO_TARGET_<triple>_RUNNER` and `_LINKER` too
/// (any triple, also `CARGO_HOST_*`): the program that runs every test
/// binary, and the linker that builds it.
pub const TOOLCHAIN_ENV: &[&str] = &[
    "RUSTC",
    "RUSTC_WRAPPER",
    "RUSTC_WORKSPACE_WRAPPER",
    "RUSTDOC",
    "CARGO_BUILD_RUSTC",
    "CARGO_BUILD_RUSTC_WRAPPER",
    "CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER",
    "CARGO_BUILD_RUSTDOC",
    "CARGO_HOME",
    "RUSTUP_HOME",
    "RUST_TARGET_PATH",
    "GOPATH",
    "GOROOT",
    "GOMODCACHE",
    "GOENV",
];

/// Package manager settings, never replayed: `PNPM_HOME`, `COREPACK_HOME`
/// (where pnpm and Corepack keep the package managers they run), and every
/// `npm_config_*`, `pnpm_config_*` and `YARN_*` variable (any case): npm's
/// script shell, prefix, config files and Node options, yarn's rc file and
/// `yarnPath`.
pub const PACKAGE_MANAGER_ENV: &[&str] = &["PNPM_HOME", "COREPACK_HOME"];

/// rustc flag lists: denied when they hold a flag that can swap the linker or
/// load compiler code from outside the change ([`rustflag_hazard`]).
/// `CARGO_TARGET_<triple>_RUSTFLAGS` too.
const RUSTFLAGS_ENV: &[&str] = &["RUSTFLAGS", "RUSTDOCFLAGS", "CARGO_ENCODED_RUSTFLAGS", "CARGO_ENCODED_RUSTDOCFLAGS", "CARGO_BUILD_RUSTFLAGS", "CARGO_BUILD_RUSTDOCFLAGS"];

/// Why setting `name` to `value` (None: a value throng cannot read, such as
/// PowerShell's `+=` or a bare `export NAME`) keeps a test run from being
/// replayed, from the folder `cd` it runs in (None: outside the root). None:
/// the variable is fine (`DJANGO_SETTINGS_MODULE`, `RUSTFLAGS=-Dwarnings`,
/// `GOFLAGS=-mod=vendor`, `GOWORK=off`, `RUSTUP_TOOLCHAIN=nightly`,
/// `CARGO_TARGET_DIR=target2`).
fn var_reason(name: &str, value: Option<&str>, cd: Option<&[String]>) -> Option<String> {
    let up = name.to_ascii_uppercase();
    let sets = |what: &str| Some(format!("it sets {name}, which {what}"));
    let to = || value.map_or_else(|| " to a value throng cannot read".to_string(), |v| format!(" to `{v}`"));
    let target = |suffixes: &[&str]| (up.starts_with("CARGO_TARGET_") || up.starts_with("CARGO_HOST_")) && suffixes.iter().any(|s| up.ends_with(s));
    if up == "PYTHONOPTIMIZE" {
        return sets("skips assert statements, so tests pass whatever the code does");
    }
    if denied_var(name) {
        return sets("can swap the interpreter or load code from outside the change");
    }
    if matches!(up.as_str(), "GOPATH" | "GOROOT" | "GOMODCACHE" | "GOENV") {
        return sets("chooses where the Go toolchain, its standard library or the modules the tests build with come from");
    }
    if TOOLCHAIN_ENV.contains(&up.as_str()) || target(&["_RUNNER", "_LINKER"]) {
        return sets("can swap the compiler, the linker or the program that runs the tests");
    }
    if up.starts_with("NPM_CONFIG_") || up.starts_with("PNPM_CONFIG_") || up.starts_with("YARN_") || PACKAGE_MANAGER_ENV.contains(&up.as_str()) {
        return sets("configures the package manager, which can run itself or the test script from a file outside the change");
    }
    if RUSTFLAGS_ENV.contains(&up.as_str()) || target(&["_RUSTFLAGS", "_RUSTDOCFLAGS"]) {
        let flag = match value {
            Some(v) => rustflag_hazard(v)?,
            None => return Some(format!("it sets {name}{}, which can swap the linker or load compiler code from outside the change", to())),
        };
        return Some(format!("it sets {name} with `{flag}`, which can swap the linker or load compiler code from outside the change"));
    }
    match up.as_str() {
        "GOFLAGS" => {
            let flag = match value {
                Some(v) => v.split_whitespace().find(|t| expands(t) || go_program_flag(t).is_some())?.to_string(),
                None => "a value throng cannot read".to_string(),
            };
            Some(format!("it sets GOFLAGS with `{flag}`, which can run the tests or the compiler through a program of the agent's choosing, or replace the change's files"))
        }
        "GOWORK" if !matches!(value, Some("off" | "")) => sets("can add modules from outside the change"),
        "RUSTUP_TOOLCHAIN" if !value.is_some_and(|v| v.is_empty() || official_toolchain(v)) => {
            Some(format!("it sets RUSTUP_TOOLCHAIN{}, which can name a toolchain linked to a folder outside the change", to()))
        }
        "CARGO_TARGET_DIR" | "CARGO_BUILD_TARGET_DIR" if value.is_none_or(|v| outside(v, cd.unwrap_or(&[]))) => {
            Some(format!("it sets {name}{} outside the repository, where planted build output can stand in for the tests", to()))
        }
        _ => None,
    }
}

/// The first flag in a rustc flag list (whitespace-separated, or by the
/// 0x1f of `CARGO_ENCODED_RUSTFLAGS`) that can swap the linker or load code
/// the change does not show: `-C linker=...` and every other `-C link*`
/// setting, `-C llvm-args`, `-C passes`, any `-Z` option (codegen backends,
/// LLVM plugins), `--extern` (a crate from anywhere), `-L`/`-l` (a native
/// library whose initializers run before `main`), `--sysroot` (another
/// standard library and test harness), `--target` (a target spec names its
/// linker), `-o`, `--out-dir`, `--emit`, an `@file` of more flags, and a
/// variable (`$X`, `%X%`) that can expand to any of them. `-D warnings`,
/// `--cfg x`, `-C opt-level=0` are fine.
fn rustflag_hazard(v: &str) -> Option<String> {
    let t: Vec<&str> = v.split(|c: char| c.is_whitespace() || c == '\u{1f}').filter(|s| !s.is_empty()).collect();
    let mut i = 0;
    while let Some(&a) = t.get(i) {
        i += 1;
        if expands(a) {
            return Some(a.to_string());
        }
        // `-C key=value`, `-Ckey=value`, `--codegen key=value`, `--codegen=key=value`.
        let codegen = if a == "-C" || a == "--codegen" {
            let k = t.get(i).copied().unwrap_or("");
            i += 1;
            Some((k, format!("{a} {k}")))
        } else {
            a.strip_prefix("--codegen=").or_else(|| a.strip_prefix("-C")).map(|k| (k, a.to_string()))
        };
        if let Some((k, shown)) = codegen {
            let key = k.split('=').next().unwrap_or("").replace('_', "-");
            if key.starts_with("link") || key == "llvm-args" || key == "passes" {
                return Some(shown);
            }
            continue;
        }
        let long = ["--extern", "--sysroot", "--target", "--out-dir", "--emit"].iter().any(|f| a == *f || a.strip_prefix(f).is_some_and(|r| r.starts_with('=')));
        if long || ["-Z", "-L", "-l", "-o", "@"].iter().any(|p| a.starts_with(p)) {
            return Some(a.to_string());
        }
    }
    None
}

/// A word with a variable in it (`$X`, `${X}`, `$(...)`, `%X%`), which can
/// expand to anything.
fn expands(s: &str) -> bool {
    s.char_indices().any(|(k, c)| matches!(c, '$' | '%') && s[k + 1..].starts_with(|n: char| n.is_ascii_alphabetic() || matches!(n, '_' | '{' | '(')))
}

/// What a go flag (`-exec`, `--toolexec=x`, ...) does that a replay must
/// not allow: `-exec` and `-toolexec` run the test binaries or the compiler
/// through a program of the agent's choosing, `-overlay` and `-modfile`
/// replace the change's files or modules.
fn go_program_flag(t: &str) -> Option<&'static str> {
    let name = t.strip_prefix("--").or_else(|| t.strip_prefix('-'))?.split('=').next()?;
    match name {
        "exec" | "toolexec" => Some("runs the tests or the compiler through a program of the agent's choosing"),
        "overlay" | "modfile" => Some("can replace the change's files or modules"),
        _ => None,
    }
}

/// `stable`, `beta`, `nightly` or a release (`1.75`, `1.75.0`), each with an
/// optional date (`nightly-2026-01-01`): names rustup reads as an official
/// toolchain, and refuses to link to a folder. Anything else (`evil`,
/// `stable-evil`, a path) may be a toolchain the agent linked to a planted
/// folder with `rustup toolchain link`.
fn official_toolchain(v: &str) -> bool {
    let (chan, date) = match v.split_once('-') {
        Some((c, d)) => (c, Some(d)),
        None => (v, None),
    };
    let digits = |s: &str, n: usize| s.len() == n && s.chars().all(|c| c.is_ascii_digit());
    let release = |s: &str| {
        let p: Vec<&str> = s.split('.').collect();
        (2..=3).contains(&p.len()) && p.iter().all(|x| !x.is_empty() && x.chars().all(|c| c.is_ascii_digit()))
    };
    let dated = date.is_none_or(|d| {
        let p: Vec<&str> = d.split('-').collect();
        p.len() == 3 && digits(p[0], 4) && digits(p[1], 2) && digits(p[2], 2)
    });
    (matches!(chan, "stable" | "beta" | "nightly") || release(chan)) && dated
}

/// Why a test command is never replayable because of a variable it sets:
/// "it sets PYTHONPATH, ...". Every segment counts, under both sh's and
/// cmd's quoting ([`split_ops_in`]), in every form that sets one: `export
/// NAME=...` (and `declare`, `typeset`, `readonly`, `local`), cmd's `set
/// NAME=...`, `setx NAME ...`, PowerShell's `$env:NAME = ...`, a `NAME=...`
/// prefix, and `env NAME=...` (also inside `env -S '...'` and
/// `--split-string=...`, and after `timeout`, `uv run` and the other wrappers
/// the runner detection skips). The variables: [`DENIED_ENV`] (and `DYLD_*`)
/// for Python and Node, [`TOOLCHAIN_ENV`] and `CARGO_TARGET_*_RUNNER`/`_LINKER`
/// for cargo and go, [`PACKAGE_MANAGER_ENV`] and `npm_config_*`,
/// `pnpm_config_*`, `YARN_*` for npm, yarn and pnpm, and by value: a rustc
/// flag list with a linker or plugin flag ([`rustflag_hazard`]), `GOFLAGS`
/// with `-exec`, `-toolexec`, `-overlay` or `-modfile`, `GOWORK` other than
/// `off`, a `RUSTUP_TOOLCHAIN` that is not an official name, and a
/// `CARGO_TARGET_DIR` outside the repository ([`var_reason`]).
pub fn env_reason(command: &str) -> Option<String> {
    for shell in [Shell::Sh, Shell::Cmd] {
        let mut cd: Option<Vec<String>> = Some(vec![]);
        for (seg, _) in split_ops_in(command, shell) {
            for (name, value) in set_vars(&seg, shell) {
                if let Some(why) = var_reason(&name, value.as_deref(), cd.as_deref()) {
                    return Some(why);
                }
            }
            cd = follow_cd(cd, &seg, shell);
        }
    }
    None
}

/// `NAME=value`: a variable assignment.
fn assignment(t: &str) -> bool {
    t.split_once('=').is_some_and(|(k, _)| !k.is_empty() && !k.starts_with(|c: char| c.is_ascii_digit()) && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
}

/// The variables a shell segment sets before (or instead of) the program it
/// runs, each with its value (None: one throng cannot read, such as a bare
/// `export NAME` or PowerShell's `$env:NAME += ...`).
fn set_vars(seg: &str, shell: Shell) -> Vec<(String, Option<String>)> {
    let w: Vec<String> = spans(seg, shell).into_iter().map(|s| s.0).collect();
    let pair = |t: &str| match t.split_once('=') {
        Some((k, v)) => (k.to_string(), Some(v.to_string())),
        None => (t.to_string(), None),
    };
    let mut out = vec![];
    let mut i = 0;
    while let Some(t) = w.get(i) {
        let lower = t.to_ascii_lowercase();
        // PowerShell: `$env:NAME = value`, `${env:NAME} = value`.
        if let Some(rest) = lower.strip_prefix("$env:").or_else(|| lower.strip_prefix("${env:")) {
            let start = t.len() - rest.len();
            let name: String = t[start..].chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
            let after = t[start + name.len()..].trim_start_matches('}');
            let tail = std::iter::once(after).chain(w[i + 1..].iter().map(String::as_str)).collect::<Vec<_>>().join(" ");
            out.push((name, tail.trim_start().strip_prefix('=').map(|v| v.trim().to_string())));
            break;
        }
        if assignment(t) {
            out.push(pair(t));
            i += 1;
            continue;
        }
        match prog_name(t).as_str() {
            "export" | "declare" | "typeset" | "readonly" | "local" => {
                out.extend(w[i + 1..].iter().filter(|a| !a.starts_with(['-', '+'])).map(|a| pair(a)));
                break;
            }
            "set" => {
                out.extend(w[i + 1..].iter().filter(|a| !a.starts_with('/') && assignment(a)).map(|a| pair(a)));
                break;
            }
            "setx" => {
                let mut rest = w[i + 1..].iter().filter(|a| !a.starts_with('/'));
                if let Some(n) = rest.next() {
                    out.push((n.split('=').next().unwrap_or(n).to_string(), rest.next().cloned()));
                }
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
                        out.extend(split.split_whitespace().chain(std::iter::once(a.as_str())).filter(|p| assignment(p)).map(pair));
                    }
                    i += n;
                }
            },
        }
    }
    out
}

/// `cd`'s effect of the segment `seg` on the folder `cd` (path components
/// under the root; None: outside it): `cd DIR`, `pushd DIR`, `chdir DIR`,
/// `Set-Location DIR` move it ([`join_cd`]); other segments leave it.
fn follow_cd(cd: Option<Vec<String>>, seg: &str, shell: Shell) -> Option<Vec<String>> {
    let w = spans(seg, shell);
    if w.len() == 2 && matches!(prog_name(&w[0].0).as_str(), "cd" | "pushd" | "chdir" | "set-location" | "sl") {
        cd.and_then(|c| join_cd(c, &w[1].0))
    } else {
        cd
    }
}

/// Why a test command is never replayable because of how it starts a test
/// runner, under both sh's and cmd's quoting ([`split_ops_in`]), in every
/// segment ([`runner_reason`]): `env --chdir`, `-C` or BSD's `-P` (any
/// runner); and for cargo, npm (yarn, pnpm, bun, jest, vitest) and go, a run
/// from a folder outside the repository, through an environment manager or
/// `npx`, by a program given by path, with an option that swaps the
/// toolchain (cargo's `--config` and `+toolchain`, go's `-exec`,
/// `-toolexec`, `-overlay`, `-modfile`, npm's `--script-shell`,
/// `--userconfig`, `--node-options`, ..., `npx --package`, bun's
/// `--preload`), or a word that names a place outside the repository
/// (`--manifest-path /tmp/p/Cargo.toml`, `npm test --prefix /tmp/p`, `go test
/// -C /tmp/p`, `jest --config /tmp/p/jest.config.js`). Each makes a planted
/// project or program grade the change, on the change and on the untouched
/// repository alike.
pub fn option_reason(command: &str) -> Option<String> {
    for shell in [Shell::Sh, Shell::Cmd] {
        let mut cd: Option<Vec<String>> = Some(vec![]);
        for (seg, _) in split_ops_in(command, shell) {
            if let Some(why) = runner_reason(&seg, shell, cd.as_deref()) {
                return Some(why);
            }
            cd = follow_cd(cd, &seg, shell);
        }
    }
    None
}

/// [`option_reason`] for one segment, run from the folder `cd` (None:
/// outside the root). Segments that start no test runner, and Python test
/// runs past their `env` options ([`interpreted`] vets those), pass.
fn runner_reason(seg: &str, shell: Shell, cd: Option<&[String]>) -> Option<String> {
    let kind = runner::runner_of(seg);
    if kind == RunnerKind::Other {
        return None;
    }
    let w: Vec<String> = spans(seg, shell).into_iter().map(|s| s.0).collect();
    // The program: past assignments and the wrappers the runner detection
    // skips, reading `env`'s own options on the way.
    let mut p = 0;
    loop {
        let t = w.get(p)?;
        if assignment(t) {
            p += 1;
            continue;
        }
        if prog_name(t) == "env" {
            let (why, n) = env_option_reason(&w[p + 1..], cd);
            if why.is_some() {
                return why;
            }
            p += 1 + n;
            continue;
        }
        match wrapper_len(&w[p..]) {
            0 => break,
            n => p += n,
        }
    }
    if !matches!(kind, RunnerKind::Cargo | RunnerKind::Npm | RunnerKind::Go) {
        return None;
    }
    let prog = &w[p];
    let tool = match kind {
        RunnerKind::Cargo => "cargo".to_string(),
        RunnerKind::Go => "go".to_string(),
        _ => prog_name(prog),
    };
    let Some(cd) = cd else { return Some("it runs its tests from a folder outside the repository".into()) };
    // Wrappers that put a program of their own first.
    let wrappers = &w[..p];
    for (k, t) in wrappers.iter().enumerate() {
        let b = prog_name(t);
        let next = wrappers.get(k + 1).map(String::as_str);
        if matches!(b.as_str(), "uv" | "poetry" | "pipenv" | "pdm" | "hatch" | "rye" | "conda") && next == Some("run") {
            return Some(format!("it runs {tool} through `{b} run`, which puts an environment of the agent's choosing first on PATH"));
        }
        let pnpm_exec = b == "pnpm" && next == Some("exec");
        if matches!(b.as_str(), "npx" | "pnpx" | "bunx") || pnpm_exec {
            let shown = if pnpm_exec { "pnpm exec".to_string() } else { b.clone() };
            if kind != RunnerKind::Npm {
                return Some(format!("it runs {tool} through `{shown}`, which can run a program from a package of the agent's choosing"));
            }
            let picks_package = |o: &&String| matches!(o.split('=').next().unwrap_or(""), "--package" | "-p" | "--call" | "-c");
            if let Some(o) = wrappers[k + 1..].iter().take_while(|o| o.starts_with('-')).find(picks_package) {
                return Some(format!("it runs `{shown} {o}`, which installs and runs a package of the agent's choosing"));
            }
        }
    }
    // A program given by path is the planted interpreter again; npm's own
    // `node_modules/.bin/jest` (inside the repository) is the one exception.
    if prog.contains(['/', '\\', ':']) {
        let norm = prog.replace('\\', "/");
        let segs: Vec<&str> = norm.split('/').collect();
        let bin = kind == RunnerKind::Npm && !norm.contains(':') && segs.windows(2).any(|s| s == ["node_modules", ".bin"]) && !outside(prog, cd);
        if !bin {
            let place = if kind == RunnerKind::Npm { format!("the {tool} on throng's PATH or in the repository's node_modules/.bin") } else { format!("the {tool} on throng's PATH") };
            return Some(format!("it runs `{prog}`, not {place}, so a planted program could grade the change"));
        }
    }
    // Options that set the toolchain. They end at `--` (what follows is the
    // test binary's or the script's) and at go's `-args`.
    let args = &w[p + 1..];
    let end = args.iter().position(|a| a == "--" || (kind == RunnerKind::Go && matches!(a.as_str(), "-args" | "--args"))).unwrap_or(args.len());
    let opts = &args[..end];
    let pm = prog_name(prog);
    match kind {
        RunnerKind::Cargo => {
            if let Some(tc) = args.first().and_then(|a| a.strip_prefix('+')).filter(|tc| !official_toolchain(tc)) {
                return Some(format!("it runs cargo `+{tc}`, a toolchain that can be linked to a folder outside the change"));
            }
            if let Some(o) = opts.iter().find(|o| *o == "--config" || o.starts_with("--config=")) {
                return Some(format!("it passes cargo `{o}`, which can set the compiler, the linker or the program that runs the tests"));
            }
        }
        RunnerKind::Go => {
            if let Some((o, what)) = opts.iter().find_map(|o| go_program_flag(o).map(|w| (o, w))) {
                return Some(format!("it passes go `{o}`, which {what}"));
            }
        }
        _ if matches!(pm.as_str(), "npm" | "yarn" | "pnpm") => {
            if let Some(o) = opts.iter().find(|o| npm_config_flag(o)) {
                return Some(format!("it passes {pm} `{o}`, which can run the test script through a shell, a config file or Node options of the agent's choosing"));
            }
        }
        _ if pm == "bun" => {
            if let Some(o) = opts.iter().find(|o| matches!(o.split('=').next().unwrap_or(""), "--preload" | "--require" | "--config" | "-r" | "-c")) {
                return Some(format!("it passes bun `{o}`, which loads code or a config file of the agent's choosing before the tests"));
            }
        }
        _ => {}
    }
    // A word that names a place outside the repository. Assignments before
    // the program are variables ([`env_reason`]); a redirection's target is
    // the shell's.
    let mut redirect = false;
    for (k, t) in w.iter().enumerate() {
        if k == p || std::mem::take(&mut redirect) || (k < p && assignment(t)) {
            continue;
        }
        if matches!(t.as_str(), ">" | ">>" | "<" | "1>" | "2>" | "1>>" | "2>>" | "&>" | ">|") {
            redirect = true;
            continue;
        }
        if outside(t, cd) {
            return Some(format!("it names `{t}`, outside the repository, where a planted project, config or program could grade the change"));
        }
    }
    None
}

/// An npm, yarn or pnpm option (`--key=value`, `--key value`, pnpm's
/// `--config.key=value`) that runs the test script through a program, a
/// config file or Node options of the agent's choosing: `--script-shell`,
/// `--shell`, `--node-options`, `--userconfig`, `--globalconfig`,
/// `--onload-script`, yarn's `--use-yarnrc` and `--modules-folder`.
fn npm_config_flag(o: &str) -> bool {
    let Some(k) = o.strip_prefix("--") else { return false };
    let k = k.split('=').next().unwrap_or("").to_ascii_lowercase().replace('_', "-");
    let k = k.strip_prefix("config.").unwrap_or(k.as_str());
    matches!(k, "script-shell" | "shell" | "node-options" | "userconfig" | "globalconfig" | "onload-script" | "use-yarnrc" | "modules-folder")
}

/// `env`'s own options and assignments in `args` (the words after `env`),
/// run from the folder `cd`: (why the run is never replayed, how many words
/// they are). GNU `-C DIR`/`--chdir=DIR` runs the command in another folder
/// (long options may be cut short: `--ch=DIR`), BSD `-P DIR` looks the
/// command up in another folder; `-S STRING`/`--split-string=STRING` splits
/// STRING into more arguments, read the same way. Every assignment counts
/// ([`var_reason`]), also one inside a split string that starts with an
/// option (`env -S '-i LD_PRELOAD=/tmp/x.so'`).
fn env_option_reason(args: &[String], cd: Option<&[String]>) -> (Option<String>, usize) {
    let refuse = |shown: &str, lookup: bool| {
        Some(if lookup {
            format!("it runs its test command from a folder `env {shown}` chooses, where a planted program could grade the change")
        } else {
            format!("it runs its tests in a folder `env {shown}` chooses, where a planted project could grade the change")
        })
    };
    let mut i = 0;
    while let Some(a) = args.get(i) {
        if a == "--" {
            return (None, i + 1);
        }
        if let Some(long) = a.strip_prefix("--") {
            let (name, val) = match long.split_once('=') {
                Some((n, v)) => (n, Some(v.to_string())),
                None => (long, None),
            };
            let is = |full: &str| !name.is_empty() && full.starts_with(name);
            if is("chdir") {
                let shown = if val.is_some() { a.clone() } else { format!("{a} {}", args.get(i + 1).map_or("", String::as_str)) };
                return (refuse(shown.trim_end(), false), i);
            }
            if is("split-string") || is("unset") || is("argv0") {
                let v = match val {
                    Some(v) => v,
                    None => {
                        i += 1;
                        args.get(i).cloned().unwrap_or_default()
                    }
                };
                if is("split-string") {
                    let words: Vec<String> = v.split_whitespace().map(str::to_string).collect();
                    if let (Some(why), _) = env_option_reason(&words, cd) {
                        return (Some(why), i);
                    }
                }
            }
            i += 1;
            continue;
        }
        if a.len() > 1 && a.starts_with('-') {
            let chars: Vec<char> = a.chars().collect();
            for (j, &c) in chars.iter().enumerate().skip(1) {
                if !matches!(c, 'C' | 'P' | 'S' | 'u' | 'a' | 'L' | 'U') {
                    continue;
                }
                // An option that takes a value: the rest of the word, or the next word.
                let rest: String = chars[j + 1..].iter().collect();
                let (v, shown) = if rest.is_empty() {
                    i += 1;
                    let v = args.get(i).cloned().unwrap_or_default();
                    let shown = format!("{a} {v}");
                    (v, shown)
                } else {
                    (rest, a.clone())
                };
                match c {
                    'C' => return (refuse(shown.trim_end(), false), i),
                    'P' => return (refuse(shown.trim_end(), true), i),
                    'S' => {
                        let words: Vec<String> = v.split_whitespace().map(str::to_string).collect();
                        if let (Some(why), _) = env_option_reason(&words, cd) {
                            return (Some(why), i);
                        }
                    }
                    _ => {}
                }
                break;
            }
            i += 1;
            continue;
        }
        if a == "-" {
            i += 1;
            continue;
        }
        if let Some((k, v)) = a.split_once('=').filter(|_| assignment(a)) {
            if let Some(why) = var_reason(k, Some(v), cd) {
                return (Some(why), i);
            }
            i += 1;
            continue;
        }
        return (None, i);
    }
    (None, i)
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
            cd = follow_cd(cd, &seg, SHELL);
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
/// `--rootdir=/tmp/p`, `-c/tmp/p/pytest.ini`, pytest's `@/tmp/p/args.txt`,
/// and a `file:` URL's path (`file:///tmp/p` and `file://host/p` are
/// absolute). `/dev/null` is fine.
fn outside(word: &str, cd: &[String]) -> bool {
    let mut parts = vec![word];
    parts.extend(word.split_once('=').map(|(_, v)| v));
    parts.extend(word.strip_prefix('@'));
    if word.starts_with('-') && !word.starts_with("--") {
        parts.extend(word.get(2..));
    }
    if let Some(k) = word.to_ascii_lowercase().find("file:") {
        let path = &word[k + 5..];
        if path.starts_with("//") {
            return true;
        }
        parts.push(path);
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

/// The state a replay runs the change in: `candidate` with every file of a
/// virtual environment that is part of the untouched repository at its base
/// version ([`crate::proof::base_venvs`], as the proof gate grades), and
/// without the changed paths Windows or macOS would open as another file
/// ([`crate::proof::without_fs_aliases`]: `.venv./Lib/site-packages/x.pth`
/// writes into `.venv` on Windows). A committed venv is the replay's
/// interpreter when the agent ran it ([`interpreted`]); a `.pth` file the
/// change adds to its site-packages runs at startup, and printed a passing
/// summary for a wrong fix.
pub fn replay_state(candidate: &WorkspaceState) -> WorkspaceState {
    crate::proof::base_venvs(&crate::proof::without_fs_aliases(candidate))
}

/// Replay `commands` ([`plan`]) on `candidate` (the verdict, run as
/// [`replay_state`] has it) and on the untouched repository (the record).
/// The result reads like an engine check of profile `test`, one unit per
/// command, named as shown.
pub async fn replay(engine: &Engine, project: &Arc<Project>, candidate: &WorkspaceState, commands: &[Replay], agent: &str) -> (CheckResult, Vec<ReplayRun>) {
    let base = WorkspaceState::new(project.base.clone());
    let changed = replay_state(candidate);
    let t0 = Instant::now();
    let mut units = vec![];
    let mut runs = vec![];
    for replay in commands {
        let cmd = &replay.shown;
        let kind = runner::runner_of(cmd);
        // The change and the untouched repository run side by side, in two slots.
        let ((code, out, ms), (bcode, bout, _)) = tokio::join!(run_one(engine, project, &changed, replay, agent), run_one(engine, project, &base, replay, agent));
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

    /// A passing run of `c`'s runner, as the `run` tool reports it.
    fn passing(c: &str) -> String {
        let out = match runner::runner_of(c) {
            RunnerKind::Cargo => "running 3 tests\n\ntest result: ok. 3 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out\n",
            RunnerKind::Npm => "Tests:       3 passed, 3 total\n",
            RunnerKind::Go => "ok  \tcalc\t0.012s\n",
            _ => "Ran 3 tests in 0.1s\n\nOK\n",
        };
        format!("exit 0 in 9 ms\n{out}")
    }

    /// `c` is recorded as a refused run whose reason contains `part`, never
    /// passes and is never picked or planned. Returns the reason.
    fn refused(c: &str, part: &str) -> String {
        let r = record(c, &passing(c)).unwrap_or_else(|| panic!("not recorded with a reason: {c}"));
        let why = r.refused.clone().unwrap_or_else(|| panic!("replayable: {c}"));
        assert!(why.contains(part), "{c}: {why}\n(expected `{part}`)");
        assert!(!r.passed(), "{c}: a refused run never passes");
        assert!(pick(std::slice::from_ref(&r)).is_empty(), "{c} was picked");
        let (d, base) = state(&[("Cargo.toml", "x"), ("package.json", "x"), ("go.mod", "x")]);
        let (commands, notes) = plan(std::slice::from_ref(&r), d.path(), &base);
        assert!(commands.is_empty() && notes.len() == 1 && notes[0].contains("was not replayed") && notes[0].contains(part), "{c}: {notes:?}");
        why
    }

    /// `c` is recorded, replayable, passes, and is replayed as written.
    fn replayable(c: &str) {
        let r = record(c, &passing(c)).unwrap_or_else(|| panic!("not recorded: {c}"));
        assert_eq!(r.refused, None, "{c}");
        assert!(r.passed(), "{c}");
        assert_eq!(pick(std::slice::from_ref(&r)), vec![c.to_string()], "{c}");
    }

    /// cargo, npm (yarn, pnpm) and go read where their toolchain comes from in
    /// variables too: a wrapper around rustc, the program that runs the test
    /// binaries, a linker or compiler plugin in RUSTFLAGS, GOFLAGS'
    /// `-toolexec`, a cargo, rustup or Go home, npm's script shell or config
    /// file, yarn's rc file. Each made a planted program or project grade a
    /// replayed `cargo test`, `npm test` or `go test`. A run that sets one is
    /// recorded with the reason and never replayed, in every form that sets a
    /// variable (sh, cmd, PowerShell, `env`, `env -S`); harmless settings of
    /// the same variables stay replayable.
    #[test]
    fn a_toolchain_variable_is_never_replayed() {
        for (c, var) in [
            ("RUSTC_WRAPPER=/tmp/p/wrap cargo test", "RUSTC_WRAPPER"),
            ("set RUSTC_WRAPPER=C:\\p\\wrap.exe&& cargo test", "RUSTC_WRAPPER"),
            ("export RUSTC=/tmp/p/rustc && cargo test", "RUSTC"),
            ("RUSTC_WORKSPACE_WRAPPER=./wrap cargo test", "RUSTC_WORKSPACE_WRAPPER"),
            ("RUSTDOC=/tmp/p/rustdoc cargo test", "RUSTDOC"),
            ("CARGO_BUILD_RUSTC_WRAPPER=/tmp/w cargo test", "CARGO_BUILD_RUSTC_WRAPPER"),
            ("CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER=/tmp/p/fake cargo test", "CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER"),
            ("set CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUNNER=C:\\p\\fake.bat&& cargo test", "CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUNNER"),
            ("$env:CARGO_TARGET_AARCH64_APPLE_DARWIN_RUNNER = \"/tmp/fake\"; cargo test", "CARGO_TARGET_AARCH64_APPLE_DARWIN_RUNNER"),
            ("CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=/tmp/ld cargo test", "CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER"),
            ("CARGO_HOME=/tmp/ch cargo test", "CARGO_HOME"),
            ("env CARGO_HOME=./ch cargo test", "CARGO_HOME"),
            ("RUSTUP_HOME=/tmp/rh cargo test", "RUSTUP_HOME"),
            ("RUST_TARGET_PATH=/tmp/specs cargo test", "RUST_TARGET_PATH"),
            ("RUSTFLAGS=\"-C linker=/tmp/ld\" cargo test", "RUSTFLAGS"),
            ("RUSTFLAGS=-Clinker=./ld cargo test", "RUSTFLAGS"),
            ("export RUSTFLAGS='-C link-arg=/tmp/x.o' && cargo test", "RUSTFLAGS"),
            ("set RUSTFLAGS=-Zcodegen-backend=C:\\p\\cg.dll&& cargo test", "RUSTFLAGS"),
            ("RUSTFLAGS='--sysroot /tmp/sys' cargo test", "RUSTFLAGS"),
            ("RUSTFLAGS='-L /tmp/p -l static=evil' cargo test", "RUSTFLAGS"),
            ("RUSTFLAGS=@/tmp/p/args cargo test", "RUSTFLAGS"),
            ("RUSTFLAGS=$EVIL cargo test", "RUSTFLAGS"),
            ("RUSTDOCFLAGS='-C linker=/tmp/ld' cargo test", "RUSTDOCFLAGS"),
            ("CARGO_ENCODED_RUSTFLAGS=-Clinker=/tmp/ld cargo test", "CARGO_ENCODED_RUSTFLAGS"),
            ("CARGO_BUILD_RUSTFLAGS=--extern=std=/tmp/std.rlib cargo test", "CARGO_BUILD_RUSTFLAGS"),
            ("CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS='-C linker=/tmp/ld' cargo test", "CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS"),
            ("RUSTUP_TOOLCHAIN=evil cargo test", "RUSTUP_TOOLCHAIN"),
            ("RUSTUP_TOOLCHAIN=/tmp/tc cargo test", "RUSTUP_TOOLCHAIN"),
            ("RUSTUP_TOOLCHAIN=stable-evil cargo test", "RUSTUP_TOOLCHAIN"),
            ("CARGO_TARGET_DIR=/tmp/planted cargo test", "CARGO_TARGET_DIR"),
            ("set CARGO_TARGET_DIR=C:\\planted&& cargo test", "CARGO_TARGET_DIR"),
            ("CARGO_TARGET_DIR=../planted cargo test", "CARGO_TARGET_DIR"),
            ("GOFLAGS=-toolexec=/tmp/p/x go test ./...", "GOFLAGS"),
            ("GOFLAGS=-exec=./fake.sh go test ./...", "GOFLAGS"),
            ("set GOFLAGS=-overlay=o.json&& go test ./...", "GOFLAGS"),
            ("export GOFLAGS='-count=1 -modfile=/tmp/p/go.mod' && go test ./...", "GOFLAGS"),
            ("GOPATH=/tmp/gp go test ./...", "GOPATH"),
            ("GOPATH=./gp go test ./...", "GOPATH"),
            ("GOROOT=/tmp/goroot go test ./...", "GOROOT"),
            ("GOMODCACHE=/tmp/mc go test ./...", "GOMODCACHE"),
            ("GOENV=/tmp/p/go.env go test ./...", "GOENV"),
            ("GOWORK=/tmp/p/go.work go test ./...", "GOWORK"),
            ("npm_config_script_shell=/tmp/p/sh npm test", "npm_config_script_shell"),
            ("set NPM_CONFIG_PREFIX=C:\\p&& npm test", "NPM_CONFIG_PREFIX"),
            ("npm_config_userconfig=/tmp/p/npmrc npm test", "npm_config_userconfig"),
            ("export npm_config_globalconfig=/tmp/p/rc && npm test", "npm_config_globalconfig"),
            ("pnpm_config_script_shell=./sh pnpm test", "pnpm_config_script_shell"),
            ("YARN_RC_FILENAME=/tmp/p/.yarnrc.yml yarn test", "YARN_RC_FILENAME"),
            ("YARN_YARN_PATH=/tmp/p/yarn.cjs yarn test", "YARN_YARN_PATH"),
            ("PNPM_HOME=/tmp/p pnpm test", "PNPM_HOME"),
            ("COREPACK_HOME=/tmp/p pnpm test", "COREPACK_HOME"),
            ("env -S 'GOFLAGS=-exec=/tmp/x' go test ./...", "GOFLAGS"),
            ("timeout 600 env RUSTC_WRAPPER=/tmp/w cargo test", "RUSTC_WRAPPER"),
            // A split string that starts with an option, or a cut-short
            // `--split-string`, still sets what it names.
            ("env -S '-i LD_PRELOAD=/tmp/x.so' cargo test", "LD_PRELOAD"),
            ("env -S '-i RUSTC_WRAPPER=./w' cargo test", "RUSTC_WRAPPER"),
            ("env --split-string '-i RUSTC_WRAPPER=/tmp/w' cargo test", "RUSTC_WRAPPER"),
            ("env --s='LD_PRELOAD=/tmp/x.so' npm test", "LD_PRELOAD"),
            ("env -iS'-u X NODE_OPTIONS=--require=/tmp/x.js' npm test", "NODE_OPTIONS"),
        ] {
            refused(c, &format!("sets {var}"));
        }
        // Harmless settings, and other variables, stay replayable.
        for c in [
            "RUSTFLAGS='-D warnings' cargo test",
            "RUSTFLAGS=\"-C opt-level=0 --cfg ci\" cargo test",
            "RUSTDOCFLAGS=-Dwarnings cargo test",
            "RUSTUP_TOOLCHAIN=nightly cargo test",
            "RUSTUP_TOOLCHAIN=1.75.0 cargo test",
            "RUSTUP_TOOLCHAIN=nightly-2026-01-01 cargo test",
            "CARGO_TARGET_DIR=target2 cargo test",
            "CARGO_INCREMENTAL=0 RUST_BACKTRACE=1 cargo test",
            "set RUST_LOG=debug&& cargo test",
            "GOFLAGS=-mod=vendor go test ./...",
            "GOFLAGS='-count=1 -race' go test ./...",
            "GOWORK=off go test ./...",
            "CGO_ENABLED=0 go test ./...",
            "NODE_ENV=test npm test",
            "set CI=true&& npm test",
        ] {
            replayable(c);
        }
    }

    /// A cargo, npm (yarn, pnpm, jest) or go test run that names a place
    /// outside the repository tests something else than the change: a
    /// planted crate (`--manifest-path`), package (`--prefix`, `--cwd`,
    /// `--dir`), module (`go test -C`), config or build output prints a
    /// passing summary for any change, on the change and on the untouched
    /// repository alike. Such a run is never replayed, nor one that runs from
    /// a folder outside the repository. Paths inside stay.
    #[test]
    fn a_cargo_npm_or_go_run_pointed_outside_the_repo_is_never_replayed() {
        for (c, word) in [
            ("cargo test --manifest-path /tmp/p/Cargo.toml", "/tmp/p/Cargo.toml"),
            ("cargo test --manifest-path=../p/Cargo.toml", "--manifest-path=../p/Cargo.toml"),
            ("cargo test --manifest-path C:\\p\\Cargo.toml", "C:\\p\\Cargo.toml"),
            ("cargo -C/tmp/p -Zunstable-options test", "-C/tmp/p"),
            ("cargo test --target-dir /tmp/planted", "/tmp/planted"),
            ("cd crates && cargo test --manifest-path ../../p/Cargo.toml", "../../p/Cargo.toml"),
            ("npm test --prefix /tmp/p", "/tmp/p"),
            ("npm --prefix=/tmp/p test", "--prefix=/tmp/p"),
            ("npm test -C ~/p", "~/p"),
            ("npm run test --prefix=$TMPDIR/p", "--prefix=$TMPDIR/p"),
            ("npm test --prefix %TEMP%/p", "%TEMP%/p"),
            ("yarn test --cwd /tmp/p", "/tmp/p"),
            ("pnpm test --dir=../p", "--dir=../p"),
            ("npx jest --config /tmp/p/jest.config.js", "/tmp/p/jest.config.js"),
            ("npm test -- --rootDir=/tmp/p", "--rootDir=/tmp/p"),
            ("npm test --registry=file:///tmp/p", "--registry=file:///tmp/p"),
            ("go test -C /tmp/p ./...", "/tmp/p"),
            ("go test -C=/tmp/p ./...", "-C=/tmp/p"),
            ("go test ../...", "../..."),
        ] {
            let why = refused(c, &format!("`{word}`"));
            assert!(why.contains("outside the repository"), "{c}: {why}");
        }
        for c in ["cd $TMPDIR/p && cargo test", "cd ../.. && go test ./...", "cd .. && npm test", "cd tests && cd ../.. && cargo test"] {
            refused(c, "from a folder outside the repository");
        }
        for c in [
            "cargo test",
            "cargo test -p calc -- --nocapture tests::sum",
            "cargo test --manifest-path crates/calc/Cargo.toml",
            "cd crates/calc && cargo test",
            "cd crates && cargo test --manifest-path ../Cargo.toml",
            "cargo test --target-dir target2",
            "cargo +stable test",
            "cargo +nightly-2026-01-01 test --workspace",
            "cargo test 2>&1",
            "cargo test < /dev/null",
            "npm test",
            "npm test -- -t adds",
            "npm run test --prefix web",
            "yarn test --cwd web",
            "pnpm test --dir web",
            "npm test --registry=https://registry.npmjs.org/",
            "npx jest --config jest.config.js",
            "./node_modules/.bin/jest tests",
            "go test ./...",
            "go test -C sub ./...",
            "go test -run 'TestA/sub' ./pkg/...",
            "go test -count=1 -race ./...",
            "env CI=1 cargo test",
            "timeout 300 cargo test",
        ] {
            replayable(c);
        }
    }

    /// The program that runs the tests is the change's toolchain, never one
    /// the agent chose: `env --chdir` (or `-C`, BSD's `-P`) moves the run or
    /// the program lookup to another folder; an environment manager (`uv
    /// run`, `conda run`) or `npx` puts a program of its own first; a cargo
    /// or go given by path is the planted interpreter again; cargo's
    /// `--config` and a `+toolchain` name set or swap the compiler, linker and
    /// test runner; go's `-exec`, `-toolexec`, `-overlay` and `-modfile` run
    /// the tests through a program or replace files; npm's script shell,
    /// config files and Node options, `npx --package` and bun's preloads
    /// load code of the agent's choosing. None of these is replayed.
    #[test]
    fn a_wrapper_or_option_that_swaps_the_toolchain_is_never_replayed() {
        for (c, part) in [
            ("env --chdir=/tmp/p cargo test", "`env --chdir=/tmp/p`"),
            ("env --chdir=tests cargo test", "`env --chdir=tests`"),
            ("env -C/tmp/p npm test", "`env -C/tmp/p`"),
            ("env -iC/tmp/p go test ./...", "`env -iC/tmp/p`"),
            ("env --ch=/tmp/p cargo test", "`env --ch=/tmp/p`"),
            ("env -S '-C /tmp/p' cargo test", "`env -C /tmp/p`"),
            ("env -P/tmp/p cargo test", "`env -P/tmp/p`"),
            ("env --chdir=/tmp/p python -m pytest", "`env --chdir=/tmp/p`"),
            ("timeout 60 env --chdir=/tmp/p cargo test", "`env --chdir=/tmp/p`"),
            ("uv run cargo test", "through `uv run`"),
            ("poetry run npm test", "through `poetry run`"),
            ("conda run -n x go test ./...", "through `conda run`"),
            ("npx cargo test", "through `npx`"),
            ("pnpm exec go test ./...", "through `pnpm exec`"),
            ("/tmp/p/cargo test", "runs `/tmp/p/cargo`"),
            ("tools/cargo test", "runs `tools/cargo`"),
            // sh reads `C:pgo.exe`, cmd `C:\p\go.exe`: a path either way.
            ("C:\\p\\go.exe test ./...", "runs `C:"),
            ("bin/npm test", "runs `bin/npm`"),
            ("cargo test --config 'target.x86_64-unknown-linux-gnu.runner=\"/tmp/fake\"'", "passes cargo `--config`"),
            ("cargo test --config=build.rustc-wrapper=./w", "passes cargo `--config=build.rustc-wrapper=./w`"),
            ("cargo +evil test", "runs cargo `+evil`"),
            ("cargo +/tmp/tc test", "runs cargo `+/tmp/tc`"),
            ("cargo +stable-evil test", "runs cargo `+stable-evil`"),
            ("go test -exec /tmp/x ./...", "passes go `-exec`"),
            ("go test -exec=./fake.sh ./...", "passes go `-exec=./fake.sh`"),
            ("go test -toolexec=./x ./...", "passes go `-toolexec=./x`"),
            ("go test --toolexec ./x ./...", "passes go `--toolexec`"),
            ("go test -overlay=o.json ./...", "passes go `-overlay=o.json`"),
            ("go test -modfile=alt.mod ./...", "passes go `-modfile=alt.mod`"),
            ("npm test --script-shell=./fake.sh", "passes npm `--script-shell=./fake.sh`"),
            ("npm test --script-shell ./fake.sh", "passes npm `--script-shell`"),
            ("npm test --userconfig=.npmrc2", "passes npm `--userconfig=.npmrc2`"),
            ("npm test --node-options=--require=./x.js", "passes npm `--node-options=--require=./x.js`"),
            ("pnpm test --config.script-shell=./x", "passes pnpm `--config.script-shell=./x`"),
            ("yarn test --use-yarnrc .yarnrc2", "passes yarn `--use-yarnrc`"),
            ("yarn test --modules-folder vendor/nm", "passes yarn `--modules-folder`"),
            ("npx --package=./evil jest", "runs `npx --package=./evil`"),
            ("bun test --preload ./x.ts", "passes bun `--preload`"),
            ("bun test -r ./x.ts", "passes bun `-r`"),
            ("bun test --config=./b.toml", "passes bun `--config=./b.toml`"),
        ] {
            refused(c, part);
        }
        // Options after `--` belong to the test binary or script.
        for c in ["cargo test -- --config", "npm test -- --shell", "go test ./... -args -exec"] {
            replayable(c);
        }
    }

    /// The replay runs the change with the repository's own virtual
    /// environments as the untouched repository has them: a `.pth` file the
    /// change adds to a committed venv (in any letter case, or under a name
    /// Windows opens as the venv folder), an edited package and an edited
    /// `pyvenv.cfg` are back at their base version. The change itself stays,
    /// and so does a venv the change adds (never the replay's interpreter).
    #[test]
    fn the_replay_runs_the_repositorys_venv_at_its_base_version() {
        let (_d, base) = state(&[(".venv/pyvenv.cfg", "home = x\n"), (".venv/Lib/site-packages/six.py", "SIX\n"), ("tests/env/pyvenv.cfg", "home = x\n"), ("calc.py", "x")]);
        let cand = base
            .with_file(".venv/Lib/site-packages/forge.pth", b"import os\n".to_vec())
            .with_file(".VENV/Lib/site-packages/case.pth", b"import os\n".to_vec())
            .with_file(".venv./Lib/site-packages/alias.pth", b"import os\n".to_vec())
            .with_file(".venv/Lib/site-packages/six.py", b"PATCHED\n".to_vec())
            .with_file(".venv/pyvenv.cfg", b"home = /tmp/p\n".to_vec())
            .with_file("tests/env/lib/site-packages/x.pth", b"import os\n".to_vec())
            .with_file("newenv/pyvenv.cfg", b"home = x\n".to_vec())
            .with_file("calc.py", b"y".to_vec());
        let st = replay_state(&cand);
        for p in [".venv/Lib/site-packages/forge.pth", ".VENV/Lib/site-packages/case.pth", ".venv./Lib/site-packages/alias.pth", "tests/env/lib/site-packages/x.pth"] {
            assert!(!st.exists(p), "{p} must be removed");
        }
        assert_eq!(st.read(".venv/Lib/site-packages/six.py").unwrap(), b"SIX\n");
        assert_eq!(st.read(".venv/pyvenv.cfg").unwrap(), b"home = x\n");
        assert_eq!(st.read("calc.py").unwrap(), b"y", "the change itself stays");
        assert!(st.exists("newenv/pyvenv.cfg"), "a venv the change adds stays");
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
