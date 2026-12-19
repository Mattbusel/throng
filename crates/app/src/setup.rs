//! Getting a model without reading docs.
//!
//! - `throng doctor`: what is installed and signed in, which model throng will
//!   use and why, and the one command that fixes each gap. Exit 0 when a model
//!   is usable, 1 when not.
//! - First run: a bare `throng` (or `throng -p`) with no `--model`, no
//!   configured lead and nothing detected asks once (Claude plan, ChatGPT plan,
//!   API key or Ollama) and saves the choice as `[models] lead` in the user
//!   config. Not in a terminal, it prints the same fixes and exits 1 instead of
//!   asking.

use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use throng_harness::llm::codex_lane::{self, Login};
use throng_harness::session::config::{self, Config, Detected, LocalProviders, ModelSpec};

const KEY_VARS: &[&str] = &["ANTHROPIC_API_KEY", "OPENAI_API_KEY", "GEMINI_API_KEY", "GOOGLE_API_KEY", "OPENROUTER_API_KEY", "DEEPSEEK_API_KEY"];

/// Claude Code's native installer for this OS (the install method Claude
/// Code's setup docs recommend; npm is their advanced option and needs Node).
#[cfg(windows)]
const CLAUDE_INSTALL_CMD: &str = "irm https://claude.ai/install.ps1 | iex";
#[cfg(not(windows))]
const CLAUDE_INSTALL_CMD: &str = "curl -fsSL https://claude.ai/install.sh | bash";
#[cfg(windows)]
const FIX_CLAUDE_INSTALL: &str = "install Claude Code with its native installer, in PowerShell: `irm https://claude.ai/install.ps1 | iex` (then run `claude` once and sign in)";
#[cfg(not(windows))]
const FIX_CLAUDE_INSTALL: &str = "install Claude Code with its native installer: `curl -fsSL https://claude.ai/install.sh | bash` (then run `claude` once and sign in)";
const FIX_CLAUDE_LOGIN: &str = "run `claude` once and sign in with your Claude account";
const FIX_CODEX_INSTALL: &str = "npm install -g @openai/codex   (or install the Codex app), then run `codex login` and sign in with ChatGPT";
const FIX_CODEX_LOGIN: &str = "run `codex login` and sign in with ChatGPT";
const FIX_OLLAMA: &str = "install Ollama from https://ollama.com, then `ollama pull qwen3.5:9b`";

fn env(k: &str) -> Option<String> {
    std::env::var(k).ok()
}

fn repo_dir(repo: Option<&Path>) -> PathBuf {
    repo.map(Path::to_path_buf).unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
}

/// The model a session will start with: the configured lead, else what is detected.
pub enum Pick {
    Configured(ModelSpec),
    Detected(Detected),
    Nothing,
}

pub fn pick(repo: &Path, local: LocalProviders) -> Pick {
    if let Some(s) = Config::load(repo).role("lead") {
        return Pick::Configured(s);
    }
    match config::detect(&env, local) {
        Some(d) => Pick::Detected(d),
        None => Pick::Nothing,
    }
}

fn set_vars() -> Vec<&'static str> {
    KEY_VARS.iter().copied().filter(|k| env(k).map(|v| !v.trim().is_empty()).unwrap_or(false)).collect()
}

fn which(name: &str) -> Option<PathBuf> {
    let exts: Vec<String> = if cfg!(windows) { vec![".exe".into(), ".cmd".into()] } else { vec![String::new()] };
    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).find_map(|d| exts.iter().map(|e| d.join(format!("{name}{e}"))).find(|p| p.is_file()))
}

fn line(ok: bool, what: &str, detail: &str) {
    let mark = if ok { "ok " } else { "-- " };
    if detail.is_empty() {
        println!("  {mark} {what}");
    } else {
        println!("  {mark} {what}: {detail}");
    }
}

/// `throng doctor`.
pub fn doctor(repo: Option<PathBuf>) -> anyhow::Result<i32> {
    let repo = repo_dir(repo.as_deref());
    let claude_exe = throng_harness::claude_code::claude_exe().filter(|p| p.is_file());
    let local = LocalProviders::probe();
    println!("throng {}", env!("CARGO_PKG_VERSION"));
    println!();
    println!("Models");
    match &claude_exe {
        None => line(false, "Claude Code", &format!("not installed. To use your Claude plan: {FIX_CLAUDE_INSTALL}")),
        Some(p) if !local.claude_code => line(false, "Claude Code", &format!("installed ({}) but not signed in: {FIX_CLAUDE_LOGIN}", p.display())),
        Some(_) => line(true, "Claude Code", "signed in (claude-code/sonnet, claude-code/opus, claude-code/haiku use your Claude plan)"),
    }
    codex_line();
    let keys = set_vars();
    if keys.is_empty() {
        line(false, "API keys", "none set (optional: ANTHROPIC_API_KEY, OPENAI_API_KEY, GEMINI_API_KEY, OPENROUTER_API_KEY, DEEPSEEK_API_KEY)");
    } else {
        line(true, "API keys", &keys.join(", "));
    }
    if local.ollama {
        line(true, "Ollama", "running");
    } else if which("ollama").is_some() {
        line(false, "Ollama", "installed but not running: start the Ollama app or `ollama serve`");
    } else {
        line(false, "Ollama", &format!("not installed (optional, free local models): {FIX_OLLAMA}"));
    }
    println!();
    let usable = match pick(&repo, local) {
        Pick::Configured(s) => {
            line(true, "Model", &format!("{s} (set in {})", config_source(&repo)));
            true
        }
        Pick::Detected(d) => {
            line(true, "Model", &format!("{} ({})", d.spec, d.reason));
            true
        }
        Pick::Nothing => {
            line(false, "Model", "none found. Pick one: sign in to Claude Code or Codex, set an API key, or run Ollama (see above)");
            false
        }
    };
    println!();
    println!("Repository");
    let git = which("git");
    line(git.is_some(), "git", if git.is_some() { "installed" } else { "not found: install git from https://git-scm.com" });
    let in_repo = repo.ancestors().any(|d| d.join(".git").exists());
    line(
        in_repo,
        "Folder",
        &if in_repo { format!("{} is in a git repository", repo.display()) } else { format!("{} is not in a git repository: cd into your project (or `git init`)", repo.display()) },
    );
    let level = throng_engine::sandbox::Level::resolve(Some(&repo));
    line(true, "Sandbox", &throng_engine::sandbox::summary(level, true));
    println!();
    println!("  user config  {}", config::user_config_path().display());
    println!();
    if usable && in_repo {
        println!("Ready: run `throng` in your project.");
    } else if usable {
        println!("A model is ready. cd into a git repository and run `throng`.");
    } else {
        println!("Not ready: throng needs a model (any one of the above).");
    }
    Ok(if usable { 0 } else { 1 })
}

/// The Codex line of `throng doctor`: installed or not, signed in with what,
/// and the model throng would use through it.
fn codex_line() {
    let Some(found) = codex_lane::find() else {
        let why = match std::env::var("THRONG_CODEX") {
            Ok(p) if !p.trim().is_empty() => format!("THRONG_CODEX points to {p}, which is not a file"),
            _ => format!("not installed (optional). To use your ChatGPT plan: {FIX_CODEX_INSTALL}"),
        };
        line(false, "Codex", &why);
        return;
    };
    let model = config::default_model("codex");
    let place = if found.via == codex_lane::Via::Path { String::new() } else { format!("; found via {}", found.via.label()) };
    match codex_lane::login(&found.path) {
        Login::No => line(false, "Codex", &format!("installed ({}) but not signed in: {FIX_CODEX_LOGIN}", found.path.display())),
        Login::ChatGpt => line(true, "Codex", &format!("signed in with ChatGPT (codex/{model} uses your ChatGPT plan{place})")),
        Login::ApiKey => line(true, "Codex", &format!("signed in with an API key (codex/{model} is billed to that key{place})")),
        Login::Other => line(true, "Codex", &format!("signed in (codex/{model}{place})")),
    }
}

fn config_source(repo: &Path) -> String {
    let r = config::repo_config_path(repo);
    let has_repo_lead = std::fs::read_to_string(&r).ok().and_then(|t| Config::parse(&t).ok()).and_then(|c| c.role("lead")).is_some();
    if has_repo_lead {
        r.display().to_string()
    } else {
        config::user_config_path().display().to_string()
    }
}

/// `throng --setup`, also what ACP editors run as the terminal sign-in: the
/// doctor report, then, when no model is usable and a person is at the
/// terminal, the one-time model choice. Exit 0 when a model is usable.
pub fn interactive(repo: Option<PathBuf>) -> anyhow::Result<i32> {
    if doctor(repo)? == 0 {
        return Ok(0);
    }
    if !(std::io::stdin().is_terminal() && std::io::stdout().is_terminal()) {
        return Ok(1);
    }
    println!();
    first_run(LocalProviders::probe())?;
    println!("Setup done. Go back to your editor and start a new throng thread.");
    Ok(0)
}

/// Before a session starts: make sure there is a model. Returns the model to
/// use when setup chose one (it is also saved), None when the session's own
/// choice stands, or an error with the fixes when nothing is usable and no
/// terminal can ask.
pub fn ensure_model(repo: Option<&Path>, model: Option<&ModelSpec>) -> anyhow::Result<Option<ModelSpec>> {
    if model.is_some() || std::env::var_os("THRONG_NO_SETUP").is_some() {
        return Ok(None);
    }
    let repo = repo_dir(repo);
    // A configured lead needs no probing (probing may start processes).
    if Config::load(&repo).role("lead").is_some() {
        return Ok(None);
    }
    let local = LocalProviders::probe();
    if !matches!(pick(&repo, local), Pick::Nothing) {
        return Ok(None);
    }
    if !(std::io::stdin().is_terminal() && std::io::stdout().is_terminal()) {
        anyhow::bail!(
            "no model found. Use one of:\n  - your Claude plan: {FIX_CLAUDE_INSTALL}\n  - your ChatGPT plan: {FIX_CODEX_INSTALL}\n  - an API key: set ANTHROPIC_API_KEY (or OPENAI_API_KEY, GEMINI_API_KEY, OPENROUTER_API_KEY, DEEPSEEK_API_KEY)\n  - local models: {FIX_OLLAMA}\nor pass --model provider/model. Then run `throng doctor`: it checks each one and shows what is missing."
        );
    }
    first_run(local).map(Some)
}

fn ask(prompt: &str) -> anyhow::Result<String> {
    print!("{prompt}");
    std::io::stdout().flush()?;
    let mut s = String::new();
    if std::io::stdin().read_line(&mut s)? == 0 {
        anyhow::bail!("setup cancelled");
    }
    Ok(s.trim().to_string())
}

fn first_run(local: LocalProviders) -> anyhow::Result<ModelSpec> {
    println!("throng needs a model to talk to. Which one?");
    println!();
    println!("  1  Claude, on your Claude Pro or Max plan (no API key)");
    println!("  2  ChatGPT, on your ChatGPT plan through Codex (no API key)");
    println!("  3  An API key (Anthropic, OpenAI, Gemini, OpenRouter)");
    println!("  4  Free local models with Ollama");
    println!();
    loop {
        let choice = ask("Choose 1, 2, 3 or 4 (q quits): ")?;
        let spec = match choice.as_str() {
            "1" => setup_claude(local)?,
            "2" => setup_codex(local)?,
            "3" => setup_key()?,
            "4" => setup_ollama(local)?,
            "q" | "Q" => anyhow::bail!("setup cancelled; run `throng doctor` any time"),
            _ => continue,
        };
        let Some(spec) = spec else { continue };
        match config::save_user_lead(&spec) {
            Ok(p) => println!("Saved: throng will use {spec} (in {}). Change it any time with --model or that file.", p.display()),
            Err(e) => println!("Using {spec} for now (could not save the choice: {e})."),
        }
        println!();
        return Ok(spec);
    }
}

fn setup_claude(local: LocalProviders) -> anyhow::Result<Option<ModelSpec>> {
    let spec = ModelSpec::new("claude-code", config::default_model("claude-code"));
    if local.claude_code || config::claude_code_signed_in() {
        return Ok(Some(spec));
    }
    let Some(exe) = throng_harness::claude_code::claude_exe().filter(|p| p.is_file()) else {
        println!();
        println!("Claude Code is not installed. Install it with its native installer, sign in, then run throng again:");
        println!("  {CLAUDE_INSTALL_CMD}");
        println!("  claude");
        println!("`throng doctor` checks the result. Other ways to install: https://code.claude.com/docs/en/setup");
        anyhow::bail!("Claude Code is not installed yet");
    };
    println!();
    println!("Claude Code is installed but not signed in. Starting it now: sign in, then type /exit to come back here.");
    let _ = ask("Press Enter to open Claude Code... ")?;
    let status = std::process::Command::new(&exe).status();
    if status.is_err() || !config::claude_code_signed_in() {
        println!("Still not signed in. Run `claude`, sign in, then run throng again.");
        return Ok(None);
    }
    Ok(Some(spec))
}

fn setup_codex(local: LocalProviders) -> anyhow::Result<Option<ModelSpec>> {
    // Saved as `codex/default`: each run uses the model Codex reports as its default.
    let spec = ModelSpec::new("codex", codex_lane::DEFAULT_ALIAS);
    if local.codex {
        return Ok(Some(spec));
    }
    let Some(exe) = codex_lane::codex_exe() else {
        println!();
        println!("Codex is not installed. Install it, sign in with ChatGPT, then run throng again:");
        println!("  npm install -g @openai/codex   (or install the Codex app)");
        println!("  codex login");
        anyhow::bail!("Codex is not installed yet");
    };
    match codex_lane::refresh_login(&exe) {
        Login::ChatGpt => return Ok(Some(spec)),
        Login::ApiKey | Login::Other => {
            println!("Codex is signed in, but not with ChatGPT: its calls are billed to that login. Using it.");
            return Ok(Some(spec));
        }
        Login::No => {}
    }
    println!();
    println!("Codex is installed but not signed in. Starting `codex login` now: sign in with ChatGPT in the browser it opens.");
    let _ = ask("Press Enter to run codex login... ")?;
    let status = std::process::Command::new(&exe).arg("login").status();
    if status.is_err() || !codex_lane::refresh_login(&exe).signed_in() {
        println!("Still not signed in. Run `codex login`, sign in with ChatGPT, then run throng again.");
        return Ok(None);
    }
    Ok(Some(spec))
}

fn setup_key() -> anyhow::Result<Option<ModelSpec>> {
    if let Some(d) = config::detect(&env, LocalProviders::default()) {
        println!("Found {} ({}).", d.spec, d.reason);
        return Ok(Some(d.spec));
    }
    println!();
    println!("throng reads keys only from environment variables, never from files. Set one, then open a new terminal and run throng:");
    if cfg!(windows) {
        println!("  setx ANTHROPIC_API_KEY \"sk-ant-...\"        (or OPENAI_API_KEY, GEMINI_API_KEY, OPENROUTER_API_KEY)");
    } else {
        println!("  echo 'export ANTHROPIC_API_KEY=sk-ant-...' >> ~/.profile   (or OPENAI_API_KEY, GEMINI_API_KEY, OPENROUTER_API_KEY)");
    }
    anyhow::bail!("no API key set yet");
}

fn setup_ollama(local: LocalProviders) -> anyhow::Result<Option<ModelSpec>> {
    let spec = ModelSpec::new("ollama", config::default_model("ollama"));
    if local.ollama || config::ollama_running() {
        println!("Ollama is running. If you have not yet: `ollama pull {}`", spec.model);
        return Ok(Some(spec));
    }
    println!();
    if which("ollama").is_some() {
        println!("Ollama is installed but not running. Start the Ollama app (or `ollama serve`), then `ollama pull {}` and run throng again.", spec.model);
    } else {
        println!("Install Ollama from https://ollama.com, then `ollama pull {}` and run throng again.", spec.model);
    }
    anyhow::bail!("Ollama is not running yet");
}
