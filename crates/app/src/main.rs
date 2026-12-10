//! throng: desktop app, CLI and local bridge in one executable.
//!
//!   throng                       in a terminal: interactive session on the current repo
//!                                double-clicked: the desktop app
//!   throng app                   open the desktop app (builds with the `desktop` feature)
//!   throng mcp                   MCP server on stdio (for Claude Code and other agents)
//!   throng run --repo . --goal "..." --agents 8 --provider ollama
//!   throng check --repo .        run the repo's tests through the verification engine
//!   throng serve --port 7878     local bridge: the same UI and API over HTTP (127.0.0.1 only)
//!   throng ci                    inside GitHub Actions: event -> swarm -> verified pull request
//!   throng --selftest            headless self test
//!   throng bench-llm | bench-runtime

mod bench;
mod bridge;
mod ci;
mod cli;
mod core;
mod forge;
#[cfg(feature = "desktop")]
mod gui;
mod mcp;
mod repl;
mod selftest;

use clap::{Parser, Subcommand};
use std::path::PathBuf;

#[derive(Parser, Debug)]
#[command(name = "throng", version, about = "A Rust agent harness for swarm scale, with a multi-core verification engine.")]
struct Cli {
    /// Run the headless self test and exit.
    #[arg(long)]
    selftest: bool,
    /// Where throng keeps its cache, slots and run logs (default: THRONG_HOME, else
    /// %LOCALAPPDATA%\throng, ~/Library/Application Support/throng or ~/.local/share/throng).
    #[arg(long, global = true)]
    data_dir: Option<PathBuf>,
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand, Debug)]
enum Cmd {
    /// Open the desktop app, optionally starting a swarm in it right away.
    App(AppArgs),
    /// MCP server on stdio: lets Claude Code run swarms and verified checks as tools.
    Mcp,
    /// Run a swarm from the command line, no UI.
    Run(cli::RunArgs),
    /// Inside GitHub Actions: turn the event into a goal, run a swarm and open
    /// a pull request with the verified change. Exit 0 verified, 3 not, 1 error.
    Ci(ci::CiArgs),
    /// Run a verified check of a repo through the engine (cached by content).
    Check {
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        #[arg(long)]
        profile: Option<String>,
    },
    /// Score a repo's test suite: how many tests pass, failures grouped by
    /// error, and (with --baseline) whether this is progress: more tests pass
    /// and none that passed now fails. Exit 0 = progress (or no baseline), 3 = not.
    Grade {
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        /// A grade saved earlier with --save, to compare against.
        #[arg(long)]
        baseline: Option<PathBuf>,
        /// Save this grade as a baseline file.
        #[arg(long)]
        save: Option<PathBuf>,
        /// How many failure groups to show.
        #[arg(long, default_value_t = 8)]
        groups: usize,
        /// Print JSON instead of text.
        #[arg(long)]
        json: bool,
        /// Name recorded as who asked (shows in throng's logs).
        #[arg(long, default_value = "grade")]
        agent: String,
    },
    /// Forge a tool: a swarm builds a Rust CLI from a JSON request (name,
    /// description, usage, examples) until its acceptance tests pass, then
    /// installs it in ~/throng-tools/bin.
    Forge {
        /// The request as a JSON file.
        request: PathBuf,
    },
    /// List the tools throng has forged.
    Forged,
    /// Serve the UI and API on 127.0.0.1 (for headless testing or a browser).
    Serve {
        #[arg(long, default_value_t = 7878)]
        port: u16,
        /// Fixed access token (default: random, printed at start).
        #[arg(long)]
        token: Option<String>,
    },
    /// Measure model throughput at several swarm sizes.
    BenchLlm(bench::LlmArgs),
    /// Measure harness overhead: memory per idle and per active agent.
    BenchRuntime(bench::RuntimeArgs),
}

#[derive(clap::Args, Debug)]
#[cfg_attr(not(feature = "desktop"), allow(dead_code))]
struct AppArgs {
    /// Start a swarm on this repository as soon as the window opens.
    #[arg(long)]
    repo: Option<PathBuf>,
    #[arg(long, default_value = "")]
    goal: String,
    #[arg(long, default_value = "fanout")]
    pattern: String,
    #[arg(long, default_value_t = 4)]
    agents: usize,
    #[arg(long, default_value = "ollama")]
    provider: String,
    #[arg(long)]
    model: Option<String>,
    #[arg(long)]
    rounds: Option<usize>,
    /// Make better: fix (harden what exists), grow (new features and tools) or both.
    #[arg(long)]
    ambition: Option<String>,
    /// Paths agents may change (repeatable), e.g. --writable src/
    #[arg(long)]
    writable: Vec<String>,
    /// Target: commit each round's progress into the repo, with proof/ledger.jsonl.
    #[arg(long)]
    ledger: bool,
    /// Tool steps per agent.
    #[arg(long)]
    max_steps: Option<usize>,
    /// Stop after this many minutes (target work in progress is still graded).
    #[arg(long)]
    minutes: Option<f64>,
    /// Target: minutes per round (agents are stopped and graded at the end).
    #[arg(long)]
    round_minutes: Option<f64>,
    /// Window title suffix (e.g. to tell side-by-side windows apart).
    #[arg(long)]
    title: Option<String>,
}

#[cfg(feature = "desktop")]
impl AppArgs {
    fn to_launch(&self) -> Option<gui::Launch> {
        let repo = self.repo.as_ref()?;
        let args = serde_json::json!({
            "repo": repo, "goal": self.goal, "pattern": self.pattern, "agents": self.agents,
            "provider": self.provider, "model": self.model, "rounds": self.rounds, "ambition": self.ambition,
            "writable": self.writable, "ledger": self.ledger, "max_steps": self.max_steps, "minutes": self.minutes, "round_minutes": self.round_minutes,
        });
        let title = self.title.clone().or_else(|| self.model.clone()).unwrap_or_default();
        Some(gui::Launch { args, title })
    }
}

fn main() {
    let cli = Cli::parse();
    // No subcommand: a terminal gets the interactive session, a double-click
    // from Explorer (no shared console) gets the desktop app.
    // Without the desktop feature a bare `throng` is always the terminal session.
    let bare = cli.cmd.is_none() && !cli.selftest;
    let gui = cfg!(feature = "desktop") && (matches!(cli.cmd, Some(Cmd::App(_))) || (bare && !launched_from_terminal()));
    let repl = bare && !gui;
    #[cfg(windows)]
    if gui {
        hide_own_console();
    }
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().thread_name("throng").build().expect("tokio runtime");
    #[cfg(feature = "desktop")]
    let gui_code = gui.then(|| {
        let launch = match &cli.cmd {
            Some(Cmd::App(a)) => a.to_launch(),
            _ => None,
        };
        tauri::async_runtime::set(rt.handle().clone());
        let core = rt.block_on(async { core::Core::new(cli.data_dir.clone()) });
        match gui::run(core, launch) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("throng: {e:#}");
                1
            }
        }
    });
    #[cfg(not(feature = "desktop"))]
    let gui_code: Option<i32> = None;
    let code = if let Some(c) = gui_code {
        c
    } else {
        rt.block_on(async move {
            let res: anyhow::Result<i32> = async {
                if cli.selftest {
                    return selftest::run(cli.data_dir.clone()).await;
                }
                if repl {
                    return repl::run(cli.data_dir.clone()).await;
                }
                match cli.cmd.expect("subcommand") {
                    Cmd::App(_) => {
                        eprintln!("throng: this build has no desktop app (built without the `desktop` feature). Run `throng serve` and open the URL it prints.");
                        Ok(2)
                    }
                    Cmd::Mcp => mcp::serve(cli.data_dir.clone()).await,
                    Cmd::Run(a) => cli::run(a, cli.data_dir.clone()).await,
                    Cmd::Ci(a) => ci::run(a, cli.data_dir.clone()).await,
                    Cmd::Check { repo, profile } => cli::check(repo, profile, cli.data_dir.clone()).await,
                    Cmd::Grade { repo, baseline, save, groups, json, agent } => cli::grade(repo, baseline, save, groups, json, agent, cli.data_dir.clone()).await,
                    Cmd::Forge { request } => cli::forge(request, cli.data_dir.clone()).await,
                    Cmd::Forged => {
                        println!("{}", serde_json::to_string_pretty(&forge::listing())?);
                        Ok(0)
                    }
                    Cmd::Serve { port, token } => {
                        let core = core::Core::new(cli.data_dir.clone());
                        bridge::serve(core, port, token).await?;
                        Ok(0)
                    }
                    Cmd::BenchLlm(a) => bench::llm(a, cli.data_dir.clone()).await,
                    Cmd::BenchRuntime(a) => bench::runtime(a, cli.data_dir.clone()).await,
                }
            }
            .await;
            match res {
                Ok(c) => c,
                Err(e) => {
                    eprintln!("throng: {e:#}");
                    1
                }
            }
        })
    };
    rt.shutdown_timeout(std::time::Duration::from_secs(2));
    std::process::exit(code);
}

/// True when started from a terminal (the console is shared with a shell),
/// false when double-clicked from Explorer (the console is ours alone).
#[cfg(windows)]
fn launched_from_terminal() -> bool {
    use windows_sys::Win32::System::Console::GetConsoleProcessList;
    let mut pids = [0u32; 4];
    let n = unsafe { GetConsoleProcessList(pids.as_mut_ptr(), pids.len() as u32) };
    n > 1
}

#[cfg(not(windows))]
fn launched_from_terminal() -> bool {
    use std::io::IsTerminal;
    std::io::stdin().is_terminal()
}

/// Double-clicked from Explorer, Windows gives a console app its own console
/// window. If we are its only process, detach so only the app window shows.
/// From a terminal the console is shared and stays put.
#[cfg(windows)]
fn hide_own_console() {
    use windows_sys::Win32::System::Console::{FreeConsole, GetConsoleProcessList};
    unsafe {
        let mut pids = [0u32; 4];
        let n = GetConsoleProcessList(pids.as_mut_ptr(), pids.len() as u32);
        if n <= 1 {
            FreeConsole();
        }
    }
}
