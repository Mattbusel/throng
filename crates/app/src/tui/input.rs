//! Line input: history, `/command` and `@file` completion, multi-line input
//! (a trailing `\`, or Alt/Shift+Enter), Shift+Tab to cycle the apply mode
//! and double Esc to rewind.

use super::render::{BLUE, BOLD, GREEN, RESET};
use parking_lot::Mutex;
use rustyline::completion::{Completer, Pair};
use rustyline::highlight::{CmdKind, Highlighter};
use rustyline::hint::Hinter;
use rustyline::validate::{ValidationContext, ValidationResult, Validator};
use rustyline::{Cmd, ConditionalEventHandler, Context, Event, EventContext, EventHandler, KeyCode, KeyEvent, Modifiers, RepeatCount};
use std::borrow::Cow;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::Arc;
use std::time::Instant;
use throng_harness::session::Mode;

pub const COMMANDS: &[(&str, &str)] = &[
    ("/help", "commands and keys"),
    ("/mode", "ask | verified | plan (shift+tab cycles)"),
    ("/model", "show routing, or /model [lead|worker|planner|reviewer] provider/model"),
    ("/cost", "spend by model and agent"),
    ("/budget", "hard stop at a dollar amount: /budget 2.00 (off to clear)"),
    ("/compact", "summarize older turns now: /compact [focus]"),
    ("/clear", "start a fresh conversation (unapplied edits stay)"),
    ("/resume", "list sessions on this repo, /resume N to switch"),
    ("/diff", "unapplied edits as a diff"),
    ("/apply", "write unapplied edits into your files"),
    ("/undo", "undo the last apply"),
    ("/discard", "drop unapplied edits"),
    ("/swarm", "run a swarm on the session: /swarm [fanout|map|target] [N] goal (map items split by ;)"),
    ("/agents", "agents of the last swarm; /agents N sets swarm size"),
    ("/verify", "run the check on the session workspace: /verify [profile]"),
    ("/todo", "the lead's todo list"),
    ("/rewind", "go back to an earlier turn (also: Esc Esc)"),
    ("/knowledge", "what throng has learned about this repo"),
    ("/init", "write .throng/instructions.md from a repo scan"),
    ("/config", "effective config and where it comes from"),
    ("/status", "session status"),
    ("/run", "old style: a swarm on the repo on disk, /run goal"),
    ("/improve", "make this project better: plan, work, verify, learn rounds"),
    ("/tools", "tools agents asked you to install"),
    ("/exit", "quit"),
];

/// Shared between the editor's key handlers and the session loop.
pub struct Shared {
    pub mode: AtomicU8,
    pub rewind: AtomicBool,
    pub files: Mutex<Vec<String>>,
    pub printer: Mutex<Option<Box<dyn rustyline::ExternalPrinter + Send>>>,
    last_esc: Mutex<Option<Instant>>,
}

pub fn mode_code(m: Mode) -> u8 {
    match m {
        Mode::Ask => 0,
        Mode::Verified => 1,
        Mode::Plan => 2,
    }
}

pub fn mode_of(c: u8) -> Mode {
    match c {
        1 => Mode::Verified,
        2 => Mode::Plan,
        _ => Mode::Ask,
    }
}

pub fn mode_blurb(m: Mode) -> &'static str {
    match m {
        Mode::Ask => "you review and apply edits (/apply or y)",
        Mode::Verified => "each turn's change is checked, then written to your files; done means its checks pass",
        Mode::Plan => "read-only: the lead researches and writes a plan",
    }
}

impl Shared {
    pub fn new(mode: Mode) -> Arc<Shared> {
        Arc::new(Shared { mode: AtomicU8::new(mode_code(mode)), rewind: AtomicBool::new(false), files: Mutex::new(vec![]), printer: Mutex::new(None), last_esc: Mutex::new(None) })
    }
    pub fn mode(&self) -> Mode {
        mode_of(self.mode.load(Ordering::Relaxed))
    }
}

pub struct InputHelper {
    pub shared: Arc<Shared>,
}

impl Completer for InputHelper {
    type Candidate = Pair;
    fn complete(&self, line: &str, pos: usize, _ctx: &Context<'_>) -> rustyline::Result<(usize, Vec<Pair>)> {
        let before = &line[..pos];
        let start = before.rfind(|c: char| c.is_whitespace()).map(|i| i + 1).unwrap_or(0);
        let word = &before[start..];
        if let Some(frag) = word.strip_prefix('@') {
            let frag_l = frag.to_lowercase().replace('\\', "/");
            let files = self.shared.files.lock();
            let mut hits: Vec<(u8, &String)> = files
                .iter()
                .filter_map(|f| {
                    let fl = f.to_lowercase();
                    if fl.starts_with(&frag_l) {
                        Some((0, f))
                    } else if fl.rsplit('/').next().map(|n| n.starts_with(&frag_l)).unwrap_or(false) {
                        Some((1, f))
                    } else if fl.contains(&frag_l) {
                        Some((2, f))
                    } else {
                        None
                    }
                })
                .collect();
            hits.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.len().cmp(&b.1.len())));
            let pairs = hits.into_iter().take(40).map(|(_, f)| Pair { display: f.clone(), replacement: format!("@{f} ") }).collect();
            return Ok((start, pairs));
        }
        if start == 0 && word.starts_with('/') {
            let pairs = COMMANDS.iter().filter(|(c, _)| c.starts_with(word)).map(|(c, d)| Pair { display: format!("{c:<11} {d}"), replacement: format!("{c} ") }).collect();
            return Ok((0, pairs));
        }
        Ok((pos, vec![]))
    }
}

impl Hinter for InputHelper {
    type Hint = String;
    fn hint(&self, line: &str, pos: usize, _ctx: &Context<'_>) -> Option<String> {
        if pos == line.len() && line.starts_with('/') && !line.contains(' ') && line.len() > 1 {
            let m: Vec<&(&str, &str)> = COMMANDS.iter().filter(|(c, _)| c.starts_with(line)).collect();
            if m.len() == 1 {
                return Some(m[0].0[line.len()..].to_string());
            }
        }
        None
    }
}

impl Highlighter for InputHelper {
    fn highlight_prompt<'b, 's: 'b, 'p: 'b>(&'s self, prompt: &'p str, _default: bool) -> Cow<'b, str> {
        let color = match self.shared.mode() {
            Mode::Ask => "",
            Mode::Verified => GREEN,
            Mode::Plan => BLUE,
        };
        Cow::Owned(format!("{BOLD}{color}{prompt}{RESET}"))
    }
    fn highlight_hint<'h>(&self, hint: &'h str) -> Cow<'h, str> {
        Cow::Owned(format!("\x1b[2m{hint}{RESET}"))
    }
    fn highlight_char(&self, _line: &str, _pos: usize, _kind: CmdKind) -> bool {
        false
    }
}

impl Validator for InputHelper {
    fn validate(&self, ctx: &mut ValidationContext) -> rustyline::Result<ValidationResult> {
        if ctx.input().ends_with('\\') {
            Ok(ValidationResult::Incomplete)
        } else {
            Ok(ValidationResult::Valid(None))
        }
    }
}

impl rustyline::Helper for InputHelper {}

/// Shift+Tab: cycle the mode and say so above the prompt.
struct CycleMode(Arc<Shared>);

impl ConditionalEventHandler for CycleMode {
    fn handle(&self, _evt: &Event, _n: RepeatCount, _positive: bool, _ctx: &EventContext) -> Option<Cmd> {
        let next = self.0.mode().next();
        self.0.mode.store(mode_code(next), Ordering::Relaxed);
        if let Some(p) = self.0.printer.lock().as_mut() {
            let _ = p.print(format!("\x1b[2m⏵ mode {}{}{RESET}\x1b[2m · {} (shift+tab to cycle){RESET}", BOLD, next.as_str(), mode_blurb(next)));
        }
        Some(Cmd::Repaint)
    }
}

/// Esc twice quickly: rewind.
struct DoubleEsc(Arc<Shared>);

impl ConditionalEventHandler for DoubleEsc {
    fn handle(&self, _evt: &Event, _n: RepeatCount, _positive: bool, _ctx: &EventContext) -> Option<Cmd> {
        let mut last = self.0.last_esc.lock();
        let now = Instant::now();
        if last.map(|t| now.duration_since(t).as_millis() < 700).unwrap_or(false) {
            *last = None;
            self.0.rewind.store(true, Ordering::Relaxed);
            return Some(Cmd::Interrupt);
        }
        *last = Some(now);
        Some(Cmd::Noop)
    }
}

pub type Editor = rustyline::Editor<InputHelper, rustyline::history::FileHistory>;

pub fn editor(shared: Arc<Shared>) -> rustyline::Result<Editor> {
    let cfg = rustyline::Config::builder().auto_add_history(false).completion_type(rustyline::CompletionType::List).max_history_size(2000)?.build();
    let mut rl: Editor = rustyline::Editor::with_config(cfg)?;
    rl.set_helper(Some(InputHelper { shared: shared.clone() }));
    rl.bind_sequence(KeyEvent(KeyCode::BackTab, Modifiers::NONE), EventHandler::Conditional(Box::new(CycleMode(shared.clone()))));
    rl.bind_sequence(KeyEvent(KeyCode::Tab, Modifiers::SHIFT), EventHandler::Conditional(Box::new(CycleMode(shared.clone()))));
    rl.bind_sequence(KeyEvent(KeyCode::Esc, Modifiers::NONE), EventHandler::Conditional(Box::new(DoubleEsc(shared.clone()))));
    rl.bind_sequence(KeyEvent(KeyCode::Enter, Modifiers::ALT), EventHandler::Simple(Cmd::Newline));
    rl.bind_sequence(KeyEvent(KeyCode::Enter, Modifiers::SHIFT), EventHandler::Simple(Cmd::Newline));
    if let Ok(p) = rl.create_external_printer() {
        *shared.printer.lock() = Some(Box::new(p));
    }
    Ok(rl)
}

/// The text the user meant: `\` line continuations joined with newlines.
pub fn clean(line: &str) -> String {
    line.replace("\\\r\n", "\n").replace("\\\n", "\n").trim().to_string()
}
