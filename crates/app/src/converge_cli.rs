//! `throng converge`: run a Converger on a repository (docs/converge.md).

use anyhow::Result;
use clap::Args;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use throng_harness::converge::{delegate::ThrongAgent, reasoner::ProviderReasoner, reality::Status, Config, Converger};

#[derive(Args, Debug, Clone)]
pub struct ConvergeArgs {
    /// Repository the agents modify (the observed world). Changed in place.
    #[arg(long)]
    pub repo: PathBuf,
    /// The terminal objective (immutable for the run).
    #[arg(long)]
    pub objective: String,
    /// Terminal probe: shell command whose test results measure the objective.
    #[arg(long)]
    pub probe: String,
    /// Where the run's ledger, state and forks live (default: the throng data dir).
    #[arg(long)]
    pub state: Option<PathBuf>,
    /// Provider for the Converger's reasoning core and its agents.
    #[arg(long, default_value = "claude-code")]
    pub provider: String,
    /// Model for both (interchangeable; Haiku by default).
    #[arg(long, default_value = "haiku")]
    pub model: String,
    /// Agents per delegated experiment.
    #[arg(long, default_value_t = 1)]
    pub agents: usize,
    /// Experiments run concurrently per iteration.
    #[arg(long, default_value_t = 2)]
    pub parallel: usize,
    #[arg(long, default_value_t = 3)]
    pub counterfactuals: usize,
    #[arg(long, default_value_t = 6)]
    pub max_iterations: u32,
    #[arg(long, default_value_t = 4_000_000)]
    pub max_tokens: u64,
    #[arg(long, default_value_t = 2.0)]
    pub max_usd: f64,
    #[arg(long, default_value_t = 40.0)]
    pub max_minutes: f64,
    /// Python interpreter for probes.
    #[arg(long, default_value = "python")]
    pub python: String,
    /// Ablation: no counterfactual construction (plan tasks from the objective).
    #[arg(long)]
    pub no_counterfactuals: bool,
    /// Ablation: the causal model is built once and never mutated.
    #[arg(long)]
    pub no_mutation: bool,
    /// Ablation: no empirical feedback (open loop, results adopted unmeasured).
    #[arg(long)]
    pub no_feedback: bool,
    /// Command run in the repo after each iteration (env CONVERGE_EXPERIMENTS).
    #[arg(long)]
    pub world_hook: Option<String>,
    /// Max steps per agent.
    #[arg(long)]
    pub max_steps: Option<usize>,
    /// Paths agents may not change (repeatable; default tests/).
    #[arg(long)]
    pub protect: Vec<String>,
    /// Resume the run recorded in --state if its terminal objective matches.
    #[arg(long)]
    pub resume: bool,
    /// Print the final state as JSON.
    #[arg(long)]
    pub json: bool,
}

pub async fn run(a: ConvergeArgs, data_dir: Option<PathBuf>) -> Result<i32> {
    let repo = a.repo.canonicalize()?;
    let state = match a.state.clone() {
        Some(s) => s,
        None => {
            let base = data_dir.unwrap_or_else(|| dirs_base().join("throng"));
            base.join("converge").join(format!("{}-{}", repo.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default(), std::process::id()))
        }
    };
    let mut cfg = Config::new(&a.objective, &a.probe, &repo, &state);
    cfg.python = a.python.clone();
    cfg.max_iterations = a.max_iterations;
    cfg.max_tokens = a.max_tokens;
    cfg.max_usd = a.max_usd;
    cfg.max_minutes = a.max_minutes;
    cfg.parallel = a.parallel.max(1);
    cfg.counterfactuals = a.counterfactuals.max(1);
    cfg.ablate_counterfactuals = a.no_counterfactuals;
    cfg.ablate_mutation = a.no_mutation;
    cfg.ablate_feedback = a.no_feedback;
    cfg.world_hook = a.world_hook.clone();
    cfg.resume = a.resume;
    if !a.protect.is_empty() {
        cfg.protect = a.protect.clone();
    }
    let pc = throng_harness::llm::ProviderConfig { kind: a.provider.clone(), base_url: None, api_key: None, model: a.model.clone(), concurrency: None, rpm: None, price_in: None, price_out: None };
    let reasoner = Arc::new(ProviderReasoner { provider: throng_harness::llm::build_provider(&pc)?, model: a.model.clone() });
    let delegate = Arc::new(ThrongAgent { exe: std::env::current_exe()?, provider: a.provider.clone(), model: a.model.clone(), agents: a.agents, max_steps: a.max_steps, timeout: Duration::from_secs((a.max_minutes * 60.0) as u64), extra: vec![] });
    eprintln!("throng converge  {}  reasoner {}/{}  agents {}/{} x{}  state {}", cfg.arch(), a.provider, a.model, a.provider, a.model, a.agents, state.display());
    let c = Converger { cfg, reasoner, delegate, log: Arc::new(|s: &str| eprintln!("  {s}")) };
    let s = c.run().await?;
    let (r, n) = s.accuracy();
    let live = s.counterfactuals.values().filter(|c| c.status == Status::Live).count();
    let refuted = s.variables.values().filter(|v| v.status == Status::Refuted).count();
    if a.json {
        println!("{}", serde_json::to_string_pretty(&serde_json::json!({
            "run": s.run_id, "stop": s.stop, "distance": s.distance(), "terminal_satisfied": s.observed.terminal.satisfied(),
            "passed": s.observed.terminal.passed, "failed": s.observed.terminal.failed, "iterations": s.iteration,
            "trajectory": s.trajectory, "usage": s.usage, "tokens": s.usage.tokens(), "prediction_accuracy": [r, n],
            "counterfactuals_live": live, "variables_refuted": refuted, "drifts": s.drifts, "state": state,
        }))?);
    } else {
        println!("stop       {}", s.stop.clone().unwrap_or_default());
        println!("distance   {:.3}  terminal {} passed, {} failed", s.distance(), s.observed.terminal.passed, s.observed.terminal.failed);
        println!("trajectory {}", s.trajectory.iter().map(|d| format!("{d:.2}")).collect::<Vec<_>>().join(" -> "));
        println!("causal     {} live counterfactual(s), {} variable(s) refuted, predictions {r}/{n} right, {} drift(s)", live, refuted, s.drifts);
        println!("spend      {} reasoner call(s), {} agent run(s), {} tokens, ${:.4}, {:.0} s", s.usage.reasoner_calls, s.usage.agent_runs, s.usage.tokens(), s.usage.usd, s.usage.seconds);
        println!("ledger     {}", state.join("ledger.jsonl").display());
    }
    Ok(if s.observed.terminal.satisfied() { 0 } else { 1 })
}

fn dirs_base() -> PathBuf {
    std::env::var_os("LOCALAPPDATA").or_else(|| std::env::var_os("XDG_DATA_HOME")).map(PathBuf::from).unwrap_or_else(|| std::env::temp_dir())
}
