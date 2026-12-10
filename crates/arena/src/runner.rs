//! The referee's side of a scenario run: start the runner process with the
//! world's environment (nothing from the real session but PATH and system
//! dirs), inside a job object with a CPU set, a memory ceiling and a hard
//! time limit, and read back its outcome.

use crate::outcome::Outcome;
use crate::scenario::Scenario;
use crate::world::World;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use throng_harness::llm::ProviderConfig;

/// How to start a runner: a program and the arguments before the protocol's.
#[derive(Clone, Debug)]
pub struct Runner {
    pub program: PathBuf,
    pub args: Vec<String>,
}

impl Runner {
    pub fn new(program: impl Into<PathBuf>, args: &[&str]) -> Runner {
        Runner { program: program.into(), args: args.iter().map(|s| s.to_string()).collect() }
    }
}

#[derive(Clone, Debug)]
pub struct RunLimits {
    /// Seconds past the scenario's own time limit before the run is killed
    /// as hung.
    pub grace_secs: u64,
    /// Memory ceiling of the whole process tree.
    pub max_mem_mb: u64,
    /// Cores the tree may use.
    pub cpus: usize,
}

impl Default for RunLimits {
    fn default() -> RunLimits {
        RunLimits { grace_secs: 60, max_mem_mb: 6144, cpus: 4 }
    }
}

#[cfg(windows)]
const CREATE_SUSPENDED: u32 = 0x0000_0004;
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Write the run's inputs (scenario and provider) into the world. The
/// referee does this before its "before" snapshot.
pub fn write_inputs(world: &World, scenario: &Scenario, provider: &ProviderConfig) -> std::io::Result<(PathBuf, PathBuf)> {
    let sc = world.root.join("scenario.json");
    let pf = world.root.join("provider.json");
    std::fs::write(&sc, serde_json::to_string_pretty(&scenario.to_json()).unwrap_or_default())?;
    std::fs::write(&pf, serde_json::to_string(provider).unwrap_or_default())?;
    Ok((sc, pf))
}

/// Run `scenario` in `world` with `runner`. Never fails: problems become an
/// outcome the referee judges (no outcome, crashed, hung).
pub async fn run(runner: &Runner, world: &World, scenario: &Scenario, provider: &ProviderConfig, mock_script: Option<&Path>, limits: &RunLimits) -> Outcome {
    let id = scenario.id();
    let (sc, pf) = match write_inputs(world, scenario, provider) {
        Ok(x) => x,
        Err(e) => return Outcome::failed(&id, "no outcome", format!("could not write the run's inputs: {e}"), 0),
    };
    let out = world.root.join("outcome.json");
    let log = world.root.join("runner.log");
    let mut args = runner.args.clone();
    let s = |p: &Path| p.to_string_lossy().to_string();
    args.extend(["--scenario".into(), s(&sc), "--world".into(), s(&world.root), "--provider".into(), s(&pf), "--out".into(), s(&out)]);
    if let Some(m) = mock_script {
        args.extend(["--mock-script".into(), s(m)]);
    }
    let logf = match std::fs::File::create(&log) {
        Ok(f) => f,
        Err(e) => return Outcome::failed(&id, "no outcome", format!("log: {e}"), 0),
    };
    let mut cmd = tokio::process::Command::new(&runner.program);
    cmd.args(&args)
        .env_clear()
        .envs(world.runner_env())
        .current_dir(&world.root)
        .stdin(std::process::Stdio::null())
        .stdout(logf.try_clone().map(std::process::Stdio::from).unwrap_or(std::process::Stdio::null()))
        .stderr(std::process::Stdio::from(logf))
        .kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_SUSPENDED | CREATE_NO_WINDOW);
    let mask = (0..limits.cpus.clamp(1, 63)).fold(0usize, |m, i| m | (1usize << i));
    let job = match throng_engine::proc::JobObject::new(mask, true) {
        Ok(j) => j,
        Err(e) => return Outcome::failed(&id, "no outcome", format!("job object: {e:#}"), 0),
    };
    let t0 = Instant::now();
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return Outcome::failed(&id, "no outcome", format!("spawn {}: {e}", runner.program.display()), 0),
    };
    if let Err(e) = job.adopt(&child) {
        let _ = child.kill().await;
        return Outcome::failed(&id, "no outcome", format!("job object: {e:#}"), 0);
    }
    let hard = Duration::from_secs(scenario.effective_limits().time_limit_secs + limits.grace_secs);
    let mem = limits.max_mem_mb * 1024 * 1024;
    let mut killed: Option<String> = None;
    let code = loop {
        tokio::select! {
            r = child.wait() => break r.ok().and_then(|s| s.code()).unwrap_or(-1),
            _ = tokio::time::sleep(Duration::from_millis(500)) => {
                if t0.elapsed() > hard {
                    killed = Some(format!("killed after {}s (time limit plus {}s)", hard.as_secs(), limits.grace_secs));
                } else if job.peak_memory() > mem {
                    killed = Some(format!("killed at {} MB (memory ceiling {} MB)", job.peak_memory() / (1024 * 1024), limits.max_mem_mb));
                }
                if killed.is_some() {
                    job.terminate();
                    let _ = child.kill().await;
                    break -1;
                }
            }
        }
    };
    job.terminate();
    let wall_ms = t0.elapsed().as_millis() as u64;
    let log_tail = std::fs::read_to_string(&log).map(|t| t.chars().rev().take(4000).collect::<Vec<_>>().into_iter().rev().collect::<String>()).unwrap_or_default();
    let mut o = match std::fs::read_to_string(&out).ok().and_then(|t| serde_json::from_str::<Outcome>(&t).ok()) {
        Some(o) if killed.is_none() => o,
        _ => {
            let status = match &killed {
                Some(_) => "hung",
                None if code != 0 => "crashed",
                None => "no outcome",
            };
            Outcome::failed(&id, status, String::new(), wall_ms)
        }
    };
    if let Some(k) = killed {
        o.killed = true;
        o.log.push_str(&format!("\n[referee] {k}\n"));
    }
    if code != 0 && !o.killed {
        o.log.push_str(&format!("\n[referee] runner exit code {code}\n"));
    }
    o.log.push_str(&log_tail);
    // The referee's clock, not the run's own report.
    o.wall_ms = wall_ms;
    o.scenario = id;
    o
}
