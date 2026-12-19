//! throng: desktop app, CLI and local bridge in one executable.
//!
//!   throng                       in a terminal: a conversation with the lead agent on the current repo
//!                                double-clicked: the desktop app
//!   throng --resume [ID]         continue the latest (or a given) session on this repo
//!   throng -p "goal" [--json]    one turn, no UI; exit 0 verified or answered, 3 not verified/unchecked/no change, 1 error, 2 usage
//!   throng doctor                what is installed, which model throng will use, how to fix gaps
//!   throng app                   open the desktop app (builds with the `desktop` feature)
//!   throng mcp                   MCP server on stdio (for Claude Code and other agents)
//!   throng acp                   Agent Client Protocol agent on stdio (Zed, JetBrains, other ACP editors)
//!   throng --setup               check the setup and pick a model when none is usable
//!   throng run --repo . --goal "..." --agents 8 --provider ollama
//!   throng check --repo .        run the repo's tests through the verification engine
//!   throng serve --port 7878     local bridge: the same UI and API over HTTP (127.0.0.1 only)
//!   throng ci                    inside GitHub Actions: event -> swarm -> verified pull request
//!   throng sandbox [--reset-labels]  show the job sandbox; undo its Windows labels
//!   throng gc [--dry-run] [--max-gb N]   delete idle build slots, least recently used first
//!   throng --selftest            headless self test
//!   throng arena pin|run|report|scenarios|replay|promote   adversarial co-evolution (`arena` feature)
//!   throng evolve --evaluator "<cmd>" --seed <file> --models a,b   verified evolutionary search (docs/evolve.md)
//!   throng eval run|rescore|report   benchmark arms over suites under matched budgets (docs/eval.md)
//!   throng decide ... | gate ...  decisions from measured evidence, and the gate (docs/decide.md)
//!   throng discover init|next|report   next experiment actions by value per hour and dollar (docs/discover.md)
//!   throng scout discover|import|probe|plan|status   open-source component pipeline (docs/scout.md)
//!   throng bench-llm | bench-runtime

mod acp;
#[cfg(feature = "arena")]
mod arena_cli;
mod arena_view;
mod badge;
mod bench;
mod bridge;
mod cache_serve;
mod ci;
mod cli;
mod core;
mod decide_cli;
mod discover_cli;
#[cfg(feature = "node")]
mod economy_cli;
mod eval_cli;
mod evolve_cli;
mod forge;
mod gc;
#[cfg(feature = "desktop")]
mod gui;
mod headless;
mod help;
mod mcp;
mod objective_cli;
mod repl;
mod scout_cli;
mod selftest;
mod session_api;
mod setup;
mod tui;
#[cfg(feature = "node")]
mod worker;

use clap::{Parser, Subcommand};
use std::path::PathBuf;

#[derive(Parser, Debug)]
// `throng --help` hides the non-core subcommands and adds the footer: see help.rs.
#[command(name = "throng", bin_name = "throng", version, about = help::IDENTITY)]
struct Cli {
    /// Run the headless self test and exit.
    #[arg(long)]
    selftest: bool,
    /// Where throng keeps its cache, slots and run logs (default: THRONG_HOME, else
    /// %LOCALAPPDATA%\throng, ~/Library/Application Support/throng or ~/.local/share/throng).
    #[arg(long, global = true)]
    data_dir: Option<PathBuf>,
    /// Run one turn of the lead agent on this goal and print the answer (- reads stdin).
    #[arg(short = 'p', long = "print", value_name = "GOAL")]
    print: Option<String>,
    /// With -p: stream every session event as a JSON line, then a result line.
    #[arg(long)]
    json: bool,
    /// Resume the latest session on this repo, or the session with this id.
    #[arg(long, num_args = 0..=1, default_missing_value = "", value_name = "ID")]
    resume: Option<String>,
    /// Apply mode: ask (you apply edits), verified (edits apply once the change is verified) or plan (read-only).
    #[arg(long)]
    mode: Option<String>,
    /// Lead model as provider/model, e.g. anthropic/claude-opus-5 or ollama/qwen3.5:9b.
    #[arg(long)]
    model: Option<String>,
    /// With -p: allow commands that would ask for permission.
    #[arg(long)]
    yes: bool,
    /// Stop when the session has spent this many dollars.
    #[arg(long)]
    budget: Option<f64>,
    /// Repository folder (default: the git root of the current folder).
    #[arg(long)]
    repo: Option<PathBuf>,
    /// Turn off the proof gate: in verified mode on Python and Rust repositories,
    /// an examiner writes acceptance tests from the goal that must fail before the
    /// change and pass after it.
    #[arg(long)]
    no_proof: bool,
    /// The proof gate's examiner model as provider/model (default: one rung above
    /// the session's model where the provider has one: claude-code/haiku gives
    /// claude-code/sonnet).
    #[arg(long, value_name = "PROVIDER/MODEL")]
    examiner: Option<String>,
    /// Add the kept proof tests to the change (default: they stay in throng's build slots).
    #[arg(long)]
    keep_proof_tests: bool,
    /// Verified mode, what a finished turn writes to your files: best (default) writes the
    /// turn's best attempt even when it is not verified (the verdict says so and exits 3);
    /// verified writes only a verified change. Also `[session] apply`.
    #[arg(long, value_name = "POLICY")]
    apply: Option<String>,
    /// Check the setup (`throng doctor`) and, when no model is usable, choose one
    /// in the terminal: your Claude plan, your ChatGPT plan, an API key or Ollama. Editors run this
    /// as the ACP sign-in step.
    #[arg(long)]
    setup: bool,
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand, Debug)]
enum VaultCmd {
    /// Replace the saved vault folders in your user config. The first is used for write-back if enabled.
    Set {
        #[arg(required = true)]
        paths: Vec<PathBuf>,
    },
    /// Vault paths, note count, index age, notes injected, helped/hurt counts, notes written.
    Status {
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Search the vault (top 10: path, title, best excerpt).
    Search {
        query: String,
        #[arg(long, default_value = ".")]
        repo: PathBuf,
    },
    /// Print one note (redacted, size-capped).
    Read {
        path: String,
        #[arg(long, default_value = ".")]
        repo: PathBuf,
    },
}

#[derive(Subcommand, Debug)]
enum CacheCmd {
    /// Serve a remote result cache (GET/PUT /v1/results/{key}), one file per key.
    Serve {
        #[arg(long, default_value_t = 7979)]
        port: u16,
        /// Directory holding the results.
        #[arg(long)]
        dir: PathBuf,
        /// Name of the environment variable holding the bearer token.
        #[arg(long)]
        token_env: Option<String>,
    },
}

#[derive(Subcommand, Debug)]
pub enum ModelsCmd {
    /// Rebuild ~/.throng/models.json (THRONG_HOME respected) from the OpenRouter
    /// catalog, the llm_prices table, local Ollama and your configured providers.
    /// New ids are listed. A failed fetch keeps the previous registry.
    Sync,
    /// Run the fixed calibration suite on models; outcomes go to outcomes.jsonl.
    Calibrate {
        /// Registry ids (comma separated).
        #[arg(long, value_delimiter = ',')]
        models: Vec<String>,
        /// The models the last sync found new.
        #[arg(long)]
        new: bool,
        /// Stop before spending more than this many dollars.
        #[arg(long)]
        max_usd: Option<f64>,
    },
}

#[derive(Subcommand, Debug)]
enum Cmd {
    /// The model registry: list models with verified pass rate and $ per
    /// verified pass, and the current pick per task kind. Subcommands sync and
    /// calibrate it.
    Models {
        #[command(subcommand)]
        cmd: Option<ModelsCmd>,
        /// List every model, not only calibrated ones and the newest.
        #[arg(long)]
        all: bool,
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// What is installed and signed in, which model throng will use and why,
    /// and the one command that fixes each gap. Exit 0 ready, 1 not.
    Doctor {
        #[arg(long)]
        repo: Option<PathBuf>,
    },
    /// Open the desktop app, optionally starting a swarm in it right away.
    App(AppArgs),
    /// MCP server on stdio: lets Claude Code run swarms and verified checks as tools.
    Mcp,
    /// Agent Client Protocol agent on stdio, for Zed, JetBrains IDEs and other
    /// ACP editors (docs/acp.md). Sessions start in verified mode: edits reach
    /// your files only when the change is verified.
    Acp {
        /// Lead model as provider/model (default: your config, then what is detected).
        #[arg(long)]
        model: Option<String>,
        /// Starting mode of new sessions: verified (default), ask or plan.
        #[arg(long)]
        mode: Option<String>,
        /// Run the interactive setup instead of the agent (the editor's sign-in step).
        #[arg(long)]
        setup: bool,
    },
    /// Run a swarm from the command line, no UI.
    Run(cli::RunArgs),
    /// Inside GitHub Actions: turn the event into a goal, run a swarm and open
    /// a pull request with the verified change. Exit 0 verified, 3 not, 1 error.
    Ci(ci::CiArgs),
    /// Check a repo through the engine and write a README badge,
    /// "verified by throng: N/N tests" (SVG, or shields.io endpoint JSON).
    /// Exit 0 when the check passed, 2 when not.
    Badge {
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        /// Output file (default .github/throng-badge.svg, or .json for shields).
        #[arg(long)]
        out: Option<PathBuf>,
        /// svg | shields
        #[arg(long, default_value = "svg")]
        format: String,
        #[arg(long)]
        profile: Option<String>,
    },
    /// Run a verified check of a repo through the engine (cached by content).
    /// Exit 0 when the check passed, 2 when not, 3 when the repo has no check to run, 1 on error.
    Check {
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        #[arg(long)]
        profile: Option<String>,
        /// Print one JSON object (profile, ok, outcome, summary, units with
        /// failing test names) instead of text. Same exit codes.
        #[arg(long)]
        json: bool,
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
    /// Show the OS sandbox the repo's jobs run in (`sandbox = "..."` in
    /// .throng/config.toml or THRONG_SANDBOX). --reset-labels removes every
    /// integrity label the Windows sandbox set (job folders, secret files).
    Sandbox {
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        #[arg(long)]
        reset_labels: bool,
    },
    /// Cost trend of verified changes on a repo: first 10 vs last 10 (median
    /// cost, ratio) and per-model counters.
    Stats {
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        /// Print JSON instead of text.
        #[arg(long)]
        json: bool,
    },
    /// What swarms learned about a repo: lessons with their measured effect and,
    /// when an Obsidian vault is configured, the vault notes that measurably help or hurt.
    Knowledge {
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        /// Print JSON instead of text.
        #[arg(long)]
        json: bool,
    },
    /// Obsidian vaults: status, search, read. Configure with `[vault]` in your user config or THRONG_VAULT.
    Vault {
        #[command(subcommand)]
        cmd: VaultCmd,
    },
    /// Export verified work as training data (JSON lines) for small local models.
    ExportTraces {
        #[arg(long)]
        out: PathBuf,
        /// Only attempts on this repository.
        #[arg(long)]
        repo: Option<PathBuf>,
        /// Only attempts since this date (YYYY-MM-DD, or YYYY-MM-DDTHH:MM:SS).
        #[arg(long)]
        since: Option<String>,
        /// Keep verified attempts only.
        #[arg(long)]
        only_verified: bool,
        /// chat: every attempt with chosen/rejected labels; sft: {"messages": [...]} of verified attempts.
        #[arg(long, default_value = "chat")]
        format: String,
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
    /// Shared result cache for a team.
    Cache {
        #[command(subcommand)]
        cmd: CacheCmd,
    },
    /// Verified evolutionary search for any problem with a machine-checkable
    /// score: seed files, an evaluator command, LLM mutations, a MAP-Elites
    /// archive. `throng evolve status <run>` reports a run.
    Evolve(evolve_cli::EvolveArgs),
    /// Capability evaluation: run strategies over benchmark suites under
    /// matched budgets, with provenance per row (docs/eval.md).
    Eval {
        #[command(subcommand)]
        cmd: eval_cli::EvalCmd,
    },
    /// General objective optimisation: init a spec, measure the scoreboard,
    /// show status (docs/objective.md).
    Objective {
        #[command(subcommand)]
        cmd: objective_cli::ObjectiveCmd,
    },
    /// Decide between arms from measured evidence: init, arm, import, run,
    /// replay, show (docs/decide.md).
    Decide {
        #[command(subcommand)]
        cmd: decide_cli::DecideCmd,
    },
    /// Exit 0 only if a replayable, unrevoked decision record authorizes the
    /// action tag; exit 3 otherwise.
    Gate(decide_cli::GateArgs),
    /// Choose the next experiment actions across a root: init, next, report,
    /// replay (docs/discover.md).
    Discover {
        #[command(subcommand)]
        cmd: discover_cli::DiscoverCmd,
    },
    /// The Economic Node: realized-earnings ledger, opportunity discovery,
    /// hard policy and the approval queue (docs/economy.md). Node build only.
    #[cfg(feature = "node")]
    Economy {
        #[command(flatten)]
        common: throng_economy::cli::Common,
        #[command(subcommand)]
        cmd: throng_economy::cli::EconomyCmd,
    },
    /// In the node build only (`--features node`).
    #[cfg(not(feature = "node"))]
    #[command(hide = true, disable_help_flag = true)]
    Economy {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Free disk space: delete build-slot folders under the data folder's
    /// projects/ that no running throng holds, least recently used first,
    /// until projects/ fits under the cap. Never touches sessions, knowledge,
    /// the vault or run results.
    Gc {
        /// Print what would be deleted; delete nothing.
        #[arg(long)]
        dry_run: bool,
        /// Cap for projects/ in GB (default: THRONG_GC_MAX_GB, else `[gc]
        /// max_gb` in the user config, else 50). 0 deletes every idle folder.
        #[arg(long)]
        max_gb: Option<f64>,
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Discover, screen and plan open-source integrations: discover, import,
    /// probe, plan, status (docs/scout.md).
    Scout {
        #[command(subcommand)]
        cmd: scout_cli::ScoutCmd,
    },
    /// Join a throng coordinator (throng-router on an OpenWrt router, or any
    /// throng-router) and run the tasks it assigns. The link dials out, is
    /// encrypted and mutually authenticated (Noise XX), and the worker holds
    /// no API key: model calls go through the coordinator. Node build only.
    #[cfg(feature = "node")]
    Worker {
        /// Invite code from `throng-router invite NAME` (first run only).
        #[arg(long)]
        join: Option<String>,
        /// Node name (default: host name).
        #[arg(long)]
        name: Option<String>,
        /// Tasks to run at once (default: cores / 4, 1-4).
        #[arg(long)]
        slots: Option<u32>,
        /// Folder for this node's key pair and enrollment.
        #[arg(long)]
        state: Option<PathBuf>,
        /// Also look for the coordinator on the LAN with mDNS (_throng._tcp).
        #[arg(long)]
        discover: bool,
        /// Reach the coordinator through this relay (host:port of another coordinator).
        #[arg(long)]
        relay: Option<String>,
        #[arg(long)]
        relay_key: Option<String>,
    },
    /// In the node build only (`--features node`).
    #[cfg(not(feature = "node"))]
    #[command(hide = true, disable_help_flag = true)]
    Worker {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Submit jobs to a coordinator and read results over the swarm link
    /// (needs an invite with the submit role): submit, status, jobs, job ID,
    /// patch ID, report ID, cancel ID. Node build only.
    #[cfg(feature = "node")]
    Remote {
        #[arg(long)]
        join: Option<String>,
        #[arg(long)]
        state: Option<PathBuf>,
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// In the node build only (`--features node`).
    #[cfg(not(feature = "node"))]
    #[command(hide = true, disable_help_flag = true)]
    Remote {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Serve the UI and API on 127.0.0.1 (for headless testing or a browser).
    Serve {
        /// Port on 127.0.0.1; 0 picks a free one. The first stdout line is JSON
        /// with the real port: {"event":"listening","port":N,"url":"..."}.
        #[arg(long, default_value_t = 7878)]
        port: u16,
        /// Fixed access token (default: random, printed at start).
        #[arg(long)]
        token: Option<String>,
        /// Exit when stdin closes (for editors that spawn the bridge).
        #[arg(long)]
        exit_with_stdin: bool,
    },
    /// Measure model throughput at several swarm sizes.
    BenchLlm(bench::LlmArgs),
    /// Measure harness overhead: memory per idle and per active agent.
    BenchRuntime(bench::RuntimeArgs),
    /// Adversarial co-evolution: red scenarios, blue defenses, a
    /// deterministic referee (built with the `arena` feature only).
    #[cfg(feature = "arena")]
    Arena {
        #[command(subcommand)]
        cmd: arena_cli::ArenaCmd,
    },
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

/// `-p ... --json` on a command line clap rejects: the run still ends with one
/// JSON `result` line (a usage error, exit 2). Help and version output are not errors.
fn json_usage_error(args: &[String], e: &clap::Error) -> Option<serde_json::Value> {
    let print = args.iter().skip(1).any(|a| a == "-p" || a == "--print" || a.starts_with("--print="));
    let json = args.iter().skip(1).any(|a| a == "--json");
    if !(print && json && e.use_stderr()) {
        return None;
    }
    let msg = e.to_string();
    let first = msg.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("invalid arguments");
    Some(headless::error_result(first.trim_start_matches("error: "), throng_harness::session::verdict::EXIT_USAGE, None))
}

fn main() {
    let cli: Cli = match help::try_parse() {
        Ok(c) => c,
        Err(e) => {
            let args: Vec<String> = std::env::args_os().map(|a| a.to_string_lossy().into_owned()).collect();
            if let Some(r) = json_usage_error(&args, &e) {
                println!("{r}");
            }
            e.exit()
        }
    };
    #[cfg(feature = "arena")]
    if let Some(Cmd::Arena { cmd }) = &cli.cmd {
        // The arena's own hidden job desktop, never the one throng shares.
        if std::env::var_os("THRONG_JOB_DESKTOP").is_none() {
            std::env::set_var("THRONG_JOB_DESKTOP", throng_arena::sandbox::JOB_DESKTOP);
        }
        if let arena_cli::ArenaCmd::Exec { args } = cmd {
            std::process::exit(arena_cli::exec(args));
        }
    }
    // No subcommand: a terminal gets the interactive session, a double-click
    // from Explorer (no shared console) gets the desktop app.
    // Without the desktop feature a bare `throng` is always the terminal session.
    let bare = cli.cmd.is_none() && !cli.selftest && cli.print.is_none() && !cli.setup;
    // Session flags mean the terminal session, even without a shared console.
    let session_flags = cli.resume.is_some()
        || cli.repo.is_some()
        || cli.mode.is_some()
        || cli.model.is_some()
        || cli.budget.is_some()
        || cli.no_proof
        || cli.examiner.is_some()
        || cli.keep_proof_tests
        || cli.apply.is_some();
    let gui = cfg!(feature = "desktop") && (matches!(cli.cmd, Some(Cmd::App(_))) || (bare && !session_flags && !launched_from_terminal()));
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
    // `-p --json` ends every run with one JSON `result` line, errors before the turn included.
    let json_result = cli.print.is_some() && cli.json;
    let code = if let Some(c) = gui_code {
        c
    } else {
        rt.block_on(async move {
            let res: anyhow::Result<i32> = async {
                if cli.selftest {
                    return selftest::run(cli.data_dir.clone()).await;
                }
                if cli.setup && cli.cmd.is_none() {
                    return setup::interactive(cli.repo.clone());
                }
                let mode = match cli.mode.as_deref() {
                    Some(m) => Some(throng_harness::session::Mode::parse(m).ok_or_else(|| anyhow::anyhow!("--mode must be ask, verified or plan"))?),
                    None => None,
                };
                let mut model = cli.model.as_deref().and_then(throng_harness::session::config::ModelSpec::parse);
                let examiner = match cli.examiner.as_deref() {
                    Some(e) => Some(throng_harness::session::config::ModelSpec::parse(e).ok_or_else(|| anyhow::anyhow!("--examiner must be provider/model, e.g. claude-code/haiku"))?),
                    None => None,
                };
                let apply = match cli.apply.as_deref() {
                    Some(p) => Some(throng_harness::session::config::ApplyPolicy::parse(p).ok_or_else(|| anyhow::anyhow!("--apply must be best or verified"))?),
                    None => None,
                };
                let proof = headless::ProofFlags { off: cli.no_proof, examiner, keep_tests: cli.keep_proof_tests, apply };
                // The interactive session needs a terminal: without one, say so
                // in one plain line and exit 2 instead of drawing to nobody.
                if repl && !std::io::IsTerminal::is_terminal(&std::io::stdin()) {
                    eprintln!("throng: stdin is not a terminal, so there is no session to open. Run one task without a terminal with: throng -p \"<goal>\" (add --json for a machine-readable result)");
                    return Ok(throng_harness::session::verdict::EXIT_USAGE);
                }
                if cli.print.is_some() || repl {
                    if let Some(m) = setup::ensure_model(cli.repo.as_deref(), model.as_ref())? {
                        model = Some(m);
                    }
                }
                if let Some(p) = cli.print.clone() {
                    let a = headless::PrintArgs { prompt: p, json: cli.json, mode, model, yes: cli.yes, budget: cli.budget, resume: cli.resume.clone(), repo: cli.repo.clone(), proof };
                    return headless::run(cli.data_dir.clone(), a).await;
                }
                if repl {
                    if std::env::var_os("THRONG_CLASSIC").is_some() {
                        return repl::run(cli.data_dir.clone()).await;
                    }
                    let a = tui::TuiArgs { resume: cli.resume.clone(), mode, model, budget: cli.budget, repo: cli.repo.clone(), proof };
                    return tui::run(cli.data_dir.clone(), a).await;
                }
                match cli.cmd.expect("subcommand") {
                    Cmd::App(_) => {
                        eprintln!("throng: this build has no desktop app (built without the `desktop` feature). Run `throng serve` and open the URL it prints.");
                        Ok(2)
                    }
                    Cmd::Cache { cmd: CacheCmd::Serve { port, dir, token_env } } => cache_serve::serve(port, dir, token_env).await,
                    Cmd::Doctor { repo } => setup::doctor(repo),
                    Cmd::Mcp => mcp::serve(cli.data_dir.clone()).await,
                    Cmd::Acp { setup: true, .. } => setup::interactive(cli.repo.clone()),
                    Cmd::Acp { model: m, mode: md, setup: false } => {
                        let model = match m.as_deref() {
                            Some(m) => Some(throng_harness::session::config::ModelSpec::parse(m).ok_or_else(|| anyhow::anyhow!("--model must be provider/model, e.g. claude-code/sonnet"))?),
                            None => model,
                        };
                        let mode = match md.as_deref() {
                            Some(m) => Some(throng_harness::session::Mode::parse(m).ok_or_else(|| anyhow::anyhow!("--mode must be verified, ask or plan"))?),
                            None => mode,
                        };
                        acp::serve(cli.data_dir.clone(), acp::AcpArgs { model, mode }).await
                    }
                    Cmd::Run(a) => cli::run(a, cli.data_dir.clone()).await,
                    Cmd::Ci(a) => ci::run(a, cli.data_dir.clone()).await,
                    Cmd::Check { repo, profile, json } => cli::check(repo, profile, json, cli.data_dir.clone()).await,
                    Cmd::Badge { repo, out, format, profile } => badge::run(repo, out, format, profile, cli.data_dir.clone()).await,
                    Cmd::Grade { repo, baseline, save, groups, json, agent } => cli::grade(repo, baseline, save, groups, json, agent, cli.data_dir.clone()).await,
                    Cmd::Evolve(a) => evolve_cli::run(a, cli.data_dir.clone()).await,
                    Cmd::Eval { cmd } => eval_cli::run(cmd).await,
                    Cmd::Objective { cmd } => objective_cli::run(cmd),
                    Cmd::Decide { cmd } => decide_cli::run_async(cmd).await,
                    Cmd::Gate(a) => decide_cli::gate(a),
                    Cmd::Discover { cmd } => discover_cli::run(cmd),
                    #[cfg(feature = "node")]
                    Cmd::Economy { common, cmd } => tokio::task::spawn_blocking(move || economy_cli::run(common, cmd)).await?,
                    #[cfg(not(feature = "node"))]
                    Cmd::Economy { .. } => Ok(node_only("economy")),
                    #[cfg(not(feature = "node"))]
                    Cmd::Worker { .. } => Ok(node_only("worker")),
                    #[cfg(not(feature = "node"))]
                    Cmd::Remote { .. } => Ok(node_only("remote")),
                    Cmd::Gc { dry_run, max_gb, json } => gc::run(cli.data_dir.clone(), dry_run, max_gb, json),
                    Cmd::Scout { cmd } => scout_cli::run(cmd).await,
                    Cmd::Models { cmd, all, json } => cli::models(cmd, all, json, cli.data_dir.clone()).await,
                    Cmd::Stats { repo, json } => cli::stats(repo, json, cli.data_dir.clone()),
                    Cmd::Knowledge { repo, json } => cli::knowledge(repo, json, cli.data_dir.clone()),
                    Cmd::Vault { cmd } => match cmd {
                        VaultCmd::Set { paths } => {
                            let config = throng_harness::session::config::save_vault_paths(&paths)?;
                            println!("Saved vault paths in {}. Run throng vault status to verify. Restart running Throng sessions to reload.", config.display());
                            Ok(0)
                        }
                        VaultCmd::Status { repo, json } => cli::vault_status(repo, json, cli.data_dir.clone()),
                        VaultCmd::Search { query, repo } => cli::vault_search(repo, &query, cli.data_dir.clone()),
                        VaultCmd::Read { path, repo } => cli::vault_read(repo, &path, cli.data_dir.clone()),
                    },
                    Cmd::Sandbox { repo, reset_labels } => {
                        use throng_engine::sandbox;
                        if reset_labels {
                            let cleared = sandbox::reset_labels(cli.data_dir.as_deref())?;
                            println!("removed sandbox labels from {} path(s)", cleared.len());
                            for p in cleared {
                                println!("  {}", p.display());
                            }
                        }
                        let level = sandbox::Level::resolve(Some(&repo));
                        println!("sandbox {}", sandbox::summary(level, true));
                        Ok(0)
                    }
                    Cmd::ExportTraces { out, repo, since, only_verified, format } => cli::export_traces(out, repo, since, only_verified, format, cli.data_dir.clone()),
                    Cmd::Forge { request } => cli::forge(request, cli.data_dir.clone()).await,
                    Cmd::Forged => {
                        println!("{}", serde_json::to_string_pretty(&forge::listing())?);
                        Ok(0)
                    }
                    #[cfg(feature = "node")]
                    Cmd::Worker { join, name, slots, state, discover, relay, relay_key } => {
                        let a = worker::WorkerArgs { join, name, slots, state, discover, relay, relay_key };
                        tokio::task::spawn_blocking(move || worker::run(a)).await?
                    }
                    #[cfg(feature = "node")]
                    Cmd::Remote { join, state, args } => {
                        let a = worker::RemoteArgs { join, state, cmd: args };
                        tokio::task::spawn_blocking(move || worker::remote(a)).await?
                    }
                    Cmd::Serve { port, token, exit_with_stdin } => {
                        let core = core::Core::new(cli.data_dir.clone());
                        bridge::serve(core, port, token, exit_with_stdin).await?;
                        Ok(0)
                    }
                    Cmd::BenchLlm(a) => bench::llm(a, cli.data_dir.clone()).await,
                    Cmd::BenchRuntime(a) => bench::runtime(a, cli.data_dir.clone()).await,
                    #[cfg(feature = "arena")]
                    Cmd::Arena { cmd } => arena_cli::run(cmd, cli.data_dir.clone()).await,
                }
            }
            .await;
            match res {
                Ok(c) => c,
                Err(e) => {
                    if json_result {
                        println!("{}", headless::error_result(&format!("{e:#}"), 1, None));
                    }
                    eprintln!("throng: {e:#}");
                    1
                }
            }
        })
    };
    rt.shutdown_timeout(std::time::Duration::from_secs(2));
    std::process::exit(code);
}

/// A coordinator or Economic Node command in a build without them: one line
/// that says which build has it. Exit 2.
#[cfg(not(feature = "node"))]
fn node_only(cmd: &str) -> i32 {
    eprintln!(
        "throng {cmd}: not in this build. It is in the node build: the throng-node-<target> archive of a Linux release, or `cargo install throng --locked --no-default-features --features node`."
    );
    2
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
