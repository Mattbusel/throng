//! `throng discover`. See docs/discover.md.

use anyhow::Result;
use clap::Subcommand;
use serde_json::json;
use std::path::PathBuf;
use throng_harness::discover;

#[derive(Subcommand, Debug)]
pub enum DiscoverCmd {
    /// Write the discovery spec under <root>/.throng/discover.
    Init {
        #[arg(long, default_value = ".")]
        root: PathBuf,
        #[arg(long)]
        objective: String,
        /// Directory of `*.sonnet.txt` integration goals (repeatable).
        #[arg(long = "queue")]
        queues: Vec<PathBuf>,
        /// `throng run` logs (default %LOCALAPPDATA%/throng/runs).
        #[arg(long)]
        runs: Option<PathBuf>,
    },
    /// Choose the next actions, write a record, print the actions as JSON.
    Next {
        #[arg(long, default_value = ".")]
        root: PathBuf,
        #[arg(long)]
        hours: Option<f64>,
        #[arg(long = "budget-usd")]
        budget_usd: Option<f64>,
    },
    /// Verified gain per hour and per dollar so far.
    Report {
        #[arg(long, default_value = ".")]
        root: PathBuf,
    },
    /// Replay the root's logged evidence as a simulator and score scheduling
    /// policies (suite discover-sim); the rows feed the `discover-policy` slug.
    Simulate {
        #[arg(long, default_value = ".")]
        root: PathBuf,
        /// fifo, uniform, thompson, kg-per-cost[:ps<x>][:b<n>], `grid` or `all`, comma separated.
        #[arg(long, default_value = "fifo,uniform,thompson,kg-per-cost")]
        policies: String,
        #[arg(long, default_value_t = 20)]
        seeds: u64,
        /// Simulated hours per run (default: half the hours the logged rows cost).
        #[arg(long)]
        hours: Option<f64>,
        /// Where results.jsonl goes (default <root>/.throng/discover/sim).
        #[arg(long)]
        out: Option<PathBuf>,
        /// Do not import the rows into the `discover-policy` decide slug.
        #[arg(long)]
        no_import: bool,
    },
    /// Recompute a record from its inputs and compare. Exit 3 if it differs.
    Replay {
        id: String,
        #[arg(long, default_value = ".")]
        root: PathBuf,
    },
}

pub fn run(cmd: DiscoverCmd) -> Result<i32> {
    match cmd {
        DiscoverCmd::Init { root, objective, queues, runs } => println!("{}", discover::init(&root, &objective, &queues, runs.as_deref())?.display()),
        DiscoverCmd::Next { root, hours, budget_usd } => {
            let r = discover::next(&root, hours, budget_usd)?;
            println!("{}", serde_json::to_string_pretty(&json!({"record": r.id, "policy": r.inputs.policy, "actions": r.result.actions, "authorized_tags": r.result.authorized_tags}))?);
        }
        DiscoverCmd::Simulate { root, policies, seeds, hours, out, no_import } => {
            let policies = discover::policy::parse_list(&policies)?;
            let (runs, run_id) = discover::sim::simulate(&root, &discover::sim::Opts { policies: policies.clone(), seeds, hours })?;
            let out = out.unwrap_or_else(|| discover::dir(&root).join("sim"));
            let results = discover::sim::write_results(&out, &run_id, &runs)?;
            let imported = if no_import { None } else { Some(discover::sim::feed_slug(&root, &results, &policies)?) };
            let per: Vec<_> = policies
                .iter()
                .map(|p| {
                    let rs: Vec<_> = runs.iter().filter(|r| r.policy == p.name()).collect();
                    let m = |f: fn(&discover::sim::RunResult) -> f64| rs.iter().map(|r| f(r)).sum::<f64>() / rs.len().max(1) as f64;
                    json!({"policy": p.name(), "verified_gain_per_hour": m(|r| r.verified_gain_per_hour), "verified_gain_per_dollar": m(|r| r.verified_gain_per_dollar), "wrong_drops": m(|r| r.wrong_drops as f64), "wrong_adopts": m(|r| r.wrong_adopts as f64)})
                })
                .collect();
            println!("{}", serde_json::to_string_pretty(&json!({"run_id": run_id, "results": results, "imported_rows": imported, "policies": per}))?);
        }
        DiscoverCmd::Report { root } => println!("{}", serde_json::to_string_pretty(&discover::report(&root)?)?),
        DiscoverCmd::Replay { id, root } => match discover::replay(&root, &id) {
            Ok(r) => println!("{} replays: {} actions", r.id, r.result.actions.len()),
            Err(e) => {
                println!("replay failed: {e:#}");
                return Ok(3);
            }
        },
    }
    Ok(0)
}
