//! `throng objective`: init / measure / status. See docs/objective.md.

use anyhow::Result;
use clap::Subcommand;
use std::path::PathBuf;
use throng_harness::objective::{self, Constraint, Spec, VictoryModel};

#[derive(Subcommand, Debug)]
pub enum ObjectiveCmd {
    /// Write a new objective spec and print its slug.
    Init {
        /// The objective in plain language.
        objective: String,
        /// RFC3339 deadline.
        #[arg(long)]
        deadline: Option<String>,
        /// A source file or URL (repeatable).
        #[arg(long = "source")]
        source: Vec<String>,
        /// A constraint k=v (forbid, budget_usd, max_parallel, max_hours, custom).
        #[arg(long = "constraint")]
        constraint: Vec<String>,
        /// Workspace repository path.
        #[arg(long, default_value = ".")]
        workspace: PathBuf,
        /// Project root holding .throng/objectives.
        #[arg(long, default_value = ".")]
        repo: PathBuf,
    },
    /// Run every measure command and append to the scoreboard.
    Measure {
        #[arg(long)]
        slug: Option<String>,
        #[arg(long, default_value = ".")]
        repo: PathBuf,
    },
    /// Target / current / ceiling / met / near-ceiling table.
    Status {
        #[arg(long)]
        slug: Option<String>,
        #[arg(long)]
        json: bool,
        #[arg(long, default_value = ".")]
        repo: PathBuf,
    },
    /// Run the Strategist: read the sources and write the VictoryModel.
    Plan {
        #[arg(long)]
        slug: Option<String>,
        /// Model lane as provider:model (default: the spec's first model, else claude-code).
        #[arg(long)]
        model: Option<String>,
        #[arg(long, default_value = ".")]
        repo: PathBuf,
    },
    /// Run one Critic pass and write the next model version.
    Critique {
        #[arg(long)]
        slug: Option<String>,
        #[arg(long)]
        model: Option<String>,
        #[arg(long, default_value = ".")]
        repo: PathBuf,
    },
    /// Run the loop: measure, plan, execute, verify, critique; then reproduce and report.
    Run {
        #[arg(long)]
        slug: Option<String>,
        /// Maximum cycles (default 5).
        #[arg(long)]
        cycles: Option<u32>,
        /// Stop at this RFC3339 time.
        #[arg(long)]
        until: Option<String>,
        /// Model lane (provider:model) for research actions; default the spec's first model.
        /// Without either, research actions fail and the rest of the loop runs.
        #[arg(long)]
        model: Option<String>,
        #[arg(long, default_value = ".")]
        repo: PathBuf,
    },
    /// Clean-clone reproduction of every metric; writes reproduce.json.
    Reproduce {
        #[arg(long)]
        slug: Option<String>,
        #[arg(long, default_value = ".")]
        repo: PathBuf,
    },
}

fn lane(spec: &Spec, model: Option<&str>) -> Result<objective::ProviderLane> {
    let m = model.map(String::from).or_else(|| spec.models.first().cloned()).unwrap_or_else(|| "claude-code:".into());
    let (kind, name) = m.split_once(':').unwrap_or((m.as_str(), ""));
    let cfg = throng_harness::llm::ProviderConfig { kind: kind.into(), base_url: None, api_key: None, model: name.into(), concurrency: None, rpm: None, price_in: None, price_out: None };
    Ok(objective::ProviderLane { provider: throng_harness::llm::build_provider(&cfg)?, model: name.into() })
}

/// Research actions: one model call per brief, which must cite its sources (the executor checks).
struct ResearchLane(objective::ProviderLane);

const RESEARCH_SYSTEM: &str =
    "You research one question for an objective-optimisation loop. Answer only from sources you can name; cite each claim with its URL or file path. Say plainly what you could not verify.";

impl objective::executor::ModelLane for ResearchLane {
    fn ask(&self, brief: &str) -> Result<String> {
        let l = objective::ProviderLane { provider: self.0.provider.clone(), model: self.0.model.clone() };
        let b = brief.to_string();
        block(async move {
            use objective::ModelLane as _;
            l.complete(RESEARCH_SYSTEM, &b).await
        })
    }
}

/// Run a future to completion on its own runtime thread (the CLI may already be inside one).
fn block<F: std::future::Future<Output = Result<T>> + Send + 'static, T: Send + 'static>(f: F) -> Result<T> {
    std::thread::spawn(move || tokio::runtime::Builder::new_multi_thread().enable_all().build()?.block_on(f)).join().map_err(|_| anyhow::anyhow!("worker panicked"))?
}

fn fmt(v: Option<f64>) -> String {
    v.map(|x| format!("{x}")).unwrap_or_else(|| "-".into())
}

pub fn run(cmd: ObjectiveCmd) -> Result<i32> {
    match cmd {
        ObjectiveCmd::Init { objective: text, deadline, source, constraint, workspace, repo } => {
            let mut spec = Spec::new(&text);
            spec.deadline = deadline;
            spec.sources = source;
            spec.workspace = workspace;
            for c in &constraint {
                spec.constraints.push(Constraint::parse(c)?);
            }
            let slug = spec.init(&repo)?;
            println!("{slug}");
            Ok(0)
        }
        ObjectiveCmd::Measure { slug, repo } => {
            let (dir, spec, model) = load(&repo, slug.as_deref())?;
            model.validate()?;
            let sb = objective::Scoreboard::new(&dir, &repo.join(&spec.workspace));
            let es = sb.measure(&model)?;
            let mut bad = 0;
            for e in &es {
                match (&e.value, &e.error) {
                    (Some(v), _) => println!("{}: {v}", e.metric),
                    (_, err) => {
                        bad += 1;
                        println!("\x1b[31m{}: FAILED {}\x1b[0m", e.metric, err.clone().unwrap_or_default());
                    }
                }
            }
            Ok(if bad > 0 { 1 } else { 0 })
        }
        ObjectiveCmd::Plan { slug, model, repo } => {
            let slug = objective::resolve_slug(&repo, slug.as_deref())?;
            let dir = objective::objectives_dir(&repo).join(&slug);
            let spec = Spec::load(&dir)?;
            let l = lane(&spec, model.as_deref())?;
            let m = block(async move { objective::strategist::plan(&dir, &repo, &spec, &l, Some(&throng_harness::models::HttpFetch)).await })?;
            println!("model v{}: {} metrics, {} requirements, {} gaps", m.version, m.metrics.len(), m.requirements.len(), m.gaps.len());
            Ok(0)
        }
        ObjectiveCmd::Critique { slug, model, repo } => {
            let slug = objective::resolve_slug(&repo, slug.as_deref())?;
            let dir = objective::objectives_dir(&repo).join(&slug);
            let spec = Spec::load(&dir)?;
            let cur = objective::load_model(&dir)?.ok_or_else(|| anyhow::anyhow!("no model yet; run `throng objective plan` first"))?;
            let hist = objective::Scoreboard::new(&dir, &repo.join(&spec.workspace)).entries()?;
            let acts = objective::critic::load_actions(&dir);
            let l = lane(&spec, model.as_deref())?;
            let r = block(async move { objective::critic::critique(&dir, &cur, &hist, &acts, &l, None).await })?;
            println!("model v{}: {} findings, {} changes", r.model.version, r.findings.len(), r.model.changes.len());
            for f in &r.findings {
                println!("  {}", f.text);
            }
            Ok(0)
        }
        ObjectiveCmd::Status { slug, json, repo } => {
            let (dir, spec, model) = load(&repo, slug.as_deref())?;
            let sb = objective::Scoreboard::new(&dir, &repo.join(&spec.workspace));
            let rows = sb.status(&model)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&rows)?);
                return Ok(0);
            }
            println!("{:<24} {:>10} {:>10} {:>10} {:>5} {:>13}", "metric", "target", "current", "ceiling", "met", "near-ceiling");
            for r in &rows {
                println!(
                    "{:<24} {:>10} {:>10} {:>10} {:>5} {:>13}",
                    r.metric,
                    fmt(r.target),
                    fmt(r.current),
                    fmt(r.ceiling),
                    if r.met { "yes" } else { "no" },
                    if r.near_ceiling { "yes" } else { "no" }
                );
            }
            for r in rows.iter().filter(|r| r.failed) {
                println!("\x1b[31mFAILED {}: {}\x1b[0m", r.metric, r.error.clone().unwrap_or_default());
            }
            let plan = objective::run::next_plan(&dir, &spec, &model, &repo, Default::default(), None)?;
            println!("\nnext actions:");
            for a in plan.actions.iter().take(5) {
                println!("  {:<9} score {:.2}  {}", a.kind.label(), a.score, a.id);
            }
            for (a, why) in &plan.dropped {
                println!("  dropped {}: {why}", a.id);
            }
            Ok(0)
        }
        ObjectiveCmd::Run { slug, cycles, until, model, repo } => {
            let slug = objective::resolve_slug(&repo, slug.as_deref())?;
            let dir = objective::objectives_dir(&repo).join(&slug);
            let spec = Spec::load(&dir)?;
            let backend = objective::executor::ProcessBackend::current()?;
            let research: Box<dyn objective::executor::ModelLane> =
                if model.is_some() || !spec.models.is_empty() { Box::new(ResearchLane(lane(&spec, model.as_deref())?)) } else { Box::new(objective::executor::NoModel) };
            let s = objective::run::run(&repo, &dir, &backend, research.as_ref(), &objective::run::RunOpts { cycles, until })?;
            println!("{} cycle(s): {}; report {}", s.cycles_run, s.stop_reason, s.report.display());
            Ok(if s.all_met { 0 } else { 1 })
        }
        ObjectiveCmd::Reproduce { slug, repo } => {
            let (dir, spec, model) = load(&repo, slug.as_deref())?;
            let r = objective::verifier::Verifier::new(&dir, &repo.join(&spec.workspace)).reproduce(&model)?;
            println!("{}", serde_json::to_string_pretty(&r)?);
            Ok(if r.all_match { 0 } else { 1 })
        }
    }
}

fn load(repo: &std::path::Path, slug: Option<&str>) -> Result<(PathBuf, Spec, VictoryModel)> {
    let slug = objective::resolve_slug(repo, slug)?;
    let dir = objective::objectives_dir(repo).join(&slug);
    let spec = Spec::load(&dir)?;
    let model = objective::load_model(&dir)?.unwrap_or_default();
    Ok((dir, spec, model))
}
