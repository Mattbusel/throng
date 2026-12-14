//! Standalone binary for routers: `throng-economy <command>`, the same
//! commands as `throng economy`.

use clap::Parser;
use throng_economy::cli::{run, Common, EconomyCmd};

#[derive(Parser, Debug)]
#[command(name = "throng-economy", version, about = "throng Economic Node: realized-earnings ledger, discovery, hard policy, approvals")]
struct Cli {
    #[command(flatten)]
    common: Common,
    #[command(subcommand)]
    cmd: EconomyCmd,
}

fn main() {
    let cli = Cli::parse();
    match run(&cli.common, cli.cmd) {
        Ok(code) => std::process::exit(code),
        Err(e) => {
            eprintln!("error: {e:#}");
            std::process::exit(1);
        }
    }
}
