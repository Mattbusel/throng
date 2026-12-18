use anyhow::Result;
use clap::Args;
use std::path::PathBuf;
use throng_harness::change::{self, Request};

#[derive(Args, Debug)]
pub struct Scope {
    /// Trusted Git checkout or subdirectory. Only tracked files beneath this directory are scanned.
    #[arg(long, default_value = ".")]
    repo: PathBuf,
    /// File extensions, comma-separated.
    #[arg(long, value_delimiter = ',', default_value = "rs")]
    ext: Vec<String>,
    /// Restrict matches to syntax-tree identifier nodes. This is not name resolution.
    #[arg(long)]
    code_only: bool,
    /// Print all file hits in JSON instead of a short preview.
    #[arg(long)]
    json: bool,
}

#[derive(Args, Debug)]
pub struct Change {
    #[command(flatten)]
    pub scope: Scope,
    /// Simultaneous replacements, e.g. OldOne=NewOne OldTwo=NewTwo.
    #[arg(required = true)]
    pub edits: Vec<String>,
    /// Write the edits. Without this flag nothing is written.
    #[arg(long)]
    pub apply: bool,
    /// Abort before writing unless the total match count is exactly N.
    #[arg(long)]
    pub expect: Option<usize>,
}

pub fn run(scope: Scope, names: Vec<String>, impact: bool, apply: bool, expect: Option<usize>) -> Result<i32> {
    let start = std::time::Instant::now();
    let request = Request { names, extensions: scope.ext, code_only: scope.code_only, impact, apply, expect };
    let result = change::run(&scope.repo, &request)?;
    let ms = start.elapsed().as_secs_f64() * 1000.0;
    if scope.json {
        println!("{}", serde_json::to_string(&result)?);
    } else {
        let label = if impact {
            "IMPACT"
        } else if apply {
            "APPLIED"
        } else {
            "PREVIEW"
        };
        println!("{label}  {} paths scanned  |  {} skipped  |  {} matches in {} files  |  {ms:.1} ms", result.scanned, result.skipped, result.matches, result.files.len());
        for h in result.files.iter().take(4) {
            println!("  {}:{}  ({} hits)", h.path.escape_debug(), h.line, h.count);
            println!("    {} {}", if impact { " " } else { "-" }, h.example.escape_debug());
            if let Some(after) = &h.replacement {
                println!("    + {}", after.escape_debug());
            }
        }
        if result.files.len() > 4 {
            println!("  … {} more files. Use --json for all paths.", result.files.len() - 4);
        }
        if !apply && !impact {
            println!("No files written. To apply this many edits, add --apply --expect {}", result.matches);
        }
    }
    Ok(0)
}
