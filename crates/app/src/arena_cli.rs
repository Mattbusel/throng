//! `throng arena`: adversarial co-evolution (crates/arena). Built only with
//! the `arena` feature, which release builds leave off.

use anyhow::{anyhow, Result};
use std::path::{Path, PathBuf};
use throng_arena::blue::Surface;
use throng_arena::generation::{bench_set, Arena, ArenaConfig};
use throng_arena::runner::RunLimits;
use throng_arena::scenario::Limits;
use throng_arena::subject::SubjectSpec;
use throng_harness::llm::ProviderConfig;

#[derive(clap::Subcommand, Debug)]
pub enum ArenaCmd {
    /// Record the protected-set manifest (blake3 of the referee, catalog,
    /// archive format, sandbox, guard, redactor, CI and the `arena` feature
    /// flags) in the data dir. A person runs this; every generation checks it.
    Pin {
        #[arg(long, default_value = ".")]
        repo: PathBuf,
    },
    /// Run generations: red attacks, blue defends, the referee keeps what holds.
    Run(RunArgs),
    /// Per-generation metrics.
    Report {
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Archived scenarios and how the latest build does on them.
    Scenarios {
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        /// Only scenarios the latest judged build still fails.
        #[arg(long)]
        failing: bool,
        #[arg(long)]
        json: bool,
    },
    /// Re-run one archived scenario (same seed, same faults) on the retained head.
    Replay {
        id: String,
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        #[command(flatten)]
        model: ModelArgs,
    },
    /// Bring retained arena/gen-N branches into the repo as local branches,
    /// with a review note each. Nothing is merged or pushed.
    Promote {
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        #[arg(long)]
        generation: Option<u32>,
    },
    /// Print the scenario JSON Schema (fault catalog included).
    Schema,
    /// The scenario runner the arena starts (runner protocol).
    #[command(hide = true)]
    Exec {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
}

#[derive(clap::Args, Debug, Clone)]
pub struct ModelArgs {
    /// Provider for scenario runs: ollama, openai, anthropic, gemini, or a preset.
    #[arg(long, default_value = "ollama")]
    pub provider: String,
    #[arg(long, default_value = "qwen3.5:9b")]
    pub model: String,
    #[arg(long)]
    pub base_url: Option<String>,
}

impl ModelArgs {
    fn pc(&self) -> ProviderConfig {
        ProviderConfig { kind: self.provider.clone(), base_url: self.base_url.clone(), api_key: None, model: self.model.clone(), concurrency: Some(2), rpm: None, price_in: None, price_out: None }
    }
}

#[derive(clap::Args, Debug)]
pub struct RunArgs {
    #[arg(long, default_value = ".")]
    pub repo: PathBuf,
    #[arg(long, default_value_t = 2)]
    pub generations: u32,
    /// New scenarios red runs per generation.
    #[arg(long, default_value_t = 4)]
    pub scenarios: usize,
    /// Agents in blue's swarm.
    #[arg(long, default_value_t = 2)]
    pub blue_agents: usize,
    /// Stop when runs and blue have spent this many dollars (0: no limit).
    #[arg(long, default_value_t = 0.0)]
    pub budget_usd: f64,
    #[command(flatten)]
    pub model: ModelArgs,
    /// Blue's model (default: the same as the runs).
    #[arg(long)]
    pub blue_provider: Option<String>,
    #[arg(long)]
    pub blue_model: Option<String>,
    /// Also ask the model for scenarios (validated like every other proposal).
    #[arg(long)]
    pub red_model: bool,
    /// Fault kinds red may use, comma separated (default: the whole catalog).
    #[arg(long)]
    pub kinds: Option<String>,
    /// Tool steps per agent in a scenario run.
    #[arg(long, default_value_t = 8)]
    pub max_steps: u32,
    /// Seconds a scenario run may take.
    #[arg(long, default_value_t = 300)]
    pub time_limit: u64,
    /// Most agents per scenario.
    #[arg(long, default_value_t = 2)]
    pub max_agents: u8,
    /// Scenarios in the no-fault benchmark set (1-3).
    #[arg(long, default_value_t = 2)]
    pub bench: usize,
    /// Benchmark slowdown a patch may cause (0.03 = 3%).
    #[arg(long, default_value_t = 0.03)]
    pub tolerance: f64,
    #[arg(long, default_value_t = 1)]
    pub seed: u64,
    /// Tool steps per blue agent.
    #[arg(long, default_value_t = 16)]
    pub blue_steps: usize,
    /// Minutes blue's swarm may run per generation.
    #[arg(long, default_value_t = 20)]
    pub blue_minutes: u64,
    /// Cargo target dir for builds of the arena's copy (default: in the arena dir).
    #[arg(long)]
    pub target_dir: Option<PathBuf>,
    /// Memory ceiling of one scenario run, MB.
    #[arg(long, default_value_t = 6144)]
    pub max_mem_mb: u64,
    /// Compile processes per build (subject builds, test suites, blue's checks).
    #[arg(long, default_value_t = 3)]
    pub jobs: usize,
}

fn repo_root(repo: &Path) -> Result<PathBuf> {
    let r = throng_arena::subject::git(repo, &["rev-parse", "--show-toplevel"]).map_err(|e| anyhow!("{} is not in a git repository: {e:#}", repo.display()))?;
    Ok(PathBuf::from(r.trim()))
}

/// Runs before the async runtime starts (the runner builds its own).
pub fn exec(args: &[String]) -> i32 {
    let sandbox = throng_arena::sandbox::simulation();
    throng_arena::exec::main_with_args(args, sandbox.as_ref())
}

pub async fn run(cmd: ArenaCmd, data_dir: Option<PathBuf>) -> Result<i32> {
    let dd = data_dir.as_deref();
    match cmd {
        ArenaCmd::Exec { args } => Ok(exec(&args)),
        ArenaCmd::Schema => {
            println!("{}", serde_json::to_string_pretty(&throng_arena::scenario::schema())?);
            Ok(0)
        }
        ArenaCmd::Pin { repo } => {
            let root = repo_root(&repo)?;
            let path = throng_arena::manifest_path(dd, &root);
            let m = throng_arena::protect::pin(&root, &path)?;
            println!("pinned {} protected entries and {} fault-hook sites", m.hashes.len(), m.hook_sites.len());
            println!("manifest: {}", path.display());
            Ok(0)
        }
        ArenaCmd::Report { repo, json } => {
            let dir = throng_arena::arena_dir(dd, &repo_root(&repo)?);
            if json {
                println!("{}", serde_json::to_string_pretty(&throng_arena::report::report_json(&dir))?);
            } else {
                print!("{}", throng_arena::report::report_text(&dir));
            }
            Ok(0)
        }
        ArenaCmd::Scenarios { repo, failing, json } => {
            let dir = throng_arena::arena_dir(dd, &repo_root(&repo)?);
            if json {
                println!("{}", serde_json::to_string_pretty(&throng_arena::report::scenarios(&dir, failing))?);
            } else {
                print!("{}", throng_arena::report::scenarios_text(&dir, failing));
            }
            Ok(0)
        }
        ArenaCmd::Promote { repo, generation } => {
            let root = repo_root(&repo)?;
            let dir = throng_arena::arena_dir(dd, &root);
            for (b, note) in throng_arena::subject::promote(&root, &dir.join("repo"), &dir, generation)? {
                println!("{b}: local branch in {} (review note {})", root.display(), note.display());
            }
            Ok(0)
        }
        ArenaCmd::Replay { id, repo, model } => {
            let root = repo_root(&repo)?;
            let mut a = open(&root, dd, config_defaults(&root, dd, model.pc(), model.pc(), None))?;
            let j = a.replay(&id).await?;
            println!("{} {}: {}", j.scenario.id(), j.scenario.label(), throng_arena::generation::verdict_line(&j.verdict));
            for c in j.verdict.checks.iter().filter(|c| c.applies || !c.held) {
                println!("  {} {} {}{}", c.invariant, c.name, if c.held { "held" } else { "BROKE" }, if c.detail.is_empty() { String::new() } else { format!(": {}", c.detail) });
            }
            Ok(if j.verdict.passed { 0 } else { 3 })
        }
        ArenaCmd::Run(r) => {
            let root = repo_root(&r.repo)?;
            let mut blue = r.model.pc();
            if let Some(p) = &r.blue_provider {
                blue.kind = p.clone();
            }
            if let Some(m) = &r.blue_model {
                blue.model = m.clone();
            }
            let mut cfg = config_defaults(&root, dd, r.model.pc(), blue, r.target_dir.clone());
            cfg.generations = r.generations;
            cfg.scenarios = r.scenarios;
            cfg.blue_agents = r.blue_agents;
            cfg.budget_usd = r.budget_usd;
            cfg.red_model = r.red_model;
            cfg.red_kinds = r.kinds.as_ref().map(|k| k.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect());
            cfg.limits = Limits { max_steps: r.max_steps, time_limit_secs: r.time_limit, ..Limits::default() };
            cfg.max_agents = r.max_agents;
            cfg.bench = bench_set(r.bench.clamp(1, 3), &cfg.limits);
            cfg.tolerance = r.tolerance;
            cfg.seed = r.seed;
            cfg.blue_max_steps = r.blue_steps;
            cfg.blue_time_limit_secs = r.blue_minutes * 60;
            cfg.run_limits.max_mem_mb = r.max_mem_mb;
            cfg.subject.jobs = r.jobs.max(1);
            let mut a = open(&root, dd, cfg)?;
            let ms = a.run().await?;
            print!("{}", throng_arena::report::table(&ms));
            Ok(if ms.iter().any(|m| m.aborted.is_some()) { 3 } else { 0 })
        }
    }
}

fn config_defaults(root: &Path, dd: Option<&Path>, provider: ProviderConfig, blue: ProviderConfig, target: Option<PathBuf>) -> ArenaConfig {
    let dir = throng_arena::arena_dir(dd, root);
    let limits = Limits::default();
    ArenaConfig {
        manifest: throng_arena::manifest_path(dd, root),
        source: root.to_path_buf(),
        generations: 1,
        scenarios: 4,
        blue_agents: 2,
        budget_usd: 0.0,
        provider,
        blue_provider: blue,
        red_model: false,
        red_kinds: None,
        bench: bench_set(2, &limits),
        limits,
        max_agents: 2,
        subject: SubjectSpec::throng(target.unwrap_or_else(|| dir.join("target"))),
        surface: Surface::throng(),
        tolerance: 0.03,
        seed: 1,
        mock_script: None,
        run_limits: RunLimits::default(),
        blue_max_steps: 16,
        blue_time_limit_secs: 1200,
        max_failures: 4,
        arena_dir: dir,
    }
}

fn open(_root: &Path, _dd: Option<&Path>, cfg: ArenaConfig) -> Result<Arena> {
    let log: Box<dyn Fn(&str) + Send + Sync> = Box::new(|s: &str| {
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        eprintln!("[arena {:02}:{:02}:{:02} UTC] {s}", (t / 3600) % 24, (t / 60) % 60, t % 60);
    });
    Arena::open(cfg, throng_arena::sandbox::simulation(), log)
}
