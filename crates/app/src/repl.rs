//! Terminal mode: `cd` into a repo, run `throng`, and talk to it.
//!
//! Type a goal and a swarm works on the current repository while a live status
//! line shows the agents, the model and the engine. When it finishes you get
//! the verified diff and can `/apply` it. Slash commands change settings.

use crate::core::Core;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use throng_harness::events::{AgentState, SwarmEvent};

// ---------- styling ----------

const RESET: &str = "\x1b[0m";
const DIM: &str = "\x1b[2m";
const BOLD: &str = "\x1b[1m";
const ITAL: &str = "\x1b[3m";
const RED: &str = "\x1b[38;5;203m";
const GREEN: &str = "\x1b[38;5;78m";
const AMBER: &str = "\x1b[38;5;215m";
const BLUE: &str = "\x1b[38;5;111m";
const VIOLET: &str = "\x1b[38;5;141m";
const GREY: &str = "\x1b[38;5;245m";
const AGENT_HUES: [u8; 8] = [111, 141, 215, 78, 175, 116, 222, 147];

fn agent_tag(id: &str) -> String {
    let n: usize = id.bytes().fold(0usize, |a, b| a.wrapping_mul(31).wrapping_add(b as usize));
    format!("\x1b[38;5;{}m{:<6}{RESET}", AGENT_HUES[n % AGENT_HUES.len()], id)
}

#[cfg(windows)]
pub(crate) fn enable_vt() {
    use windows_sys::Win32::System::Console::{GetConsoleMode, GetStdHandle, SetConsoleMode, ENABLE_VIRTUAL_TERMINAL_PROCESSING, STD_OUTPUT_HANDLE};
    unsafe {
        let h = GetStdHandle(STD_OUTPUT_HANDLE);
        let mut mode = 0;
        if GetConsoleMode(h, &mut mode) != 0 {
            SetConsoleMode(h, mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING);
        }
        windows_sys::Win32::System::Console::SetConsoleOutputCP(65001);
    }
}
#[cfg(not(windows))]
pub(crate) fn enable_vt() {}

fn term_width() -> usize {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::System::Console::{GetConsoleScreenBufferInfo, GetStdHandle, CONSOLE_SCREEN_BUFFER_INFO, STD_OUTPUT_HANDLE};
        let mut i: CONSOLE_SCREEN_BUFFER_INFO = std::mem::zeroed();
        if GetConsoleScreenBufferInfo(GetStdHandle(STD_OUTPUT_HANDLE), &mut i) != 0 {
            return (i.srWindow.Right - i.srWindow.Left + 1).max(40) as usize;
        }
    }
    std::env::var("COLUMNS").ok().and_then(|c| c.parse().ok()).unwrap_or(100)
}

fn clip(s: &str, n: usize) -> String {
    let s = s.replace(['\n', '\r'], " ");
    if s.chars().count() <= n {
        s
    } else {
        format!("{}…", s.chars().take(n.saturating_sub(1)).collect::<String>())
    }
}

/// Writes event lines above a status line that is redrawn in place.
struct Screen {
    status: String,
    live: bool,
}

impl Screen {
    fn line(&mut self, s: &str) {
        let mut o = std::io::stdout().lock();
        let _ = write!(o, "\r\x1b[2K{s}\n");
        if self.live {
            let _ = write!(o, "{}", self.status);
        }
        let _ = o.flush();
    }
    fn set_status(&mut self, s: String) {
        self.status = s;
        let mut o = std::io::stdout().lock();
        let _ = write!(o, "\r\x1b[2K{}", self.status);
        let _ = o.flush();
    }
    fn end(&mut self) {
        self.live = false;
        let mut o = std::io::stdout().lock();
        let _ = write!(o, "\r\x1b[2K");
        let _ = o.flush();
    }
}

// ---------- settings ----------

#[derive(Serialize, Deserialize, Clone)]
struct Settings {
    provider: String,
    model: Option<String>,
    base_url: Option<String>,
    agents: usize,
    pattern: String,
    max_steps: Option<usize>,
    budget_tokens: Option<u64>,
    verbose: bool,
    #[serde(default = "three")]
    rounds: usize,
    #[serde(default = "both")]
    ambition: String,
}

fn both() -> String {
    "both".into()
}

fn three() -> usize {
    3
}

impl Default for Settings {
    fn default() -> Self {
        Settings { provider: "ollama".into(), model: None, base_url: None, agents: 6, pattern: "fanout".into(), max_steps: None, budget_tokens: None, verbose: false, rounds: 3, ambition: both() }
    }
}

fn settings_path(data: &Path) -> PathBuf {
    data.join("terminal.json")
}

fn load_settings(data: &Path) -> Settings {
    std::fs::read_to_string(settings_path(data)).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

fn save_settings(data: &Path, s: &Settings) {
    let _ = std::fs::create_dir_all(data);
    let _ = std::fs::write(settings_path(data), serde_json::to_string_pretty(s).unwrap_or_default());
}

pub(crate) fn repo_root(cwd: &Path) -> PathBuf {
    let mut p = cwd.to_path_buf();
    loop {
        if p.join(".git").exists() {
            return p;
        }
        if !p.pop() {
            return cwd.to_path_buf();
        }
    }
}

// ---------- the session ----------

pub(crate) struct Session {
    core: Arc<Core>,
    repo: PathBuf,
    data: PathBuf,
    set: Settings,
    last: Option<String>,
}

pub async fn run(data_dir: Option<PathBuf>) -> anyhow::Result<i32> {
    enable_vt();
    let cwd = std::env::current_dir()?;
    let repo = repo_root(&cwd);
    let core = Core::new(data_dir.clone());
    let data = data_dir.unwrap_or_else(throng_engine::default_data_dir);
    let set = load_settings(&data);
    let mut s = Session { core, repo, data: data.clone(), set, last: None };
    s.banner().await;

    let mut rl = rustyline::DefaultEditor::new()?;
    let hist = data.join("terminal_history.txt");
    let _ = rl.load_history(&hist);
    let mut ctrl_c = 0;
    loop {
        let prompt = format!("{BOLD}❯{RESET} ");
        let line = tokio::task::block_in_place(|| rl.readline(&prompt));
        match line {
            Ok(l) => {
                ctrl_c = 0;
                let l = l.trim().to_string();
                if l.is_empty() {
                    continue;
                }
                let _ = rl.add_history_entry(l.as_str());
                let _ = rl.save_history(&hist);
                if let Some(cmd) = l.strip_prefix('/') {
                    if !s.command(cmd).await {
                        break;
                    }
                } else {
                    s.swarm(&l, None).await;
                }
            }
            Err(rustyline::error::ReadlineError::Interrupted) => {
                ctrl_c += 1;
                if ctrl_c >= 2 {
                    break;
                }
                println!("{DIM}(press ctrl-c again or type /exit to quit){RESET}");
            }
            Err(rustyline::error::ReadlineError::Eof) => break,
            Err(e) => {
                eprintln!("input error: {e}");
                break;
            }
        }
    }
    save_settings(&s.data, &s.set);
    Ok(0)
}

impl Session {
    /// The swarm-command handler on its own, for the conversational terminal.
    pub(crate) fn new(core: Arc<Core>, repo: PathBuf, data: PathBuf) -> Session {
        let set = load_settings(&data);
        Session { core, repo, data, set, last: None }
    }

    fn model(&self) -> String {
        self.set.model.clone().unwrap_or_else(|| crate::core::default_model(&self.set.provider).to_string())
    }

    async fn banner(&self) {
        let env = self.core.env_info().await;
        let lanes = env["topology"]["lanes"].as_array().map(|a| a.len()).unwrap_or(0);
        let fast = env["topology"]["lanes"].as_array().map(|a| a.iter().filter(|l| l["perf"].as_bool() == Some(true)).count()).unwrap_or(0);
        let w = term_width().min(92);
        let rule = "─".repeat(w.saturating_sub(2));
        println!("{GREY}╭{rule}╮{RESET}");
        println!("{GREY}│{RESET} {ITAL}{BOLD}throng{RESET} {DIM}{}{RESET}", crate::core::VERSION);
        println!("{GREY}│{RESET} {DIM}repo{RESET}    {}", self.repo.display());
        println!("{GREY}│{RESET} {DIM}model{RESET}   {} / {}", self.set.provider, self.model());
        println!("{GREY}│{RESET} {DIM}swarm{RESET}   {} agents · {}", self.set.agents, self.set.pattern);
        let ollama = if env["ollama"]["reachable"].as_bool() == Some(true) {
            let models: Vec<String> = env["ollama"]["models"].as_array().map(|a| a.iter().filter_map(|m| m.as_str().map(String::from)).collect()).unwrap_or_default();
            let have = models.iter().any(|m| m == &self.model() || m.starts_with(&format!("{}:", self.model())));
            if self.set.provider == "ollama" && !have {
                format!("{AMBER}running, but {} is not pulled (ollama pull {}){RESET}", self.model(), self.model())
            } else {
                format!("running, {} model(s)", models.len())
            }
        } else {
            format!("{AMBER}not running{RESET}")
        };
        println!("{GREY}│{RESET} {DIM}machine{RESET} {lanes} lanes ({fast} fast) · ollama {ollama}");
        let k = self.core.knowledge(&self.repo).view();
        let live = k["lessons"].as_array().map(|a| a.iter().filter(|l| l["retired"] != true).count()).unwrap_or(0);
        let agents = k["agents"].as_u64().unwrap_or(0);
        let knows = if agents == 0 { format!("{DIM}nothing yet, it learns as swarms work here{RESET}") } else { format!("{live} lesson(s) from {agents} agent(s) · /knowledge") };
        println!("{GREY}│{RESET} {DIM}knows{RESET}   {knows}");
        println!("{GREY}╰{rule}╯{RESET}");
        println!("{DIM}Type a goal and press enter, or {RESET}/improve{DIM} to let the swarm make this project better on its own. /help for commands.{RESET}");
        println!();
    }

    /// Returns false to quit.
    pub(crate) async fn command(&mut self, cmd: &str) -> bool {
        let mut parts = cmd.splitn(2, ' ');
        let name = parts.next().unwrap_or("");
        let arg = parts.next().unwrap_or("").trim();
        match name {
            "exit" | "quit" | "q" => return false,
            "help" | "?" => {
                let rows = [
                    ("<goal>", "start a swarm on this repo"),
                    ("/improve [focus]", "make this project better: rounds of plan, work, verify, learn"),
                    ("/rounds N", "improve rounds (default 3)"),
                    ("/aim grow|fix|both", "improve: build new features and tools, harden what exists, or both (default)"),
                    ("/knowledge", "what the swarm has learned about this project"),
                    ("/tools", "tools agents asked you to install"),
                    ("/installed NAME", "mark a requested tool installed (or it is detected on PATH)"),
                    ("/dismiss NAME", "decline a tool request"),
                    ("/forget", "wipe this project's knowledge"),
                    ("/agents N", "how many agents (1-5000)"),
                    ("/pattern P", "fanout | map | pipeline | continuous"),
                    ("/provider P", "ollama | anthropic | openai"),
                    ("/model NAME", "model for the provider (/model to list)"),
                    ("/key KEY", "API key for the current hosted provider (this session only)"),
                    ("/url URL", "base URL for an OpenAI-compatible server"),
                    ("/steps N", "tool steps per agent"),
                    ("/budget N", "stop after N tokens (0 = no limit)"),
                    ("/verify [profile]", "run this repo's tests through the engine (cached)"),
                    ("/status", "state of the last swarm"),
                    ("/agent ID", "what one agent did"),
                    ("/diff", "the last verified change"),
                    ("/apply", "write the last verified change into your files"),
                    ("/verbose", "toggle printing every tool call"),
                    ("/app", "open the desktop app"),
                    ("/mcp", "how to use throng from Claude Code"),
                    ("/exit", "quit"),
                ];
                for (k, v) in rows {
                    println!("  {BOLD}{k:<18}{RESET} {DIM}{v}{RESET}");
                }
            }
            "agents" | "n" => match arg.parse::<usize>() {
                Ok(n) if (1..=5000).contains(&n) => {
                    self.set.agents = n;
                    println!("{DIM}agents{RESET} {n}");
                }
                _ => println!("{RED}usage: /agents 1-5000{RESET}"),
            },
            "pattern" => match arg {
                "fanout" | "map" | "pipeline" | "continuous" => {
                    self.set.pattern = arg.into();
                    println!("{DIM}pattern{RESET} {arg}");
                }
                _ => println!("{RED}usage: /pattern fanout|map|pipeline|continuous{RESET}"),
            },
            "provider" => match arg {
                "ollama" | "anthropic" | "openai" => {
                    self.set.provider = arg.into();
                    self.set.model = None;
                    println!("{DIM}provider{RESET} {arg} · model {}", self.model());
                }
                _ => println!("{RED}usage: /provider ollama|anthropic|openai{RESET}"),
            },
            "model" => {
                if arg.is_empty() {
                    let r = self.core.call("models", json!({"kind": self.set.provider, "base_url": self.set.base_url})).await;
                    match r {
                        Ok(Value::Array(a)) => {
                            for m in a.iter().filter_map(|m| m.as_str()) {
                                println!("  {}{m}{RESET}", if m == self.model() { GREEN } else { "" });
                            }
                        }
                        Ok(_) => {}
                        Err(e) => println!("{RED}{e:#}{RESET}"),
                    }
                } else {
                    self.set.model = Some(arg.into());
                    println!("{DIM}model{RESET} {arg}");
                }
            }
            "key" => {
                if arg.is_empty() {
                    println!("{RED}usage: /key <api key>{RESET}");
                } else {
                    let _ = self.core.call("set_key", json!({"kind": self.set.provider, "key": arg})).await;
                    println!("{DIM}key set for {} (kept in memory only){RESET}", self.set.provider);
                }
            }
            "url" => {
                self.set.base_url = if arg.is_empty() { None } else { Some(arg.into()) };
                println!("{DIM}base url{RESET} {}", self.set.base_url.as_deref().unwrap_or("(default)"));
            }
            "steps" => match arg.parse::<usize>() {
                Ok(n) if (2..=200).contains(&n) => self.set.max_steps = Some(n),
                _ => println!("{RED}usage: /steps 2-200{RESET}"),
            },
            "budget" => match arg.parse::<u64>() {
                Ok(0) => self.set.budget_tokens = None,
                Ok(n) => self.set.budget_tokens = Some(n),
                _ => println!("{RED}usage: /budget <tokens>{RESET}"),
            },
            "verbose" => {
                self.set.verbose = !self.set.verbose;
                println!("{DIM}verbose{RESET} {}", self.set.verbose);
            }
            "improve" | "better" | "make-better" => {
                self.swarm(arg, Some("improve")).await;
            }
            "rounds" => match arg.parse::<usize>() {
                Ok(n) if (1..=1000).contains(&n) => {
                    self.set.rounds = n;
                    println!("{DIM}rounds{RESET} {n}");
                }
                _ => println!("{RED}usage: /rounds 1-1000{RESET}"),
            },
            "aim" | "ambition" => match throng_harness::Ambition::parse(arg) {
                Ok(_) if !arg.is_empty() => {
                    self.set.ambition = arg.to_ascii_lowercase();
                    println!("{DIM}improve aims for{RESET} {}", self.set.ambition);
                }
                _ => println!("{RED}usage: /aim grow|fix|both{RESET} {DIM}(now {}){RESET}", self.set.ambition),
            },
            "knowledge" | "learned" | "k" => self.knowledge(),
            "tools" => self.tools(),
            "installed" | "dismiss" => {
                let status = if name == "installed" { throng_harness::requests::RequestStatus::Installed } else { throng_harness::requests::RequestStatus::Dismissed };
                if arg.is_empty() {
                    println!("{RED}usage: /{name} <tool name or id>{RESET}");
                } else if self.core.tool_requests().set_status(arg, status) {
                    println!("{DIM}{arg}: {name}{RESET}");
                } else {
                    println!("{RED}no request for {arg}{RESET}");
                }
            }
            "forget" => {
                self.core.knowledge(&self.repo).forget();
                println!("{DIM}forgot everything about {}{RESET}", self.repo.display());
            }
            "verify" | "check" | "test" => self.verify(if arg.is_empty() { None } else { Some(arg) }).await,
            "status" => self.status(),
            "agent" => self.agent(arg).await,
            "diff" => match self.last.as_deref().and_then(|id| self.core.patch_text(id)) {
                Some(p) => print_diff(&p, usize::MAX),
                None => println!("{DIM}no change yet{RESET}"),
            },
            "apply" => match self.core.apply(self.last.as_deref()) {
                Ok(files) => println!("{GREEN}applied{RESET} {}", files.join(", ")),
                Err(e) => println!("{RED}{e:#}{RESET}"),
            },
            "app" | "ui" => match std::env::current_exe().and_then(|exe| std::process::Command::new(exe).arg("app").spawn()) {
                Ok(_) => println!("{DIM}opening the desktop app{RESET}"),
                Err(e) => println!("{RED}{e}{RESET}"),
            },
            "mcp" => {
                let exe = std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_else(|_| "throng".into());
                println!("Give Claude Code the throng tools (swarm, status, result, apply, verify):");
                println!("  {BOLD}claude mcp add throng --scope user -- \"{exe}\" mcp{RESET}");
            }
            "clear" | "cls" => print!("\x1b[2J\x1b[H"),
            other => println!("{RED}unknown command /{other}{RESET} {DIM}(try /help){RESET}"),
        }
        save_settings(&self.data, &self.set);
        true
    }

    async fn verify(&self, profile: Option<&str>) {
        let t = Instant::now();
        println!("{VIOLET}⏺{RESET} verifying {} {DIM}{}{RESET}", self.repo.display(), profile.unwrap_or(""));
        match self.core.engine_check(&self.repo, profile, "terminal").await {
            Ok(r) => {
                for u in &r.units {
                    let mark = if u.ok { format!("{GREEN}✓{RESET}") } else { format!("{RED}✗{RESET}") };
                    println!(
                        "  {GREY}⎿{RESET} {mark} {:<34} {DIM}{} passed{}{}{RESET}",
                        u.unit,
                        u.passed,
                        if u.failed > 0 { format!(", {RED}{} failed{RESET}{DIM}", u.failed) } else { String::new() },
                        if u.cached { "  cached" } else { "" }
                    );
                    if !u.ok {
                        for l in u.output_tail.lines().rev().take(12).collect::<Vec<_>>().into_iter().rev() {
                            println!("      {DIM}{l}{RESET}");
                        }
                    }
                }
                let c = if r.ok { GREEN } else { RED };
                println!("  {c}{}{RESET} {DIM}({:.1}s){RESET}", r.summary, t.elapsed().as_secs_f64());
            }
            Err(e) => println!("  {RED}{e:#}{RESET}"),
        }
    }

    fn status(&self) {
        let Some(id) = &self.last else {
            println!("{DIM}no swarm yet{RESET}");
            return;
        };
        let Some(sw) = self.core.swarm(Some(id)) else { return };
        let snap = sw.snapshot.lock().clone();
        println!("{BOLD}{}{RESET} {} · {}", snap.id, snap.status, clip(&snap.goal, 80));
        for a in snap.agents.iter().take(80) {
            println!(
                "  {} {:<9} {DIM}{} steps · {} tokens · {} file(s){RESET} {}",
                agent_tag(&a.id),
                format!("{:?}", a.state).to_lowercase(),
                a.steps,
                a.tokens,
                a.files,
                clip(if a.summary.is_empty() { &a.detail } else { &a.summary }, 60)
            );
        }
        if snap.agents.len() > 80 {
            println!("  {DIM}… {} more{RESET}", snap.agents.len() - 80);
        }
    }

    async fn agent(&self, id: &str) {
        if id.is_empty() {
            println!("{RED}usage: /agent w-3{RESET}");
            return;
        }
        match self.core.call("agent", json!({"id": self.last, "agent": id})).await {
            Ok(v) => {
                for it in v["items"].as_array().cloned().unwrap_or_default() {
                    match it["kind"].as_str().unwrap_or("") {
                        "task" => println!("{BLUE}task{RESET} {}", it["task"].as_str().unwrap_or("")),
                        "text" => {
                            let t = it["text"].as_str().unwrap_or("").trim().to_string();
                            if !t.is_empty() {
                                println!("{}", t);
                            }
                        }
                        "tool" => {
                            let ok = it["ok"].as_bool();
                            let c = match ok {
                                Some(true) => GREEN,
                                Some(false) => RED,
                                None => AMBER,
                            };
                            println!("  {c}●{RESET} {BOLD}{}{RESET} {DIM}{}{RESET}", it["name"].as_str().unwrap_or(""), clip(it["args"].as_str().unwrap_or(""), 100));
                            if let Some(d) = it["diff"].as_str() {
                                print_diff(d, 40);
                            } else if let Some(r) = it["result"].as_str() {
                                println!("    {DIM}{}{RESET}", clip(r, 160));
                            }
                        }
                        "check" => println!("  {VIOLET}check{RESET} {}", it["check"]["summary"].as_str().unwrap_or("")),
                        "guard" => println!("  {AMBER}guard{RESET} {}", it["event"]["detail"].as_str().unwrap_or("")),
                        "done" => println!("{BOLD}done{RESET} {} {}", it["state"].as_str().unwrap_or(""), it["summary"].as_str().unwrap_or("")),
                        _ => {}
                    }
                }
            }
            Err(e) => println!("{RED}{e:#}{RESET}"),
        }
    }

    fn tools(&self) {
        let list = self.core.tool_requests().list();
        if list.is_empty() {
            println!("{DIM}no tool requests yet. Agents ask for tools they know would help; you decide what to install.{RESET}");
            return;
        }
        println!("{BOLD}tools the swarm asked for{RESET} {DIM}· you install them; throng notices when they appear on PATH{RESET}");
        for r in &list {
            let (c, st) = match r.status {
                throng_harness::requests::RequestStatus::Open => (AMBER, "wanted"),
                throng_harness::requests::RequestStatus::Installed => (GREEN, "installed"),
                throng_harness::requests::RequestStatus::Dismissed => (GREY, "dismissed"),
            };
            println!("  {c}{st:<9}{RESET} {BOLD}{}{RESET} {DIM}· {} vote(s){RESET}", r.name, r.asked_by.len());
            if !r.install.is_empty() && r.status == throng_harness::requests::RequestStatus::Open {
                println!("            {DIM}install:{RESET} {}", r.install);
            }
            for why in r.reasons.iter().take(3) {
                println!("            {DIM}why: {}{RESET}", clip(why, term_width().saturating_sub(20)));
            }
        }
    }

    fn knowledge(&self) {
        let k = self.core.knowledge(&self.repo).view();
        let lessons = k["lessons"].as_array().cloned().unwrap_or_default();
        println!("{BOLD}what throng knows about this project{RESET} {DIM}· {} agents · {} verified · {} improve rounds{RESET}", k["agents"], k["verified"], k["cycles"]);
        if lessons.is_empty() {
            println!("  {DIM}no lessons yet. Agents write them when they finish; /improve writes more after every round.{RESET}");
        }
        for l in lessons.iter().take(40) {
            let n = l["shown"].as_u64().unwrap_or(0) + l["held"].as_u64().unwrap_or(0);
            let eff = l["effect"].as_f64().unwrap_or(0.0);
            let tag = if l["retired"] == true {
                format!("{RED}retired{RESET}")
            } else if n >= 4 {
                let c = if eff > 0.05 {
                    GREEN
                } else if eff < -0.05 {
                    RED
                } else {
                    GREY
                };
                format!("{c}{:+.0}%{RESET} {DIM}n={n}{RESET}", eff * 100.0)
            } else {
                format!("{DIM}new{RESET}")
            };
            println!("  {tag:<22} {}", clip(l["text"].as_str().unwrap_or(""), term_width().saturating_sub(30)));
        }
        if let Some(b) = k["breaks"].as_object() {
            for (f, t) in b.iter().take(8) {
                let tests: Vec<String> = t.as_object().map(|o| o.keys().take(4).cloned().collect()).unwrap_or_default();
                println!("  {AMBER}fragile{RESET} {f} {DIM}breaks {}{RESET}", tests.join(", "));
            }
        }
        println!("  {DIM}full record: {}{RESET}", std::path::Path::new(k["dir"].as_str().unwrap_or("")).join("KNOWLEDGE.md").display());
        println!("  {DIM}effect = change in success rate for agents shown the lesson vs agents it was withheld from{RESET}");
    }

    pub(crate) async fn swarm(&mut self, goal: &str, pattern: Option<&str>) {
        let pattern = pattern.unwrap_or(&self.set.pattern).to_string();
        let mut args = json!({
            "repo": self.repo, "goal": goal, "agents": self.set.agents, "pattern": pattern, "rounds": self.set.rounds, "ambition": self.set.ambition,
            "provider": self.set.provider, "model": self.set.model, "base_url": self.set.base_url,
            "max_steps": self.set.max_steps, "budget_tokens": self.set.budget_tokens,
        });
        if pattern == "map" {
            args["items"] = Value::Null;
        }
        let t0 = Instant::now();
        let id = match self.core.start(args).await {
            Ok(id) => id,
            Err(e) => {
                println!("{RED}could not start: {e:#}{RESET}");
                return;
            }
        };
        self.last = Some(id.clone());
        let sw = self.core.swarm(Some(&id)).expect("swarm");
        println!(
            "{BLUE}⏺{RESET} {BOLD}swarm {id}{RESET} {DIM}· {} agents · {} · {}/{}{RESET}",
            sw.spec.agents,
            format!("{:?}", sw.spec.pattern).to_lowercase(),
            sw.spec.provider.kind,
            sw.spec.provider.model
        );
        let big = sw.spec.agents > 24;
        let mut rx = sw.subscribe();
        let screen = Arc::new(parking_lot::Mutex::new(Screen { status: String::new(), live: true }));

        // Live status line.
        let core = self.core.clone();
        let sc = screen.clone();
        let sid = id.clone();
        let ticker = tokio::spawn(async move {
            let frames = ["✻", "✺", "✹", "✸", "✷", "✶", "✵", "✴"];
            let mut i = 0usize;
            loop {
                tokio::time::sleep(Duration::from_millis(160)).await;
                i += 1;
                let m = core.metrics();
                let sw = &m["swarm"];
                if sw["id"].as_str() != Some(sid.as_str()) {
                    continue;
                }
                let e = &m["engine"];
                let req = e["requests"].as_u64().unwrap_or(0);
                let served = e["hits"].as_u64().unwrap_or(0) + e["coalesced"].as_u64().unwrap_or(0);
                let pct = if req > 0 { served * 100 / req } else { 0 };
                let secs = t0.elapsed().as_secs();
                let line = format!(
                    "{AMBER}{}{RESET} {BOLD}{}{RESET} working {GREY}·{RESET} {GREEN}{}{RESET} verified {GREY}·{RESET} {RED}{}{RESET} failed {GREY}·{RESET} {:.0} tok/s {GREY}·{RESET} {} checks, {}% cached {GREY}·{RESET} {}:{:02} {DIM}(ctrl-c to stop){RESET}",
                    frames[i % frames.len()],
                    sw["alive"].as_u64().unwrap_or(0),
                    sw["verified"].as_u64().unwrap_or(0),
                    sw["failed"].as_u64().unwrap_or(0),
                    m["llm"]["tokens_per_sec"].as_f64().unwrap_or(0.0),
                    req,
                    pct,
                    secs / 60,
                    secs % 60,
                );
                sc.lock().set_status(line);
            }
        });

        // ctrl-c stops the swarm, not the session.
        let sw2 = sw.clone();
        let stopper = tokio::spawn(async move {
            if tokio::signal::ctrl_c().await.is_ok() {
                sw2.stop();
            }
        });

        let verbose = self.set.verbose;
        let w = term_width();
        let mut spawned = 0usize;
        loop {
            let e = match rx.recv().await {
                Ok(e) => e,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => break,
            };
            let line = match &e {
                SwarmEvent::AgentSpawned { agent, role, task, .. } => {
                    spawned += 1;
                    if big && spawned > 6 {
                        None
                    } else if role != "worker" || sw.spec.agents <= 1 || pattern != "fanout" {
                        Some(format!("  {GREY}⎿{RESET} {} {DIM}{role}: {}{RESET}", agent_tag(agent), clip(task, w.saturating_sub(24))))
                    } else {
                        None
                    }
                }
                SwarmEvent::ToolCall { agent, name, args, .. } if verbose => {
                    Some(format!("  {GREY}⎿{RESET} {} {AMBER}{name}{RESET} {DIM}{}{RESET}", agent_tag(agent), clip(args, w.saturating_sub(30))))
                }
                SwarmEvent::ToolResult { agent, name, ok, diff: Some(d), .. } if !big && (name == "edit_file" || name == "write_file") && *ok => {
                    let (a, r) = d.lines().fold((0, 0), |(a, r), l| {
                        if l.starts_with('+') && !l.starts_with("+++") {
                            (a + 1, r)
                        } else if l.starts_with('-') && !l.starts_with("---") {
                            (a, r + 1)
                        } else {
                            (a, r)
                        }
                    });
                    let file = d.lines().find(|l| l.starts_with("+++")).map(|l| l.trim_start_matches("+++ ").trim_start_matches("b/")).unwrap_or("file");
                    Some(format!("  {GREY}⎿{RESET} {} edited {BOLD}{file}{RESET} {GREEN}+{a}{RESET} {RED}-{r}{RESET}", agent_tag(agent)))
                }
                SwarmEvent::Check { agent, check } if !big || !check.ok => {
                    let passed: u32 = check.units.iter().map(|u| u.passed).sum();
                    let failed: u32 = check.units.iter().map(|u| u.failed).sum();
                    let (c, word) = if check.ok { (GREEN, "pass") } else { (RED, "fail") };
                    Some(format!(
                        "  {GREY}⎿{RESET} {} {c}{word}{RESET} {DIM}{} · {passed} ok{} · {} · {}ms{RESET}",
                        agent_tag(agent),
                        check.profile,
                        if failed > 0 { format!(", {failed} failing") } else { String::new() },
                        check.outcome,
                        check.wait_ms
                    ))
                }
                SwarmEvent::Guard { event } if event.blocked => {
                    Some(format!("  {GREY}⎿{RESET} {} {AMBER}guard stopped{RESET} {DIM}[{}] {}{RESET}", agent_tag(&event.agent), event.rule, clip(&event.detail, 80)))
                }
                SwarmEvent::AgentDone { agent, state, summary, files_changed, added, removed, steps, .. } if !big || *state == AgentState::Verified => {
                    let (c, word) = match state {
                        AgentState::Verified => (GREEN, "✓ verified"),
                        AgentState::Failed => (RED, "✗ failed"),
                        AgentState::Stopped => (GREY, "stopped"),
                        _ => (GREY, "done"),
                    };
                    Some(format!(
                        "  {GREY}⎿{RESET} {} {c}{word}{RESET} {DIM}{steps} steps · {files_changed} file(s) +{added} -{removed}{RESET} {}",
                        agent_tag(agent),
                        clip(summary, w.saturating_sub(58))
                    ))
                }
                SwarmEvent::Merge { agents, ok, detail } => Some(format!("  {GREY}⎿{RESET} merge of {} agent(s) {} {DIM}{}{RESET}", agents.len(), if *ok { "ok" } else { "failed" }, clip(detail, 80))),
                SwarmEvent::Log { level, text } if level != "debug" => Some(format!("  {GREY}⎿ {}{RESET}", clip(text, w.saturating_sub(8)))),
                SwarmEvent::ToolRequested { agent, name, why, votes, .. } => {
                    Some(format!("  {GREY}⎿{RESET} {} {AMBER}wants a tool{RESET} {BOLD}{name}{RESET} {DIM}({votes} vote(s)) {} · /tools{RESET}", agent_tag(agent), clip(why, w.saturating_sub(50))))
                }
                SwarmEvent::Learned { agent, lessons, added } => {
                    let first = lessons.first().map(|l| clip(l, w.saturating_sub(40))).unwrap_or_default();
                    Some(format!(
                        "  {GREY}⎿{RESET} {} {VIOLET}✎ learned{RESET} {DIM}{}{}{RESET} {first}",
                        agent_tag(agent),
                        if *added < lessons.len() { format!("{added} new of {} · ", lessons.len()) } else { String::new() },
                        if lessons.len() > 1 { format!("+{} more · ", lessons.len() - 1) } else { String::new() }
                    ))
                }
                SwarmEvent::SwarmDone { .. } => break,
                _ => None,
            };
            if let Some(l) = line {
                screen.lock().line(&l);
            }
        }
        ticker.abort();
        stopper.abort();
        screen.lock().end();

        let Some(r) = self.core.wait_result(&id, Duration::from_secs(10)).await else {
            println!("{RED}the swarm ended without a result{RESET}");
            return;
        };
        let (c, head) = match r.status.as_str() {
            "verified" => (GREEN, format!("verified · {} of {} agents produced a passing change", r.verified_agents, r.agents)),
            "stopped" => (GREY, "stopped".to_string()),
            "no changes" => (AMBER, "no agent produced a verified change".to_string()),
            s => (AMBER, s.to_string()),
        };
        println!(
            "{c}⏺{RESET} {BOLD}{head}{RESET} {DIM}· {:.1}s · {} tokens{}{RESET}",
            r.wall_ms as f64 / 1000.0,
            r.tokens,
            if r.cost_usd > 0.0 { format!(" · ${:.3}", r.cost_usd) } else { String::new() }
        );
        if let Some(v) = &r.verified {
            println!("  {GREY}⎿{RESET} {}{}{RESET}", if v.ok { GREEN } else { RED }, v.summary);
        }
        if let Some(p) = self.core.patch_text(&id) {
            print_diff(&p, 80);
            if r.verified.as_ref().map(|v| v.ok).unwrap_or(false) {
                println!("{DIM}/apply writes this into your files · /diff shows it all · /agent {} shows how it got there{RESET}", r.winner.as_deref().unwrap_or("ID"));
            }
        } else if r.status != "verified" {
            println!("{DIM}/status shows every agent · /agent ID shows what one did{RESET}");
        }
        if pattern == "improve" {
            let k = sw.knowledge.view();
            let live = k["lessons"].as_array().map(|a| a.iter().filter(|l| l["retired"] != true).count()).unwrap_or(0);
            println!("{VIOLET}✎{RESET} {DIM}the project's knowledge now holds {live} lesson(s) from {} agent(s); the next /improve starts from there · /knowledge{RESET}", k["agents"]);
        }
        println!();
    }
}

fn print_diff(p: &str, max: usize) {
    let lines: Vec<&str> = p.lines().collect();
    for l in lines.iter().take(max) {
        let c = if l.starts_with("+++") || l.starts_with("---") {
            BOLD
        } else if l.starts_with('+') {
            GREEN
        } else if l.starts_with('-') {
            RED
        } else if l.starts_with("@@") {
            VIOLET
        } else {
            DIM
        };
        println!("    {c}{l}{RESET}");
    }
    if lines.len() > max {
        println!("    {DIM}… {} more lines (/diff){RESET}", lines.len() - max);
    }
}
