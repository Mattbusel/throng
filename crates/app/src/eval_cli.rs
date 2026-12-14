//! `throng eval`: run arms over benchmark suites under matched budgets. See docs/eval.md.

use anyhow::{bail, Context, Result};
use clap::Subcommand;
use std::path::PathBuf;
use std::sync::Arc;
use throng_harness::eval::{self, ModelRef, RunConfig, Suite, SweepConfig};
use throng_harness::llm::build_provider;
use throng_harness::llm::sched::LlmScheduler;
use throng_harness::session::config::{Config, ModelSpec};

#[derive(Subcommand, Debug)]
pub enum EvalCmd {
    /// Run arms over a suite; rows already in results.jsonl are skipped.
    Run(Box<RunOpts>),
    /// Run one arm at several sizes k into <out>/k<k>/ and write sweep.json and sweep.md.
    Sweep(Box<SweepOpts>),
    /// Re-run the checker on a stored output and print pass and score as JSON.
    Rescore {
        #[arg(long)]
        suite: PathBuf,
        #[arg(long)]
        task: String,
        #[arg(long)]
        output: PathBuf,
    },
    /// Regenerate summary.md from results.jsonl.
    Report { out: PathBuf },
    /// Head-to-head table across several `eval run` output folders.
    Compare {
        #[arg(required = true)]
        outs: Vec<PathBuf>,
        /// Also write the markdown to this file.
        #[arg(long)]
        write: Option<PathBuf>,
    },
}

#[derive(clap::Args, Debug)]
pub struct RunOpts {
    /// single, sc:<k>, bon:<k>, agent[:<max_turns>], sc-agent:<k>,
    /// ladder[:<max_turns>], ladder-stress[:<max_turns>], refute:<k>, claims:<k> or collective:<k> (repeatable).
    #[arg(long = "arm", required = true)]
    arms: Vec<String>,
    #[command(flatten)]
    common: CommonOpts,
}

#[derive(clap::Args, Debug)]
pub struct SweepOpts {
    /// An arm with {k} in it, e.g. sc-agent:{k}.
    #[arg(long)]
    arm_template: String,
    /// The sizes to run, e.g. 1,2,4,8,16.
    #[arg(long = "k", value_delimiter = ',', required = true)]
    ks: Vec<u64>,
    /// Dollars per session: the run at size k gets k times this per task.
    #[arg(long, conflicts_with = "budget_usd")]
    budget_usd_per_session: Option<f64>,
    #[command(flatten)]
    common: CommonOpts,
}

#[derive(clap::Args, Debug)]
pub struct CommonOpts {
    /// Folder with suite.toml and tasks.jsonl.
    #[arg(long)]
    suite: PathBuf,
    /// Models every arm gets, e.g. ollama/qwen3.5:9b,claude-code/haiku.
    #[arg(long, value_delimiter = ',', required = true)]
    models: Vec<String>,
    /// Reasoning effort (low, medium, high, xhigh, max) for every claude-code
    /// model in --models without its own `@level` suffix (default: THRONG_CLAUDE_EFFORT).
    #[arg(long)]
    effort: Option<String>,
    #[arg(long, default_value_t = 1)]
    trials: u64,
    /// Model calls allowed per arm, task and trial.
    #[arg(long)]
    budget_calls: Option<u64>,
    /// Tokens allowed per arm, task and trial.
    #[arg(long)]
    budget_tokens: Option<u64>,
    /// List-price dollars per arm, task and trial: no call or session starts
    /// once this much is spent.
    #[arg(long)]
    budget_usd: Option<f64>,
    /// Model that judges answer equivalence (default: the cheapest of --models).
    #[arg(long)]
    cluster_model: Option<String>,
    /// Wall-clock cap of one agent session, in seconds.
    #[arg(long, default_value_t = eval::agent::SESSION_TIMEOUT_S)]
    session_timeout_s: u64,
    /// Only the first N tasks.
    #[arg(long)]
    limit: Option<usize>,
    /// Only these task ids.
    #[arg(long, value_delimiter = ',')]
    tasks: Vec<String>,
    /// Concurrency per provider (default: ollama 1, claude-code 2, others 4).
    #[arg(long)]
    parallel: Option<usize>,
    /// Output folder (default: .throng/eval/<suite name>, plus -sweep for a sweep).
    #[arg(long)]
    out: Option<PathBuf>,
    #[arg(long, default_value_t = 0)]
    seed: u64,
    /// Output token cap of one request.
    #[arg(long, default_value_t = 8192)]
    max_output_tokens: u32,
    /// Decision record that unlocks a split = "test" suite.
    #[arg(long, requires = "decide_slug")]
    decision: Option<String>,
    /// The `throng decide` slug of that record.
    #[arg(long, requires = "decision")]
    decide_slug: Option<String>,
    /// Project folder holding .throng/decide.
    #[arg(long, default_value = ".")]
    root: PathBuf,
    /// Continue the run in the same --out; lets a test suite take --tasks or --limit.
    #[arg(long)]
    resume: bool,
}

fn default_concurrency(provider: &str) -> usize {
    match provider {
        "ollama" => 1,
        "claude-code" => 2,
        _ => 4,
    }
}

pub async fn run(cmd: EvalCmd) -> Result<i32> {
    match cmd {
        EvalCmd::Run(o) => start(*o).await,
        EvalCmd::Sweep(o) => start_sweep(*o).await,
        EvalCmd::Rescore { suite, task, output } => {
            let v = eval::rescore(&suite, &task, &output).await?;
            println!("{}", serde_json::json!({ "pass": v.pass, "score": v.score }));
            Ok(0)
        }
        EvalCmd::Report { out } => {
            if !out.join("results.jsonl").is_file() {
                bail!("no results.jsonl in {}", out.display());
            }
            print!("{}", eval::report::write(&out)?);
            Ok(0)
        }
        EvalCmd::Compare { outs, write } => {
            let md = eval::report::compare(&outs)?;
            if let Some(w) = write {
                std::fs::write(&w, &md).with_context(|| w.display().to_string())?;
            }
            print!("{md}");
            Ok(0)
        }
    }
}

/// The model name with its effective effort spelled out: `opus` becomes
/// `opus@high` under `--effort high` or THRONG_CLAUDE_EFFORT. Only claude-code
/// has an effort setting; any other provider refuses a suffix.
pub fn effective_model(spec: &ModelSpec, default: Option<&str>) -> std::result::Result<String, String> {
    use throng_harness::claude_code::{parse_effort, resolve_effort, split_effort};
    if spec.provider != "claude-code" {
        if let Some((_, lvl)) = spec.model.rsplit_once('@') {
            if parse_effort(lvl).is_ok() {
                return Err(format!("{} has no effort setting; only claude-code models take an @{} suffix", spec.provider, lvl.trim()));
            }
        }
        return Ok(spec.model.clone());
    }
    let (base, own) = split_effort(&spec.model)?;
    let level = match (own, default) {
        (Some(l), _) => Some(l),
        (None, Some(d)) => Some(parse_effort(d)?),
        (None, None) => resolve_effort(&base)?.1,
    };
    Ok(level.map_or(base.clone(), |l| format!("{base}@{l}")))
}

/// Scheduler lanes, models and the run configuration of the shared options.
fn prepare(o: CommonOpts, arms: Vec<String>, default_out: &str) -> Result<(RunConfig, Arc<LlmScheduler>, Vec<ModelRef>)> {
    throng_harness::session::mock::register_from_env();
    let config = Config::load(&std::env::current_dir()?);
    let sched = Arc::new(LlmScheduler::new());
    let mut models = Vec::new();
    let mut in_flight = 1;
    for m in o.models.iter().chain(&o.cluster_model) {
        let mut spec = ModelSpec::parse(m).with_context(|| format!("not a model: '{m}'"))?;
        spec.model = effective_model(&spec, o.effort.as_deref()).map_err(|e| anyhow::anyhow!("{m}: {e}"))?;
        let cfg = config.provider_config(&spec);
        let concurrency = o.parallel.unwrap_or_else(|| default_concurrency(&spec.provider)).max(1);
        in_flight = in_flight.max(concurrency);
        if sched.lane(&spec.provider).is_none() {
            sched.add_lane(&spec.provider, build_provider(&cfg)?, concurrency, cfg.rpm);
        }
        let num_ctx = config.provider(&spec.provider).num_ctx.or_else(|| spec.is_local().then_some(16_384));
        models.push(ModelRef { label: spec.label(), lane: spec.provider.clone(), model: spec.model.clone(), num_ctx });
    }
    // The judge was set up last, after the arms' models.
    let cluster_model = if o.cluster_model.is_some() { models.pop() } else { None };
    let out = match o.out {
        Some(out) => out,
        None => PathBuf::from(".throng").join("eval").join(Suite::load(&o.suite)?.meta.name + default_out),
    };
    let cfg = RunConfig {
        suite: o.suite,
        arms,
        trials: o.trials,
        budget_calls: o.budget_calls,
        budget_tokens: o.budget_tokens,
        limit: o.limit,
        tasks: o.tasks,
        parallel: in_flight,
        out,
        seed: o.seed,
        max_output_tokens: o.max_output_tokens,
        budget_usd: o.budget_usd,
        cluster_model,
        session_timeout_s: o.session_timeout_s,
        root: o.root,
        decision: o.decision,
        decide_slug: o.decide_slug,
        resume: o.resume,
    };
    Ok((cfg, sched, models))
}

async fn start(o: RunOpts) -> Result<i32> {
    let (cfg, sched, models) = prepare(o.common, o.arms, "")?;
    let out = cfg.out.clone();
    let r = eval::run(cfg, sched, models).await?;
    print!("{}", std::fs::read_to_string(out.join("summary.md"))?);
    println!("\n{} row(s) written, {} already done, {} failed; results in {}", r.written, r.skipped, r.errors.len(), out.display());
    for e in r.errors.iter().take(5) {
        eprintln!("throng eval: {e}");
    }
    Ok(if r.errors.is_empty() { 0 } else { 1 })
}

async fn start_sweep(o: SweepOpts) -> Result<i32> {
    let (base, sched, models) = prepare(o.common, vec![], "-sweep")?;
    let out = base.out.clone();
    let cfg = SweepConfig { base, arm_template: o.arm_template, ks: o.ks, budget_usd_per_session: o.budget_usd_per_session };
    let r = eval::sweep(cfg, sched, models).await?;
    print!("{}", std::fs::read_to_string(out.join("sweep.md"))?);
    println!("\nresults in {}; {} failed run(s)", out.display(), r.errors.len());
    for e in r.errors.iter().take(5) {
        eprintln!("throng eval: {e}");
    }
    Ok(if r.errors.is_empty() { 0 } else { 1 })
}
