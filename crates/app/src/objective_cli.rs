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
                println!("{:<24} {:>10} {:>10} {:>10} {:>5} {:>13}", r.metric, fmt(r.target), fmt(r.current), fmt(r.ceiling), if r.met { "yes" } else { "no" }, if r.near_ceiling { "yes" } else { "no" });
            }
            for r in rows.iter().filter(|r| r.failed) {
                println!("\x1b[31mFAILED {}: {}\x1b[0m", r.metric, r.error.clone().unwrap_or_default());
            }
            Ok(0)
        }
    }
}

fn load(repo: &std::path::Path, slug: Option<&str>) -> Result<(PathBuf, Spec, VictoryModel)> {
    let slug = objective::resolve_slug(repo, slug)?;
    let dir = objective::objectives_dir(repo).join(&slug);
    let spec = Spec::load(&dir)?;
    let mp = dir.join("victory.json");
    let model = if mp.exists() { VictoryModel::load(&mp)? } else { VictoryModel::default() };
    Ok((dir, spec, model))
}
