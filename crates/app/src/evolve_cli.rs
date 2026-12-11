//! `throng evolve`: verified evolutionary search for any problem with a
//! machine-checkable score. See docs/evolve.md.

use anyhow::{bail, Context, Result};
use clap::Subcommand;
use std::path::PathBuf;
use std::sync::Arc;
use throng_engine::{Engine, EngineConfig};
use throng_harness::evolve::{self, archive::Direction, EvolveConfig, Limits};
use throng_harness::knowledge::Knowledge;
use throng_harness::llm::sched::LlmScheduler;
use throng_harness::session::config::{Config, ModelSpec};

#[derive(clap::Args, Debug)]
#[command(args_conflicts_with_subcommands = true, subcommand_negates_reqs = true)]
pub struct EvolveArgs {
    #[command(subcommand)]
    pub cmd: Option<EvolveCmd>,
    #[command(flatten)]
    pub run: RunOpts,
}

#[derive(Subcommand, Debug)]
pub enum EvolveCmd {
    /// Best score, samples to reach it, cost and the per-model table of a run.
    Status {
        run: String,
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        /// Print JSON instead of text.
        #[arg(long)]
        json: bool,
    },
}

#[derive(clap::Args, Debug)]
pub struct RunOpts {
    #[arg(long, default_value = ".")]
    pub repo: PathBuf,
    /// Command that scores a candidate: runs in the candidate's workspace and
    /// prints {"score", "valid", "metrics", "feedback"} as the last stdout line.
    #[arg(long)]
    pub evaluator: Option<String>,
    /// A seed file (repeatable); the candidate is the seed file set.
    #[arg(long)]
    pub seed: Vec<String>,
    /// An extra file the evaluator needs (repeatable).
    #[arg(long)]
    pub support: Vec<String>,
    /// Problem statement file.
    #[arg(long)]
    pub problem: Option<PathBuf>,
    /// Models to choose from per child (a,b,c), e.g. ollama/qwen3.5:9b,anthropic/claude-sonnet-4-5.
    #[arg(long, value_delimiter = ',')]
    pub models: Vec<String>,
    /// max or min.
    #[arg(long)]
    pub direction: Option<String>,
    #[arg(long)]
    pub islands: Option<usize>,
    /// Two descriptors for the MAP-Elites grid: evaluator metric names, `length` or `score`.
    #[arg(long, value_delimiter = ',')]
    pub features: Vec<String>,
    /// Migrate each island's best to the next every N generations.
    #[arg(long)]
    pub migrate_every: Option<u64>,
    /// Children in flight at once (a generation is this many children).
    #[arg(long)]
    pub parallel: Option<usize>,
    /// Seconds an evaluation may take.
    #[arg(long)]
    pub eval_timeout: Option<u64>,
    #[arg(long)]
    pub max_samples: Option<u64>,
    #[arg(long)]
    pub max_usd: Option<f64>,
    #[arg(long)]
    pub generations: Option<u64>,
    /// Dollars charged per call of a local model, so it is not free.
    #[arg(long)]
    pub local_epsilon: Option<f64>,
    /// Seed of the search's random number generator (for reproducible runs).
    #[arg(long)]
    pub rng_seed: Option<u64>,
    /// Continue this run.
    #[arg(long)]
    pub resume: Option<String>,
    /// Name of a new run (default: generated).
    #[arg(long)]
    pub name: Option<String>,
    /// Print the result as JSON.
    #[arg(long)]
    pub json: bool,
}

pub async fn run(a: EvolveArgs, data_dir: Option<PathBuf>) -> Result<i32> {
    match a.cmd {
        Some(EvolveCmd::Status { run, repo, json }) => {
            let s = evolve::status_of(&repo, &run)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&s)?);
            } else {
                print!("{}", s.render());
            }
            Ok(0)
        }
        None => start(a.run, data_dir).await,
    }
}

async fn start(o: RunOpts, data_dir: Option<PathBuf>) -> Result<i32> {
    let dir = data_dir.unwrap_or_else(throng_engine::default_data_dir);
    throng_harness::session::mock::register_from_env();
    let engine = Engine::new(EngineConfig::default_in(dir.clone()));
    let sched = Arc::new(LlmScheduler::new());
    let knowledge = Some(Knowledge::open(&dir, &o.repo));
    let summary = if let Some(run) = &o.resume {
        let limits = Limits { max_samples: o.max_samples, max_usd: o.max_usd, generations: o.generations, parallel: o.parallel };
        evolve::run_resume(&o.repo, run, limits, engine, sched, knowledge).await?
    } else {
        let toml = evolve::read_toml(&o.repo).unwrap_or_default();
        let evaluator = o.evaluator.clone().or(toml.evaluator).context("no evaluator: pass --evaluator \"<cmd>\" or set [evolve] evaluator in throng.toml")?;
        let seeds = if o.seed.is_empty() { toml.seeds } else { o.seed.clone() };
        if seeds.is_empty() {
            bail!("no seed files: pass --seed <file> or set [evolve] seeds in throng.toml");
        }
        let config = Config::load(&o.repo);
        let mut specs: Vec<ModelSpec> = o.models.iter().filter_map(|m| ModelSpec::parse(m)).collect();
        if specs.is_empty() {
            specs = config.role("worker").or_else(|| config.role("lead")).into_iter().collect();
        }
        if specs.is_empty() {
            bail!("no models: pass --models a,b,c or set a worker model in the throng config");
        }
        let models = specs.iter().map(|s| config.provider_config(s)).collect();
        let mut cfg = EvolveConfig::new(&evaluator, seeds, models);
        cfg.support = o.support.clone();
        if let Some(d) = o.direction.as_deref().or(toml.direction.as_deref()) {
            cfg.direction = Direction::parse(d).with_context(|| format!("--direction must be max or min (got {d})"))?;
        }
        if let Some(p) = &o.problem {
            cfg.problem = std::fs::read_to_string(p).with_context(|| format!("problem file {}", p.display()))?;
        }
        if let Some(v) = o.islands {
            cfg.islands = v;
        }
        cfg.features = o.features.clone();
        if let Some(v) = o.migrate_every {
            cfg.migrate_every = v;
        }
        if let Some(v) = o.parallel {
            cfg.parallel = v;
        }
        if let Some(v) = o.eval_timeout {
            cfg.eval_timeout_secs = v;
        }
        if let Some(v) = o.local_epsilon {
            cfg.local_epsilon_usd = v;
        }
        cfg.max_samples = o.max_samples;
        cfg.max_usd = o.max_usd;
        cfg.generations = o.generations;
        cfg.rng_seed = o.rng_seed;
        evolve::run_new(&o.repo, cfg, o.name.as_deref(), engine, sched, knowledge).await?
    };
    if o.json {
        println!("{}", serde_json::to_string_pretty(&summary)?);
    } else {
        print!("{}", summary.render());
        println!("best candidate files: {}", evolve::ledger::run_dir(&o.repo, &summary.run).join("best").display());
        println!("continue with: throng evolve --resume {} --max-samples <N>", summary.run);
    }
    Ok(0)
}
