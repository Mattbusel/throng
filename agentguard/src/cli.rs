//! Command-line interface.

use crate::finding::Severity;
use crate::registry::{CachedRegistry, HttpRegistry, Registry};
use crate::scan::{self, ScanOptions};
use crate::{report, rules};
use clap::{Args, Parser, Subcommand, ValueEnum};
use std::path::PathBuf;

#[derive(Parser, Debug)]
#[command(
    name = "agentguard",
    version,
    about = "Static security scanner for repositories that use AI coding agents"
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// Scan a repository.
    Scan(ScanArgs),
    /// List all rules.
    Rules,
    /// Print the documentation for a rule.
    Explain {
        /// Rule id, e.g. AG102.
        rule_id: String,
    },
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, ValueEnum)]
pub enum Format {
    Text,
    Json,
    Sarif,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, ValueEnum)]
pub enum FailOn {
    Error,
    Warning,
    Note,
    None,
}

impl FailOn {
    fn threshold(self) -> Option<Severity> {
        match self {
            FailOn::Error => Some(Severity::Error),
            FailOn::Warning => Some(Severity::Warning),
            FailOn::Note => Some(Severity::Note),
            FailOn::None => None,
        }
    }
}

#[derive(Args, Debug)]
pub struct ScanArgs {
    /// Directory to scan.
    #[arg(default_value = ".")]
    pub path: PathBuf,
    /// Output format.
    #[arg(long, value_enum, default_value_t = Format::Text)]
    pub format: Format,
    /// Write the report to FILE instead of stdout.
    #[arg(long, short = 'o', value_name = "FILE")]
    pub output: Option<PathBuf>,
    /// Skip registry lookups (AG301/AG302).
    #[arg(long)]
    pub no_network: bool,
    /// Exit with status 1 if any finding is at or above this level.
    #[arg(long, value_enum, default_value_t = FailOn::Error)]
    pub fail_on: FailOn,
    /// Number of commits to search for historical secrets (0 disables AG203).
    #[arg(long, default_value_t = 500, value_name = "N")]
    pub history_depth: usize,
    /// Treat dependencies as added relative to the merge-base of HEAD and REF
    /// (default: compare against HEAD~1).
    #[arg(long, value_name = "REF")]
    pub base: Option<String>,
    /// Minimum package age in days before AG302 stops warning.
    #[arg(long, default_value_t = 30, value_name = "DAYS")]
    pub min_age_days: i64,
}

/// Entry point; returns the process exit code.
pub fn run() -> i32 {
    let cli = Cli::parse();
    match cli.command {
        Command::Rules => {
            print!("{}", rules_table());
            0
        }
        Command::Explain { rule_id } => match rules::get(&rule_id) {
            Some(r) => {
                print!("{}", r.doc);
                0
            }
            None => {
                eprintln!(
                    "agentguard: unknown rule `{rule_id}`; run `agentguard rules` to list rules"
                );
                2
            }
        },
        Command::Scan(args) => match run_scan(&args) {
            Ok(code) => code,
            Err(e) => {
                eprintln!("agentguard: error: {e:#}");
                2
            }
        },
    }
}

pub fn rules_table() -> String {
    let mut s = String::new();
    for r in rules::RULES {
        s.push_str(&format!(
            "{}  {:<7}  {:<40}  {}\n",
            r.id,
            r.level.as_str(),
            r.name,
            r.short
        ));
    }
    s
}

fn run_scan(args: &ScanArgs) -> anyhow::Result<i32> {
    let opts = ScanOptions {
        no_network: args.no_network,
        history_depth: args.history_depth,
        base: args.base.clone(),
        min_age_days: args.min_age_days,
        ..ScanOptions::default()
    };
    let http;
    let registry: Option<&dyn Registry> = if args.no_network {
        None
    } else {
        http = CachedRegistry::new(HttpRegistry::new());
        Some(&http)
    };
    let result = scan::scan(&args.path, &opts, registry)?;
    for n in &result.notes {
        eprintln!("agentguard: note: {n}");
    }
    let out = match args.format {
        Format::Text => report::text::render(&result.findings, result.files_scanned),
        Format::Json => report::json::render(&result.findings, result.files_scanned),
        Format::Sarif => report::sarif::render(&result.findings),
    };
    match &args.output {
        Some(p) => {
            std::fs::write(p, out)?;
            let (e, w, n) = report::counts(&result.findings);
            eprintln!(
                "agentguard: wrote {} ({} findings: {e} errors, {w} warnings, {n} notes)",
                p.display(),
                result.findings.len()
            );
        }
        None => print!("{out}"),
    }
    let failed = args
        .fail_on
        .threshold()
        .is_some_and(|t| result.findings.iter().any(|f| f.severity >= t));
    Ok(if failed { 1 } else { 0 })
}
