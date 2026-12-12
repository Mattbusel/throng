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
            println!("{}", serde_json::to_string_pretty(&json!({"record": r.id, "actions": r.result.actions, "authorized_tags": r.result.authorized_tags}))?);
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
