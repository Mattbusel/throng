//! The Executor: runs planned actions (at most `max_parallel` at once) and
//! records start/end, outputs and cost. Swarm and evolve go through a
//! `Backend` (default: the `throng` binary, which owns the swarm and evolve
//! runners and integrates only verified results); commands run in the shell;
//! research goes through a `ModelLane` and must cite sources.

use super::planner::{forbidden, Action, ActionKind};
use super::scoreboard::run_shell;
use super::spec::Constraint;
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

/// Runs swarm goals and evolve searches on the workspace.
pub trait Backend: Send + Sync {
    fn swarm(&self, workspace: &Path, goal: &str) -> Result<String>;
    fn evolve(&self, workspace: &Path, problem: &str, evaluator: &str, seed: &[String]) -> Result<String>;
}

/// A model lane for research briefs.
pub trait ModelLane: Send + Sync {
    fn ask(&self, brief: &str) -> Result<String>;
}

/// No model configured: research actions fail loudly.
pub struct NoModel;
impl ModelLane for NoModel {
    fn ask(&self, _: &str) -> Result<String> {
        bail!("no model lane configured for research actions")
    }
}

/// Invokes `throng run` / `throng evolve` as subprocesses.
pub struct ProcessBackend {
    pub exe: PathBuf,
}

impl ProcessBackend {
    pub fn current() -> Result<ProcessBackend> {
        Ok(ProcessBackend { exe: std::env::current_exe().context("locate the throng executable")? })
    }
    fn go(&self, args: &[String]) -> Result<String> {
        let o = Command::new(&self.exe).args(args).stdin(Stdio::null()).output().with_context(|| format!("spawn {}", self.exe.display()))?;
        let out = format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
        if !o.status.success() {
            bail!("exit {}: {}", o.status.code().unwrap_or(-1), tail(&out, 400));
        }
        Ok(out)
    }
}

impl Backend for ProcessBackend {
    fn swarm(&self, ws: &Path, goal: &str) -> Result<String> {
        self.go(&["run".into(), "--repo".into(), ws.display().to_string(), "--goal".into(), goal.into()])
    }
    fn evolve(&self, ws: &Path, problem: &str, evaluator: &str, seed: &[String]) -> Result<String> {
        let mut a: Vec<String> = vec!["evolve".into(), "--repo".into(), ws.display().to_string()];
        if !problem.is_empty() {
            a.extend(["--problem".into(), problem.into()]);
        }
        if !evaluator.is_empty() {
            a.extend(["--evaluator".into(), evaluator.into()]);
        }
        for s in seed {
            a.extend(["--seed".into(), s.clone()]);
        }
        self.go(&a)
    }
}

pub fn tail(s: &str, n: usize) -> String {
    let t = s.trim();
    let c: Vec<char> = t.chars().collect();
    if c.len() <= n {
        t.to_string()
    } else {
        c[c.len() - n..].iter().collect()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ActionResult {
    pub id: String,
    pub kind: String,
    pub start: String,
    pub end: String,
    pub ok: bool,
    pub output: String,
    pub error: Option<String>,
    pub cost_usd: f64,
    pub seconds: f64,
}

/// A research answer must cite at least one source: a URL, a file path with a
/// line, or a bracketed reference like `[1]`.
pub fn cites_sources(answer: &str) -> bool {
    let re = regex::Regex::new(r"https?://\S+|\[\d+\]|\b[\w./\\-]+\.\w+:\d+").unwrap();
    re.is_match(answer)
}

pub struct Executor<'a> {
    pub workspace: PathBuf,
    pub constraints: Vec<Constraint>,
    pub max_parallel: usize,
    pub backend: &'a dyn Backend,
    pub model: &'a dyn ModelLane,
    /// Cap on a command's run time.
    pub command_timeout: Duration,
}

impl<'a> Executor<'a> {
    pub fn run_one(&self, a: &Action) -> ActionResult {
        let start = super::now_rfc3339();
        let t0 = std::time::Instant::now();
        let r = self.dispatch(a);
        let (ok, output, error) = match r {
            Ok(o) => (true, o, None),
            Err(e) => (false, String::new(), Some(format!("{e:#}"))),
        };
        let cost_usd = if ok { a.est_usd } else { 0.0 };
        ActionResult { id: a.id.clone(), kind: a.kind.label().into(), start, end: super::now_rfc3339(), ok, output: tail(&output, 4000), error, cost_usd, seconds: t0.elapsed().as_secs_f64() }
    }

    fn dispatch(&self, a: &Action) -> Result<String> {
        // I11: a violation aborts the action even if it was scheduled.
        if let Some(w) = forbidden(&a.kind, &self.constraints) {
            bail!("aborted: {w}");
        }
        match &a.kind {
            ActionKind::Swarm { goal } => self.backend.swarm(&self.workspace, goal),
            ActionKind::Evolve { problem, evaluator, seed } => self.backend.evolve(&self.workspace, problem, evaluator, seed),
            ActionKind::Command { cmd } | ActionKind::Formal { cmd } => run_shell(cmd, &self.workspace, self.command_timeout),
            ActionKind::Research { brief } => {
                let ans = self.model.ask(brief)?;
                if !cites_sources(&ans) {
                    bail!("research answer cites no sources");
                }
                Ok(ans)
            }
        }
    }

    /// Run all actions, at most `max_parallel` at a time; results keep input order.
    pub fn run(&self, actions: &[Action]) -> Vec<ActionResult> {
        let mut out = Vec::new();
        for chunk in actions.chunks(self.max_parallel.max(1)) {
            let mut rs: Vec<ActionResult> = std::thread::scope(|s| {
                let hs: Vec<_> = chunk.iter().map(|a| s.spawn(move || self.run_one(a))).collect();
                hs.into_iter().map(|h| h.join().expect("action thread panicked")).collect()
            });
            out.append(&mut rs);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn citations_detected() {
        assert!(cites_sources("see https://x.test/a"));
        assert!(cites_sources("as shown [1]"));
        assert!(cites_sources("in src/a.rs:12"));
        assert!(!cites_sources("trust me"));
    }
}
