//! `throng` in a terminal: a conversation with the lead agent on the current
//! repo. Output is inline (it stays in the scrollback): streamed markdown,
//! one row per tool call, edits as diffs, checks with the engine badge,
//! swarms as a live block, and a status line. Esc interrupts, Esc Esc
//! rewinds, Shift+Tab cycles the apply mode.

pub mod input;
pub mod keys;
pub mod render;

use crate::core::Core;
use anyhow::Result;
use input::{Shared, COMMANDS};
use keys::{Key, KeyReader};
use render::*;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use throng_harness::events::{AgentState, CheckBrief, SwarmEvent};
use throng_harness::session::config::ModelSpec;
use throng_harness::session::verdict::{self, Outcome, Verdict};
use throng_harness::session::{Mode, Session, SessionEvent, SessionOptions, StatusInfo, TurnOutcome};
use tokio::sync::mpsc;

#[derive(Default, Clone)]
pub struct TuiArgs {
    pub resume: Option<String>,
    pub mode: Option<Mode>,
    pub model: Option<ModelSpec>,
    pub budget: Option<f64>,
    pub repo: Option<PathBuf>,
    pub proof: crate::headless::ProofFlags,
}

struct Tui {
    core: Arc<Core>,
    session: Session,
    shared: Arc<Shared>,
    legacy: crate::repl::Session,
    data: PathBuf,
    repo: PathBuf,
    swarm_agents: Option<usize>,
    prefill: Option<String>,
}

pub async fn run(data_dir: Option<PathBuf>, args: TuiArgs) -> Result<i32> {
    crate::repl::enable_vt();
    let core = Core::new(data_dir);
    let data = core.engine.config().data_dir.clone();
    let repo = match &args.repo {
        Some(r) => r.clone(),
        None => crate::repl::repo_root(&std::env::current_dir()?),
    };
    println!("{DIM}opening {} …{RESET}", repo.display());
    let session = open_session(&core, &repo, &data, &args).await?;
    let shared = Shared::new(session.mode());
    *shared.files.lock() = session.workspace().files().into_iter().map(|f| f.0).collect();
    let mut rl = input::editor(shared.clone())?;
    let hist = data.join("session_history.txt");
    let _ = rl.load_history(&hist);
    let legacy = crate::repl::Session::new(core.clone(), repo.clone(), data.clone());
    let mut t = Tui { core, session, shared, legacy, data, repo, swarm_agents: None, prefill: None };
    t.banner(args.resume.is_some()).await;
    let mut ctrl_c = 0;
    loop {
        if t.shared.mode() != t.session.mode() {
            t.session.set_mode(t.shared.mode());
        }
        println!("{}", t.idle_status());
        let pre = t.prefill.take();
        let line = tokio::task::block_in_place(|| match &pre {
            Some(p) => rl.readline_with_initial("❯ ", (p, "")),
            None => rl.readline("❯ "),
        });
        match line {
            Ok(l) => {
                ctrl_c = 0;
                let l = input::clean(&l);
                if l.is_empty() {
                    continue;
                }
                let _ = rl.add_history_entry(l.as_str());
                let _ = rl.save_history(&hist);
                if let Some(cmd) = l.strip_prefix('/') {
                    if !t.command(cmd).await {
                        break;
                    }
                } else if (l == "y" || l == "yes") && !t.session.pending().is_empty() {
                    t.apply().await;
                } else {
                    t.turn(l).await;
                }
            }
            Err(rustyline::error::ReadlineError::Interrupted) => {
                if t.shared.rewind.swap(false, std::sync::atomic::Ordering::Relaxed) {
                    t.rewind_picker(&mut rl).await;
                    continue;
                }
                ctrl_c += 1;
                if ctrl_c >= 2 {
                    break;
                }
                println!("{DIM}(ctrl-c again or /exit to quit){RESET}");
            }
            Err(rustyline::error::ReadlineError::Eof) => break,
            Err(e) => {
                eprintln!("input error: {e}");
                break;
            }
        }
    }
    let pending = t.session.pending();
    if !pending.is_empty() {
        println!("{AMBER}{} unapplied edit(s) kept in session {}{RESET} {DIM}(throng --resume {} to come back){RESET}", pending.len(), t.session.id(), t.session.id());
    }
    Ok(0)
}

async fn open_session(core: &Arc<Core>, repo: &std::path::Path, data: &std::path::Path, args: &TuiArgs) -> Result<Session> {
    let mut o = SessionOptions::new(repo.to_path_buf(), data.to_path_buf());
    o.mode = args.mode;
    o.model = args.model.clone();
    o.resume = args.resume.clone();
    o.budget_usd = args.budget;
    o.interactive = true;
    args.proof.apply(&mut o.config);
    Session::open(o, core.engine.clone(), core.sched.clone()).await
}

fn ago(ms: u64) -> String {
    let s = crate::core::now_ms().saturating_sub(ms) / 1000;
    match s {
        0..=59 => format!("{s}s ago"),
        60..=3599 => format!("{}m ago", s / 60),
        3600..=86_399 => format!("{}h ago", s / 3600),
        _ => format!("{}d ago", s / 86_400),
    }
}

fn status_bits(st: &StatusInfo) -> String {
    let mut parts = vec![st.model.clone(), st.mode.clone(), format!("ctx {:.0}%", st.context_pct)];
    let plan = throng_harness::session::cost::plan_note(&st.billed_to).map(|n| format!(" {n}")).unwrap_or_default();
    // "$0.0012 of $5.00 list-price equivalent, billed to your Claude plan":
    // the budget follows the amount, the plan note ends the part.
    parts.push(match st.budget_usd {
        Some(b) => format!("${:.4} of ${b:.2}{plan}", st.cost_usd),
        None => format!("${:.4}{plan}", st.cost_usd),
    });
    if st.tokens > 0 {
        parts.push(format!("{} tok", throng_harness::session::cost::thousands(st.tokens)));
    }
    if st.agents_running > 0 {
        parts.push(format!("{} agents", st.agents_running));
    }
    if st.cache_hit_pct > 0.0 {
        parts.push(format!("cache {:.0}%", st.cache_hit_pct));
    }
    parts.join(" · ")
}

fn summarize_output(name: &str, ok: bool, out: &str) -> Vec<String> {
    let first = out.lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim();
    if !ok {
        let mut v = vec![format!("{RED}{}{RESET}", one_line(first, 160))];
        for l in out.lines().skip(1).filter(|l| !l.trim().is_empty()).take(4) {
            v.push(format!("{DIM}{}{RESET}", one_line(l, 160)));
        }
        return v;
    }
    match name {
        "read_file" => {
            let n = out.lines().filter(|l| l.contains(" | ")).count();
            vec![format!("{DIM}{n} lines{RESET}")]
        }
        "list_files" => vec![format!("{DIM}{} files{RESET}", out.lines().count())],
        "search" => {
            if first.starts_with("no matches") {
                vec![format!("{DIM}{first}{RESET}")]
            } else {
                vec![format!("{DIM}{} matches{RESET}", out.lines().filter(|l| !l.starts_with("...")).count())]
            }
        }
        "find_code" => {
            let files: Vec<&str> = out.lines().filter(|l| !l.starts_with(' ') && l.contains("(score")).map(|l| l.split("  (score").next().unwrap_or(l)).collect();
            vec![format!("{DIM}{} file(s): {}{RESET}", files.len(), one_line(&files.join(", "), 120))]
        }
        "repo_map" => vec![format!("{DIM}{} files mapped{RESET}", out.lines().filter(|l| !l.starts_with(' ')).count())],
        "run" => {
            let mut v = vec![format!("{DIM}{}{RESET}", one_line(first, 120))];
            let lines: Vec<&str> = out.lines().skip(1).filter(|l| !l.trim().is_empty()).collect();
            for l in lines.iter().rev().take(6).rev() {
                v.push(format!("{DIM}{}{RESET}", one_line(l, 160)));
            }
            v
        }
        "swarm" => {
            let mut v = vec![one_line(first, 160)];
            if let Some(m) = out.lines().find(|l| l.contains("merged into your workspace") || l.starts_with("Nothing was merged")) {
                v.push(format!("{DIM}{}{RESET}", one_line(m, 160)));
            }
            v
        }
        "ask_user" | "git_commit" | "git_branch" | "git_pr" => vec![one_line(first, 160)],
        "git_status" | "git_diff" | "git_log" => out.lines().take(8).map(|l| format!("{DIM}{}{RESET}", one_line(l, 160))).collect(),
        _ => vec![format!("{DIM}{}{RESET}", one_line(first, 160))],
    }
}

fn todo_rows(items: &[throng_harness::session::Todo]) -> Vec<String> {
    items
        .iter()
        .map(|t| match t.status.as_str() {
            "done" => format!("{GREEN}☑{RESET} {DIM}\x1b[9m{}{RESET}", t.text),
            "in_progress" => format!("{AMBER}◐{RESET} {BOLD}{}{RESET}", t.text),
            _ => format!("☐ {}", t.text),
        })
        .collect()
}

fn check_rows(c: &CheckBrief) -> Vec<String> {
    let mut v = vec![check_badge(c)];
    if !c.ok {
        for u in c.units.iter().filter(|u| !u.ok).take(2) {
            if !u.failing.is_empty() {
                v.push(format!("{RED}failing:{RESET} {}", one_line(&u.failing.join(", "), 140)));
            }
            let tail: Vec<&str> = u.output_tail.lines().filter(|l| !l.trim().is_empty()).collect();
            for l in tail.iter().rev().take(8).rev() {
                v.push(format!("{DIM}{}{RESET}", one_line(l, 160)));
            }
        }
    }
    v
}

#[derive(Default)]
struct SwarmView {
    title: String,
    rows: BTreeMap<String, (AgentState, String, Option<bool>)>,
    t0: Option<Instant>,
}

enum Asking {
    Permission { id: String, key_hint: String },
    Question { id: String, options: Vec<String>, typed: String },
}

/// Renders one turn (or a swarm run) from the session's events.
struct View {
    live: Live,
    md: render::Md,
    streaming: bool,
    deltas: bool,
    first_line: bool,
    frame: usize,
    phase: String,
    t0: Instant,
    diffs: Vec<(String, String, usize, usize)>,
    checks: Vec<CheckBrief>,
    swarm: Option<SwarmView>,
    asking: Option<Asking>,
    status: StatusInfo,
    interrupted: bool,
    /// Keys typed while the turn runs: the next prompt starts with them.
    typed_ahead: String,
}

const FRAMES: [&str; 8] = ["✻", "✺", "✹", "✸", "✷", "✶", "✵", "✴"];

impl View {
    fn new(status: StatusInfo) -> View {
        View {
            live: Live::new(std::io::IsTerminal::is_terminal(&std::io::stdout())),
            md: render::Md::new(),
            streaming: false,
            deltas: false,
            first_line: true,
            frame: 0,
            phase: "thinking".into(),
            t0: Instant::now(),
            diffs: vec![],
            checks: vec![],
            swarm: None,
            asking: None,
            status,
            interrupted: false,
            typed_ahead: String::new(),
        }
    }

    fn print_text_lines(&mut self, lines: Vec<String>) {
        for l in lines {
            let l = if self.first_line && !l.trim().is_empty() {
                self.first_line = false;
                format!("⏺ {}", l.trim_start_matches("  "))
            } else {
                l
            };
            self.live.print(&l);
        }
    }

    fn end_text(&mut self) {
        if self.streaming {
            let rest = self.md.flush();
            self.print_text_lines(rest);
            self.streaming = false;
        }
    }

    fn rows(&mut self) {
        let mut rows = Vec::new();
        if self.streaming {
            let p = self.md.partial();
            if !p.is_empty() {
                rows.push(p);
            }
        }
        if let Some(sw) = &self.swarm {
            let secs = sw.t0.map(|t| t.elapsed().as_secs()).unwrap_or(0);
            rows.push(format!("{BLUE}⏺{RESET} {BOLD}{}{RESET} {DIM}· {}:{:02}{RESET}", sw.title, secs / 60, secs % 60));
            for (i, (id, (st, last, check))) in sw.rows.iter().enumerate() {
                if i >= 10 {
                    rows.push(format!("  {DIM}… {} more agents{RESET}", sw.rows.len() - 10));
                    break;
                }
                let (c, word) = match st {
                    AgentState::Verified => (GREEN, "verified"),
                    AgentState::Failed => (RED, "failed"),
                    AgentState::Checking => (VIOLET, "checking"),
                    AgentState::Thinking => (AMBER, "thinking"),
                    AgentState::Tool => (BLUE, "working"),
                    AgentState::Blocked => (RED, "blocked"),
                    AgentState::Stopped | AgentState::Done => (GREY, "done"),
                    AgentState::Queued => (GREY, "queued"),
                };
                let ck = match check {
                    Some(true) => format!(" {GREEN}✓{RESET}"),
                    Some(false) => format!(" {RED}✗{RESET}"),
                    None => String::new(),
                };
                rows.push(format!("  {GREY}⎿{RESET} {id:<8} {c}{word:<9}{RESET}{ck} {DIM}{}{RESET}", one_line(last, 90)));
            }
        }
        let secs = self.t0.elapsed().as_secs();
        let hint = match &self.asking {
            Some(Asking::Permission { key_hint, .. }) => format!("{AMBER}waiting for you:{RESET} {key_hint}"),
            Some(Asking::Question { typed, options, .. }) => {
                if typed.is_empty() {
                    format!(
                        "{AMBER}waiting for you:{RESET} {}type an answer, Enter to send, Esc to skip",
                        if options.is_empty() { String::new() } else { format!("1-{} picks an option, or ", options.len()) }
                    )
                } else {
                    format!("{AMBER}answer:{RESET} {typed}▏")
                }
            }
            None => format!(
                "{AMBER}{}{RESET} {}{DIM} · {}:{:02} · {} · esc to interrupt{RESET}",
                FRAMES[self.frame % FRAMES.len()],
                one_line(&self.phase, 60),
                secs / 60,
                secs % 60,
                status_bits(&self.status)
            ),
        };
        if !self.typed_ahead.is_empty() && self.asking.is_none() {
            rows.push(format!("{DIM}next ❯{RESET} {}▏", one_line(&self.typed_ahead, 100)));
        }
        rows.push(hint);
        self.live.set_rows(rows);
    }

    fn tool_end(&mut self, name: &str, label: &str, ok: bool, output: &str, ms: u64) {
        let dot = if ok { GREEN } else { RED };
        let took = if ms >= 1000 { format!(" {DIM}{:.1}s{RESET}", ms as f64 / 1000.0) } else { String::new() };
        self.live.print(&format!("{dot}⏺{RESET} {BOLD}{}{RESET}{took}", one_line(label, 140)));
        let mut sub: Vec<String> = Vec::new();
        match name {
            "edit_file" | "write_file" if ok && !self.diffs.is_empty() => {
                for (p, d, a, r) in std::mem::take(&mut self.diffs) {
                    sub.push(format!("{p} {GREEN}+{a}{RESET} {RED}-{r}{RESET}"));
                    for row in diff_rows(&d, 24) {
                        sub.push(row.trim_start_matches("  ").to_string());
                    }
                }
            }
            "check" if !self.checks.is_empty() => {
                let c = self.checks.pop().unwrap();
                sub.extend(check_rows(&c));
                self.checks.clear();
            }
            "todo" => {}
            _ => sub.extend(summarize_output(name, ok, output)),
        }
        // run may change files too
        for (p, _d, a, r) in std::mem::take(&mut self.diffs) {
            sub.push(format!("{DIM}changed{RESET} {p} {GREEN}+{a}{RESET} {RED}-{r}{RESET}"));
        }
        for (i, s) in sub.iter().enumerate() {
            self.live.print(&format!("  {}{s}", if i == 0 { format!("{GREY}⎿{RESET} ") } else { "  ".into() }));
        }
    }

    /// Returns true when the turn ended.
    fn on_event(&mut self, e: SessionEvent) -> bool {
        match e {
            SessionEvent::Message { phase, text, .. } => {
                if phase == "delta" {
                    if !self.streaming {
                        self.streaming = true;
                        self.deltas = true;
                        self.first_line = true;
                    }
                    self.phase = "writing".into();
                    let lines = self.md.push(&text);
                    self.print_text_lines(lines);
                } else {
                    if !self.deltas && !text.trim().is_empty() {
                        self.first_line = true;
                        let mut lines = self.md.push(&text);
                        lines.extend(self.md.push("\n"));
                        lines.extend(self.md.flush());
                        self.print_text_lines(lines);
                    }
                    self.end_text();
                    self.deltas = false;
                    self.phase = "thinking".into();
                }
            }
            SessionEvent::Tool { phase, name, label, ok, output, ms, .. } => {
                self.end_text();
                self.deltas = false;
                if phase == "start" {
                    self.phase = label;
                    self.diffs.clear();
                    self.checks.clear();
                } else {
                    self.tool_end(&name, &label, ok.unwrap_or(false), &output, ms);
                    self.phase = "thinking".into();
                }
            }
            SessionEvent::Diff { path, diff, added, removed, source } => {
                if source == "lead" {
                    self.diffs.push((path, diff, added, removed));
                } else {
                    self.live.print(&format!("  {GREY}⎿{RESET} {DIM}{source} changed{RESET} {path} {GREEN}+{added}{RESET} {RED}-{removed}{RESET}"));
                    for row in diff_rows(&diff, 16) {
                        self.live.print(&row);
                    }
                }
            }
            SessionEvent::Check { check, source } => match source.as_str() {
                "lead" => self.checks.push(check),
                "final" => {
                    self.end_text();
                    // The check itself; the turn's verdict line follows at the end.
                    let (c, word) = if verdict::passes(&check) { (GREEN, "check passed") } else { (RED, "check failed") };
                    self.live.print(&format!("{c}⏺{RESET} {BOLD}{word}{RESET} {DIM}(engine check on the session's edits){RESET}"));
                    for (i, r) in check_rows(&check).iter().enumerate() {
                        self.live.print(&format!("  {}{r}", if i == 0 { format!("{GREY}⎿{RESET} ") } else { "  ".into() }));
                    }
                }
                _ => {}
            },
            SessionEvent::Todo { items } => {
                self.end_text();
                if !items.is_empty() {
                    for (i, r) in todo_rows(&items).iter().enumerate() {
                        self.live.print(&format!("  {}{r}", if i == 0 { format!("{GREY}⎿{RESET} ") } else { "  ".into() }));
                    }
                }
            }
            SessionEvent::Status { status } => self.status = status,
            SessionEvent::Cost { usd, budget_usd, tokens, .. } => {
                self.status.cost_usd = usd;
                self.status.budget_usd = budget_usd;
                self.status.tokens = tokens;
            }
            SessionEvent::Permission { id, kind, detail } => {
                self.end_text();
                let key = detail.split_whitespace().take(2).collect::<Vec<_>>().join(" ");
                self.live.print(&format!("{AMBER}⏺{RESET} {BOLD}allow {kind}?{RESET} {CYAN}{}{RESET}", one_line(&detail, 200)));
                self.live.print(&format!("  {GREY}⎿{RESET} {BOLD}y{RESET} yes once  {BOLD}a{RESET} always for `{key}` this session  {BOLD}n{RESET} no"));
                self.asking = Some(Asking::Permission { id, key_hint: "y / a / n".into() });
            }
            SessionEvent::Question { id, question, options } => {
                self.end_text();
                self.live.print(&format!("{AMBER}⏺{RESET} {BOLD}{question}{RESET}"));
                for (i, o) in options.iter().enumerate() {
                    self.live.print(&format!("  {GREY}{}{RESET} {o}", i + 1));
                }
                self.asking = Some(Asking::Question { id, options, typed: String::new() });
            }
            SessionEvent::Swarm { swarm, event } => self.on_swarm(&swarm, event),
            SessionEvent::Applied { files } => {
                self.end_text();
                self.live.print(&format!("{GREEN}⏺{RESET} {BOLD}applied{RESET} {}", files.join(", ")));
            }
            SessionEvent::Notice { level, text } => {
                self.end_text();
                let c = match level.as_str() {
                    "error" => RED,
                    "warn" => AMBER,
                    _ => GREY,
                };
                self.live.print(&format!("  {c}⎿ {}{RESET}", one_line(&text, 300)));
            }
            SessionEvent::Turn { phase, .. } if phase == "end" => {
                self.end_text();
                return true;
            }
            _ => {}
        }
        false
    }

    fn on_swarm(&mut self, sid: &str, e: SwarmEvent) {
        let sw = self.swarm.get_or_insert_with(|| SwarmView { title: format!("swarm {sid}"), t0: Some(Instant::now()), ..Default::default() });
        match e {
            SwarmEvent::SwarmStarted { pattern, agents, provider, model, .. } => {
                sw.title = format!("swarm {sid} · {} · {agents} agent(s) · {provider}/{model}", pattern.to_lowercase());
                self.phase = format!("swarm {sid}");
            }
            SwarmEvent::AgentSpawned { agent, role, task, .. } => {
                sw.rows.insert(agent, (AgentState::Queued, format!("{role}: {}", one_line(&task, 80)), None));
            }
            SwarmEvent::AgentState { agent, state, detail } => {
                if let Some(r) = sw.rows.get_mut(&agent) {
                    r.0 = state;
                    if !detail.is_empty() && !detail.starts_with("step ") {
                        r.1 = detail;
                    }
                }
            }
            SwarmEvent::ToolCall { agent, name, args, .. } => {
                if let Some(r) = sw.rows.get_mut(&agent) {
                    let v: serde_json::Value = serde_json::from_str(&args).unwrap_or(serde_json::Value::Null);
                    r.1 = throng_harness::session::tools::label(&name, &v);
                }
            }
            SwarmEvent::Check { agent, check } => {
                if let Some(r) = sw.rows.get_mut(&agent) {
                    r.2 = Some(check.ok);
                }
            }
            SwarmEvent::AgentDone { agent, state, summary, .. } => {
                if let Some(r) = sw.rows.get_mut(&agent) {
                    r.0 = state;
                    r.1 = summary;
                }
            }
            SwarmEvent::SwarmDone { status, verified, wall_ms, .. } => {
                let sw = self.swarm.take().unwrap_or_default();
                let ok = status == "verified" || status == "progress";
                let passed = sw.rows.values().filter(|r| r.0 == AgentState::Verified).count();
                self.live.print(&format!(
                    "{}⏺{RESET} {BOLD}{} {status}{RESET} {DIM}· {passed} of {} agents verified · {:.1}s{RESET}",
                    if ok { GREEN } else { AMBER },
                    sw.title,
                    sw.rows.len(),
                    wall_ms as f64 / 1000.0
                ));
                for (id, (st, last, _)) in sw.rows.iter().take(12) {
                    let c = if *st == AgentState::Verified {
                        GREEN
                    } else if *st == AgentState::Failed {
                        RED
                    } else {
                        GREY
                    };
                    self.live.print(&format!("  {GREY}⎿{RESET} {id:<8} {c}{:?}{RESET} {DIM}{}{RESET}", st, one_line(last, 100)));
                }
                if let Some(v) = verified {
                    self.live.print(&format!("  {GREY}⎿{RESET} {}", check_badge(&v)));
                }
                self.phase = "thinking".into();
            }
            SwarmEvent::Log { text, level } if level != "debug" => {
                self.live.print(&format!("  {GREY}⎿ {}{RESET}", one_line(&text, 200)));
            }
            _ => {}
        }
    }

    /// Returns Some(answer) to send, or None.
    fn on_key(&mut self, k: Key, session: &Session) {
        match self.asking.take() {
            Some(Asking::Permission { id, key_hint }) => {
                let ans = match k {
                    Key::Char('y') | Key::Char('Y') => "y",
                    Key::Char('a') | Key::Char('A') => "a",
                    Key::Char('n') | Key::Char('N') | Key::Esc | Key::CtrlC => "n",
                    _ => {
                        self.asking = Some(Asking::Permission { id, key_hint });
                        return;
                    }
                };
                let word = match ans {
                    "y" => format!("{GREEN}allowed once{RESET}"),
                    "a" => format!("{GREEN}allowed for this session{RESET}"),
                    _ => format!("{RED}declined{RESET}"),
                };
                self.live.print(&format!("  {GREY}⎿{RESET} {word}"));
                session.answer(&id, ans);
            }
            Some(Asking::Question { id, options, mut typed }) => match k {
                Key::Esc | Key::CtrlC => {
                    self.live.print(&format!("  {GREY}⎿ skipped{RESET}"));
                    session.answer(&id, "");
                }
                Key::Enter => {
                    let ans = if typed.trim().is_empty() { options.first().cloned().unwrap_or_default() } else { typed.clone() };
                    self.live.print(&format!("  {GREY}⎿{RESET} {ans}"));
                    session.answer(&id, &ans);
                }
                Key::Char(c) if typed.is_empty() && c.is_ascii_digit() && (c as usize - '0' as usize) >= 1 && (c as usize - '0' as usize) <= options.len() => {
                    let ans = options[c as usize - '1' as usize].clone();
                    self.live.print(&format!("  {GREY}⎿{RESET} {ans}"));
                    session.answer(&id, &ans);
                }
                Key::Backspace => {
                    typed.pop();
                    self.asking = Some(Asking::Question { id, options, typed });
                }
                Key::Char(c) => {
                    typed.push(c);
                    self.asking = Some(Asking::Question { id, options, typed });
                }
            },
            None => match k {
                Key::Esc | Key::CtrlC if !self.interrupted => {
                    self.interrupted = true;
                    self.live.print(&format!("  {AMBER}⎿ interrupting…{RESET}"));
                    session.interrupt();
                }
                Key::Char(c) => self.typed_ahead.push(c),
                Key::Backspace => {
                    self.typed_ahead.pop();
                }
                _ => {}
            },
        }
    }
}

impl Tui {
    fn idle_status(&self) -> String {
        let st = self.session.status();
        let pending = if st.pending_files > 0 { format!(" · {AMBER}{} file(s) pending{RESET}{DIM} (y applies, /diff){RESET}", st.pending_files) } else { String::new() };
        format!("{DIM}{}{RESET}{pending}", status_bits(&st))
    }

    async fn banner(&self, resumed: bool) {
        let w = width().min(92);
        let rule = "─".repeat(w.saturating_sub(2));
        let st = self.session.status();
        let env = self.core.env_info().await;
        let lanes = env["topology"]["lanes"].as_array().map(|a| a.len()).unwrap_or(0);
        println!("{GREY}╭{rule}╮{RESET}");
        println!("{GREY}│{RESET} {ITAL}{BOLD}throng{RESET} {DIM}{} · session {}{}{RESET}", crate::core::VERSION, self.session.id(), if resumed { " (resumed)" } else { "" });
        println!("{GREY}│{RESET} {DIM}repo{RESET}    {}", self.repo.display());
        println!("{GREY}│{RESET} {DIM}lead{RESET}    {}  {DIM}worker{RESET} {}", st.model, self.session.model("worker"));
        println!("{GREY}│{RESET} {DIM}mode{RESET}    {} {DIM}· {}{RESET}{}", st.mode, input::mode_blurb(self.session.mode()), st.budget_usd.map(|b| format!(" · budget ${b:.2}")).unwrap_or_default());
        let lead = self.session.model("lead");
        let ollama_ok = env["ollama"]["reachable"].as_bool() == Some(true);
        let engine = format!("{lanes} cpu lanes · profiles {}", self.session.project().profiles.iter().map(|p| p.name.clone()).collect::<Vec<_>>().join(", "));
        println!("{GREY}│{RESET} {DIM}engine{RESET}  {engine}");
        if lead.provider == "ollama" {
            let have = env["ollama"]["models"].as_array().map(|a| a.iter().any(|m| m.as_str() == Some(lead.model.as_str()))).unwrap_or(false);
            let note = if !ollama_ok {
                format!("{AMBER}ollama is not running{RESET}")
            } else if !have {
                format!("{AMBER}{} is not pulled (ollama pull {}){RESET}", lead.model, lead.model)
            } else {
                format!("{DIM}local model, $0{RESET}")
            };
            println!("{GREY}│{RESET} {DIM}ollama{RESET}  {note}");
        }
        let k = self.core.knowledge(&self.repo).view();
        let live = k["lessons"].as_array().map(|a| a.iter().filter(|l| l["retired"] != true).count()).unwrap_or(0);
        if live > 0 {
            println!("{GREY}│{RESET} {DIM}knows{RESET}   {live} lesson(s) from earlier swarms · /knowledge");
        }
        println!("{GREY}╰{rule}╯{RESET}");
        if resumed {
            let msgs = self.session.messages();
            let last_user = msgs.iter().rev().find(|m| m.role == throng_harness::llm::Role::User && !m.content.starts_with("[throng")).map(|m| one_line(&m.content, 100));
            println!("{DIM}resumed {} message(s){}{RESET}", msgs.len(), last_user.map(|u| format!(" · last: {u}")).unwrap_or_default());
        }
        println!("{DIM}Ask for anything. @file attaches a file · /help lists commands · Esc interrupts · Shift+Tab cycles ask/verified/plan{RESET}");
        println!();
    }

    async fn turn(&mut self, text: String) {
        let s = self.session.clone();
        let fut = async move { s.send(&text).await };
        let out = self.drive(fut).await;
        match out {
            Some(Ok(o)) => self.after_turn(&o),
            Some(Err(e)) => println!("{RED}⏺ {e:#}{RESET}"),
            None => {}
        }
        *self.shared.files.lock() = self.session.workspace().files().into_iter().map(|f| f.0).collect();
    }

    fn after_turn(&self, o: &TurnOutcome) {
        if let Some(why) = &o.stopped {
            println!("{AMBER}⏺{RESET} {DIM}stopped: {why}{RESET}");
        }
        if let Some(v) = &o.verdict {
            println!("{}", verdict_row(v));
        }
        if !o.pending.is_empty() && self.session.mode() != Mode::Plan {
            let ask_pending = o.verdict.as_deref().is_some_and(|v| v.note.as_deref() == Some(verdict::NOTE_ASK_PENDING));
            let v = match o.verified {
                Some(true) => format!("{GREEN}verified{RESET}"),
                // Ask mode applies nothing itself: the checks passed, and it waits for you.
                Some(false) if ask_pending => format!("{GREEN}checks pass{RESET}, not applied"),
                Some(false) => format!("{RED}not verified{RESET}"),
                None => "unchecked".to_string(),
            };
            println!("{AMBER}⏺{RESET} {} file(s) changed in the session ({v}): {} {DIM}· y applies · /diff shows · /discard drops{RESET}", o.pending.len(), one_line(&o.pending.join(", "), 120));
        }
        println!();
    }

    /// Run a session future while rendering its events and reading keys.
    async fn drive<T: Send + 'static>(&mut self, fut: impl std::future::Future<Output = T> + Send + 'static) -> Option<T> {
        let mut rx = self.session.subscribe();
        let mut view = View::new(self.session.status());
        let (ktx, mut krx) = mpsc::unbounded_channel();
        let reader = KeyReader::start(ktx);
        let mut task = tokio::spawn(fut);
        let mut tick = tokio::time::interval(Duration::from_millis(120));
        let mut result = None;
        loop {
            tokio::select! {
                e = rx.recv() => match e {
                    Ok(e) => {
                        view.on_event(e);
                        view.rows();
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(_) => break,
                },
                k = krx.recv() => if let Some(k) = k {
                    view.on_key(k, &self.session);
                    view.rows();
                },
                _ = tick.tick() => {
                    view.frame += 1;
                    view.rows();
                }
                r = &mut task => {
                    result = r.ok();
                    break;
                }
            }
        }
        // Drain what is left.
        while let Ok(e) = rx.try_recv() {
            view.on_event(e);
        }
        view.end_text();
        view.live.clear();
        if let Some(r) = reader {
            r.stop();
        }
        if !view.typed_ahead.is_empty() {
            self.prefill = Some(std::mem::take(&mut view.typed_ahead));
        }
        result
    }

    async fn apply(&mut self) {
        match self.session.apply().await {
            Ok(f) if f.is_empty() => println!("{DIM}nothing to apply{RESET}"),
            Ok(f) => println!("{GREEN}⏺{RESET} {BOLD}applied{RESET} {}", f.join(", ")),
            Err(e) => println!("{RED}⏺ {e:#}{RESET}"),
        }
    }

    async fn rewind_picker(&mut self, rl: &mut input::Editor) {
        let turns = self.session.turns();
        if turns.is_empty() {
            println!("{DIM}nothing to rewind{RESET}");
            return;
        }
        println!("{BOLD}rewind to before which turn?{RESET} {DIM}(the conversation goes back; unapplied edits return to that point){RESET}");
        let start = turns.len().saturating_sub(9);
        for (n, (_, t)) in turns.iter().enumerate().skip(start) {
            println!("  {BOLD}{}{RESET} {}", n + 1, one_line(t, 100));
        }
        let pick = tokio::task::block_in_place(|| rl.readline("turn number (enter to cancel) ❯ ")).unwrap_or_default();
        let Ok(n) = pick.trim().parse::<usize>() else { return };
        if n == 0 || n > turns.len() {
            return;
        }
        match self.session.rewind(turns[n - 1].0) {
            Ok(text) => {
                println!("{GREEN}⏺{RESET} rewound. Edit and resend the message below, or type something new.");
                self.prefill = Some(text.lines().next().unwrap_or("").to_string());
            }
            Err(e) => println!("{RED}{e:#}{RESET}"),
        }
    }

    /// Returns false to quit.
    async fn command(&mut self, cmd: &str) -> bool {
        let mut parts = cmd.splitn(2, ' ');
        let name = parts.next().unwrap_or("");
        let arg = parts.next().unwrap_or("").trim().to_string();
        match name {
            "exit" | "quit" | "q" => return false,
            "help" | "?" => {
                for (c, d) in COMMANDS {
                    println!("  {BOLD}{c:<11}{RESET} {DIM}{d}{RESET}");
                }
                println!("  {DIM}also: /rounds /aim /installed /dismiss /forget /pattern /provider /key /url /steps /verbose /agent /app /mcp (swarm settings){RESET}");
                println!("  {BOLD}keys{RESET}        {DIM}Esc interrupts · Esc Esc rewinds · Shift+Tab cycles mode · \\ or Alt+Enter for a new line · Tab completes /commands and @files · y applies pending edits{RESET}");
            }
            "mode" => match Mode::parse(&arg) {
                Some(m) => {
                    self.session.set_mode(m);
                    self.shared.mode.store(input::mode_code(m), std::sync::atomic::Ordering::Relaxed);
                    println!("{DIM}mode{RESET} {BOLD}{}{RESET} {DIM}· {}{RESET}", m.as_str(), input::mode_blurb(m));
                }
                None if arg.is_empty() => println!("{DIM}mode{RESET} {BOLD}{}{RESET} {DIM}· {} (ask | verified | plan){RESET}", self.session.mode().as_str(), input::mode_blurb(self.session.mode())),
                None => println!("{RED}usage: /mode ask|verified|plan{RESET}"),
            },
            "model" => {
                if arg.is_empty() {
                    print!("{}", self.session.routing());
                } else {
                    let mut it = arg.split_whitespace();
                    let first = it.next().unwrap_or("");
                    let (role, spec) = if ["lead", "worker", "planner", "reviewer"].contains(&first) { (first, it.next().unwrap_or("")) } else { ("lead", first) };
                    match ModelSpec::parse(spec) {
                        Some(m) => {
                            self.session.set_model(role, m.clone());
                            println!("{DIM}{role}{RESET} {BOLD}{m}{RESET}");
                        }
                        None => println!("{RED}usage: /model [lead|worker|planner|reviewer] provider/model{RESET}"),
                    }
                }
            }
            "cost" => println!("{}", self.session.cost_report()),
            "budget" => {
                if arg.is_empty() {
                    println!("{DIM}budget{RESET} {}", self.session.budget().map(|b| format!("${b:.2}")).unwrap_or_else(|| "none".into()));
                } else if arg == "off" || arg == "0" {
                    self.session.set_budget(None);
                    println!("{DIM}budget off{RESET}");
                } else {
                    match arg.trim_start_matches('$').parse::<f64>() {
                        Ok(b) if b > 0.0 => {
                            self.session.set_budget(Some(b));
                            println!("{DIM}budget{RESET} ${b:.2} {DIM}(work stops when the session reaches it){RESET}");
                        }
                        _ => println!("{RED}usage: /budget 2.00 | off{RESET}"),
                    }
                }
            }
            "compact" => {
                let s = self.session.clone();
                let focus = arg.clone();
                match self.drive(async move { s.compact(if focus.is_empty() { None } else { Some(focus.as_str()) }).await }).await {
                    Some(Ok((b, a))) => println!("{DIM}compacted: ~{b} -> ~{a} tokens{RESET}"),
                    Some(Err(e)) => println!("{RED}{e:#}{RESET}"),
                    None => {}
                }
            }
            "clear" => {
                self.session.clear();
                println!("{DIM}conversation cleared (unapplied edits stay; /discard drops them){RESET}");
            }
            "resume" => self.resume(&arg).await,
            "diff" => {
                let d = self.session.pending_diff();
                if d.trim().is_empty() {
                    println!("{DIM}no unapplied edits{RESET}");
                } else {
                    for row in diff_rows(&d, usize::MAX) {
                        println!("{row}");
                    }
                }
            }
            "apply" => self.apply().await,
            "undo" => match self.session.undo().await {
                Ok(f) => println!("{GREEN}⏺{RESET} undone: {}", f.join(", ")),
                Err(e) => println!("{RED}{e:#}{RESET}"),
            },
            "discard" => {
                let f = self.session.discard();
                println!("{DIM}dropped {} unapplied edit(s){RESET}", f.len());
            }
            "swarm" => {
                let mut words: Vec<&str> = arg.split_whitespace().collect();
                let mut pattern = "fanout".to_string();
                if let Some(p) = words.first().filter(|w| ["fanout", "map", "target"].contains(w)) {
                    pattern = p.to_string();
                    words.remove(0);
                }
                let mut agents = self.swarm_agents;
                if let Some(n) = words.first().and_then(|w| w.parse::<usize>().ok()) {
                    agents = Some(n);
                    words.remove(0);
                }
                let goal = words.join(" ");
                if goal.is_empty() {
                    println!("{RED}usage: /swarm [fanout|map|target] [N] goal{RESET}");
                } else {
                    let items: Vec<String> = if pattern == "map" && goal.contains(';') { goal.split(';').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect() } else { vec![] };
                    let s = self.session.clone();
                    let g = goal.clone();
                    match self.drive(async move { s.run_swarm(&g, &pattern, agents, items).await }).await {
                        Some(Ok((ok, report))) => {
                            let head = report.lines().next().unwrap_or("");
                            println!("{}⏺{RESET} {head}", if ok { GREEN } else { AMBER });
                            if ok {
                                println!("{DIM}merged into the session · /diff shows · y applies{RESET}");
                            }
                        }
                        Some(Err(e)) => println!("{RED}{e:#}{RESET}"),
                        None => {}
                    }
                }
            }
            "agents" | "n" => {
                if let Ok(n) = arg.parse::<usize>() {
                    self.swarm_agents = Some(n.clamp(1, 32));
                    println!("{DIM}swarm size{RESET} {}", n.clamp(1, 32));
                    let _ = self.legacy.command(&format!("agents {n}")).await;
                } else {
                    let rows = self.session.last_swarm_agents();
                    if rows.is_empty() {
                        println!("{DIM}no swarm yet in this session{RESET}");
                    }
                    for a in rows {
                        println!(
                            "  {:<10} {:<9} {DIM}{} steps · {} tokens · {} file(s){RESET} {}",
                            a.id,
                            format!("{:?}", a.state).to_lowercase(),
                            a.steps,
                            a.tokens,
                            a.files,
                            one_line(if a.summary.is_empty() { &a.detail } else { &a.summary }, 70)
                        );
                    }
                }
            }
            "verify" | "check" | "test" => {
                let s = self.session.clone();
                let p = arg.clone();
                match self.drive(async move { s.verify(if p.is_empty() { None } else { Some(p.as_str()) }).await }).await {
                    Some(Ok(c)) => {
                        for (i, r) in check_rows(&c).iter().enumerate() {
                            println!("{}{r}", if i == 0 { format!("{VIOLET}⏺{RESET} ") } else { "  ".into() });
                        }
                    }
                    Some(Err(e)) => println!("{RED}{e:#}{RESET}"),
                    None => {}
                }
            }
            "todo" | "todos" => {
                let t = self.session.todos();
                if t.is_empty() {
                    println!("{DIM}no todo list yet{RESET}");
                }
                for r in todo_rows(&t) {
                    println!("  {r}");
                }
            }
            "rewind" => {
                self.shared.rewind.store(false, std::sync::atomic::Ordering::Relaxed);
                println!("{DIM}press Esc twice at the prompt, or pick here:{RESET}");
                let turns = self.session.turns();
                for (n, (_, t)) in turns.iter().enumerate() {
                    println!("  {BOLD}{}{RESET} {}", n + 1, one_line(t, 100));
                }
                if let Ok(n) = arg.parse::<usize>() {
                    if n >= 1 && n <= turns.len() {
                        if let Ok(text) = self.session.rewind(turns[n - 1].0) {
                            self.prefill = Some(text.lines().next().unwrap_or("").to_string());
                            println!("{GREEN}⏺{RESET} rewound");
                        }
                    }
                } else {
                    println!("{DIM}/rewind N goes back to before turn N{RESET}");
                }
            }
            "init" => {
                let p = self.session.init_prompt();
                self.turn(p).await;
            }
            "config" => {
                println!("{}", self.session.config().describe());
                print!("{}", self.session.routing());
            }
            "status" => {
                let st = self.session.status();
                println!("{}", serde_json::to_string_pretty(&st).unwrap_or_default());
            }
            "run" => {
                if arg.is_empty() {
                    println!("{RED}usage: /run goal (a swarm on the repo on disk, old style){RESET}");
                } else {
                    self.legacy.swarm(&arg, None).await;
                }
            }
            "knowledge" | "learned" | "k" | "improve" | "better" | "make-better" | "rounds" | "aim" | "ambition" | "tools" | "installed" | "dismiss" | "forget" | "pattern" | "provider" | "key"
            | "url" | "steps" | "verbose" | "app" | "ui" | "mcp" | "agent" | "cls" => {
                return self.legacy.command(cmd).await;
            }
            other => println!("{RED}unknown command /{other}{RESET} {DIM}(try /help){RESET}"),
        }
        true
    }

    async fn resume(&mut self, arg: &str) {
        let list = Session::list(&self.data, Some(&self.repo));
        if arg.is_empty() {
            if list.is_empty() {
                println!("{DIM}no sessions on this repo yet{RESET}");
            }
            for (i, m) in list.iter().take(15).enumerate() {
                let here = if m.id == self.session.id() { format!(" {GREEN}(this one){RESET}") } else { String::new() };
                println!("  {BOLD}{:>2}{RESET} {DIM}{:<18} {:>8} {:>4} msgs{RESET} {}{here}", i + 1, m.id, ago(m.modified_ms), m.messages, one_line(&m.title, 70));
            }
            println!("{DIM}/resume N switches to one{RESET}");
            return;
        }
        let id = match arg.parse::<usize>() {
            Ok(n) if n >= 1 && n <= list.len() => list[n - 1].id.clone(),
            _ => arg.to_string(),
        };
        let args = TuiArgs { resume: Some(id), ..Default::default() };
        match open_session(&self.core, &self.repo, &self.data, &args).await {
            Ok(s) => {
                self.session = s;
                self.shared.mode.store(input::mode_code(self.session.mode()), std::sync::atomic::Ordering::Relaxed);
                self.banner(true).await;
            }
            Err(e) => println!("{RED}{e:#}{RESET}"),
        }
    }
}

/// The turn's verdict as one row, e.g. "⏺ NOT verified (the check fails on the
/// change: 1 test failing) · check: 1 passed, 1 failed · $0.0012 ...".
pub fn verdict_row(v: &Verdict) -> String {
    let c = match v.outcome {
        Outcome::VerifiedChange | Outcome::Answered => GREEN,
        Outcome::Error => RED,
        _ => AMBER,
    };
    format!("{c}⏺{RESET} {}", v.line())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turn_end_prints_the_verdict_line() {
        let mut v = Verdict::new(Outcome::NotVerified).with_note("the check fails on the change: 1 test failing");
        v.files_changed = vec!["README.md".into()];
        let row = verdict_row(&v);
        assert!(row.ends_with(&v.line()), "{row}");
        assert!(row.contains("NOT verified (the check fails on the change: 1 test failing)"), "{row}");
        assert!(!row.contains(" verified ·") || row.contains("NOT verified"), "{row}");
        assert!(verdict_row(&Verdict::new(Outcome::VerifiedChange)).contains(&format!("{GREEN}⏺")));
    }

    #[test]
    fn status_line_labels_plan_billed_spend_after_the_budget() {
        let st =
            StatusInfo { model: "claude-code/haiku".into(), mode: "verified".into(), cost_usd: 0.0012, budget_usd: Some(5.0), tokens: 6951, billed_to: "claude-plan".into(), ..Default::default() };
        let s = status_bits(&st);
        assert!(s.contains("$0.0012 of $5.00 list-price equivalent, billed to your Claude plan"), "{s}");
        assert!(s.contains("6,951 tok"), "{s}");
        let api = StatusInfo { cost_usd: 0.5, billed_to: "api".into(), ..Default::default() };
        assert!(!status_bits(&api).contains("billed to"), "{}", status_bits(&api));
    }
}
