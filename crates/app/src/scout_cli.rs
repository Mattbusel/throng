//! `throng scout`: discover, screen and plan open-source integrations. See docs/scout.md.

use anyhow::{Context, Result};
use clap::Subcommand;
use std::path::PathBuf;
use throng_harness::scout::{self, discover, plan, probe, Kind};

#[derive(Subcommand, Debug)]
pub enum ScoutCmd {
    /// Query GitHub, crates.io, Hugging Face and PyPI and merge the hits into the catalog.
    Discover {
        /// A queries file (default: the built-in list).
        #[arg(long)]
        queries: Option<PathBuf>,
        #[arg(long, default_value = ".")]
        root: PathBuf,
    },
    /// Merge catalog entries written elsewhere (JSON lines).
    Import {
        file: PathBuf,
        #[arg(long, default_value = ".")]
        root: PathBuf,
    },
    /// Screen entries: license class, then install or build them. This runs
    /// the components' own build code.
    Probe {
        ids: Vec<String>,
        #[arg(long)]
        all: bool,
        /// Re-probe the entries whose latest probe failed; new rows are appended.
        #[arg(long)]
        retry_failed: bool,
        /// rust-crate or python-pkg.
        #[arg(long)]
        kind: Option<Kind>,
        #[arg(long, default_value = ".")]
        root: PathBuf,
    },
    /// Write an integration goal for every entry that passed both screens.
    Plan {
        /// Only the N cheapest.
        #[arg(long)]
        max: Option<usize>,
        #[arg(long, default_value = ".")]
        root: PathBuf,
    },
    /// One line per catalog entry.
    Status {
        #[arg(long, default_value = ".")]
        root: PathBuf,
    },
}

pub async fn run(cmd: ScoutCmd) -> Result<i32> {
    match cmd {
        ScoutCmd::Discover { queries, root } => {
            let text = match &queries {
                Some(p) => std::fs::read_to_string(p).with_context(|| format!("read {}", p.display()))?,
                None => discover::DEFAULT_QUERIES.to_string(),
            };
            let queries = discover::parse_queries(&text)?;
            let token = ["GITHUB_TOKEN", "GH_TOKEN"].iter().find_map(|v| std::env::var(v).ok().filter(|s| !s.is_empty()));
            let r = discover::discover(&root, &discover::HttpFetcher::new()?, &queries, token.as_deref()).await?;
            for e in &r.errors {
                eprintln!("scout: {e}");
            }
            println!("{} added, {} merged, {} errors: {}", r.counts.added, r.counts.merged, r.errors.len(), scout::catalog_path(&root).display());
            Ok(if r.counts.added + r.counts.merged == 0 && !r.errors.is_empty() { 1 } else { 0 })
        }
        ScoutCmd::Import { file, root } => {
            let m = scout::import(&root, &file)?;
            println!("{} added, {} merged", m.added, m.merged);
            Ok(0)
        }
        ScoutCmd::Probe { ids, all, retry_failed, kind, root } => {
            let cfg = probe::ProbeConfig::default();
            let mut failed = 0;
            let entries = if retry_failed {
                if !ids.is_empty() || all {
                    anyhow::bail!("--retry-failed takes no ids and not --all");
                }
                probe::select_failed(&root, kind)?
            } else {
                probe::select(&root, &ids, all, kind)?
            };
            for e in entries {
                match probe::probe(&root, &e, &cfg).await {
                    // The JSON line comes last: the gate's rescore reads it.
                    Ok(row) => println!("{}: {}\n{}", e.id, row.summary(), row.rescore_line()),
                    Err(err) => {
                        eprintln!("scout: {err:#}");
                        failed += 1;
                    }
                }
            }
            Ok(if failed == 0 { 0 } else { 1 })
        }
        ScoutCmd::Plan { max, root } => {
            let written = plan::plan(&root, max)?;
            for p in &written {
                println!("{}", p.display());
            }
            println!("{} goals written", written.len());
            Ok(0)
        }
        ScoutCmd::Status { root } => {
            print!("{}", plan::table(&plan::status(&root)?));
            Ok(0)
        }
    }
}
