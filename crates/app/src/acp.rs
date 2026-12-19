//! `throng acp`: an Agent Client Protocol agent on stdio.
//!
//! Zed, JetBrains IDEs and other ACP editors start `throng acp` and speak
//! JSON-RPC over its stdin and stdout (https://agentclientprotocol.com). Each
//! ACP session is a throng [`Session`] on the editor's folder, in verified mode
//! by default: edits reach the files only after the engine check passes.
//!
//! A turn streams the lead's text (`agent_message_chunk`), every tool call
//! (`tool_call`, then `tool_call_update`; edits carry diffs), the todo list
//! (`plan`) and the hand-back check, and ends with one plain outcome line:
//! verified, not verified or no change. Where the session would ask the user
//! (ask-mode commands, questions, applying edits in ask mode) the agent sends
//! `session/request_permission`. `session/cancel` interrupts the turn.
//!
//! stdout carries only ACP messages; logs go to stderr.

use crate::core::Core;
use crate::setup;
use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v1::schema as acp;
use agent_client_protocol::v1::ConnectionTo;
use agent_client_protocol::{Agent, Client, Error as AcpError, Stdio};
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use throng_engine::tree::WorkspaceState;
use throng_harness::session::config::{LocalProviders, ModelSpec};
use throng_harness::session::markup::MarkupFilter;
use throng_harness::session::verdict::{self, Outcome, Verdict};
use throng_harness::session::{visible_text, Mode, Session, SessionEvent, SessionOptions, Todo, TurnOutcome};

/// The auth method id: a terminal run of `throng --setup` (doctor plus first-run model setup).
pub const SETUP_METHOD: &str = "throng-setup";

/// What `initialize` and `session/new` say when no model is usable.
pub const NO_MODEL: &str = "throng found no model to use. Run `throng doctor` in a terminal to see what is missing, \
or `throng --setup` to pick one: your Claude plan (Claude Code signed in), your ChatGPT plan (Codex signed in), an API key, or local models with Ollama.";

pub struct AcpArgs {
    /// Lead model for every session (`--model provider/model`); default: config, then detection.
    pub model: Option<ModelSpec>,
    /// Starting mode of new sessions (default verified).
    pub mode: Option<Mode>,
}

struct Live {
    session: Session,
    cancelled: AtomicBool,
}

struct Agentd {
    core: Arc<Core>,
    model: Option<ModelSpec>,
    mode: Mode,
    sessions: Mutex<HashMap<String, Arc<Live>>>,
    seq: AtomicU64,
}

/// Serve ACP on stdin/stdout until the editor closes the connection.
pub async fn serve(data_dir: Option<PathBuf>, a: AcpArgs) -> anyhow::Result<i32> {
    let st = Arc::new(Agentd { core: Core::new(data_dir), model: a.model, mode: a.mode.unwrap_or(Mode::Verified), sessions: Mutex::new(HashMap::new()), seq: AtomicU64::new(0) });
    let (s1, s2, s3, s4, s5, s6) = (st.clone(), st.clone(), st.clone(), st.clone(), st.clone(), st.clone());
    let r = Agent
        .v1()
        .name("throng")
        .on_receive_request(
            async move |_req: acp::InitializeRequest, responder, _cx: ConnectionTo<Client>| {
                let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
                responder.respond(initialize_response(s1.model_ready(&cwd)))
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |req: acp::AuthenticateRequest, responder, _cx: ConnectionTo<Client>| {
                let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
                if req.method_id.0.as_ref() != SETUP_METHOD {
                    return responder.respond_with_error(AcpError::invalid_params().data(json!(format!("unknown auth method; use {SETUP_METHOD}"))));
                }
                if s2.model_ready(&cwd) {
                    responder.respond(acp::AuthenticateResponse::new())
                } else {
                    responder.respond_with_error(AcpError::auth_required().data(json!(NO_MODEL)))
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |req: acp::NewSessionRequest, responder, _cx: ConnectionTo<Client>| {
                let st = s3.clone();
                // Opening snapshots the repository: off the dispatch loop.
                tokio::spawn(async move {
                    let _ = match st.new_session(req).await {
                        Ok(r) => responder.respond(r),
                        Err(e) => responder.respond_with_error(e),
                    };
                });
                Ok(())
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |req: acp::SetSessionModeRequest, responder, _cx: ConnectionTo<Client>| match s4.set_mode(&req) {
                Ok(()) => responder.respond(acp::SetSessionModeResponse::new()),
                Err(e) => responder.respond_with_error(e),
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |req: acp::PromptRequest, responder, cx: ConnectionTo<Client>| {
                let st = s5.clone();
                // In dispatch order, so a session/cancel sent right after this prompt applies to it.
                st.arm(req.session_id.0.as_ref());
                // A turn runs for minutes and asks the editor things: never on the dispatch loop.
                tokio::spawn(async move {
                    let _ = match st.prompt(req, cx).await {
                        Ok(r) => responder.respond(r),
                        Err(e) => responder.respond_with_error(e),
                    };
                });
                Ok(())
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_notification(
            async move |n: acp::CancelNotification, _cx: ConnectionTo<Client>| {
                s6.cancel(n.session_id.0.as_ref());
                Ok(())
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .connect_to(Stdio::new())
        .await;
    for live in st.sessions.lock().drain().map(|(_, v)| v) {
        live.session.interrupt();
    }
    match r {
        Ok(()) => Ok(0),
        Err(e) => {
            eprintln!("throng acp: {e}");
            Ok(1)
        }
    }
}

/// The `initialize` result: capabilities, identity and the terminal setup method
/// (the registry requires an `agent` or `terminal` auth method).
pub fn initialize_response(model_ready: bool) -> acp::InitializeResponse {
    let description = if model_ready {
        "Run `throng doctor` and pick or change the model throng uses (your Claude plan, your ChatGPT plan through Codex, an API key, or local Ollama).".to_string()
    } else {
        NO_MODEL.to_string()
    };
    let setup = acp::AuthMethodTerminal::new(SETUP_METHOD, "Set up a model in a terminal").description(description).args(vec!["--setup".to_string()]);
    let mut meta = acp::Meta::new();
    meta.insert("throng".into(), json!({"model_ready": model_ready, "doctor": "throng doctor"}));
    acp::InitializeResponse::new(ProtocolVersion::V1)
        .agent_capabilities(acp::AgentCapabilities::new().prompt_capabilities(acp::PromptCapabilities::new().embedded_context(true)))
        .auth_methods(vec![acp::AuthMethod::Terminal(setup)])
        .agent_info(acp::Implementation::new("throng", crate::core::VERSION).title("throng"))
        .meta(meta)
}

fn modes(current: Mode) -> acp::SessionModeState {
    let m = |mode: Mode, name: &str, d: &str| acp::SessionMode::new(mode.as_str(), name).description(d.to_string());
    acp::SessionModeState::new(
        current.as_str(),
        vec![
            m(Mode::Verified, "Verified", "Edits reach your files only after the tests pass."),
            m(Mode::Ask, "Ask", "Edits stay in throng's workspace until you approve applying them."),
            m(Mode::Plan, "Plan", "Read-only: throng investigates and plans, nothing is edited."),
        ],
    )
}

fn invalid(msg: impl Into<String>) -> AcpError {
    AcpError::invalid_params().data(json!(msg.into()))
}

fn internal(msg: impl Into<String>) -> AcpError {
    AcpError::internal_error().data(json!(msg.into()))
}

impl Agentd {
    fn model_ready(&self, repo: &Path) -> bool {
        if self.model.is_some() {
            return true;
        }
        !matches!(setup::pick(repo, LocalProviders::probe()), setup::Pick::Nothing)
    }

    fn live(&self, id: &str) -> Result<Arc<Live>, AcpError> {
        self.sessions.lock().get(id).cloned().ok_or_else(|| invalid(format!("no session {id}; call session/new first")))
    }

    async fn new_session(&self, req: acp::NewSessionRequest) -> Result<acp::NewSessionResponse, AcpError> {
        if !req.cwd.is_absolute() {
            return Err(invalid("cwd must be an absolute path"));
        }
        let repo = crate::repl::repo_root(&req.cwd);
        if !self.model_ready(&repo) {
            return Err(AcpError::auth_required().data(json!(NO_MODEL)));
        }
        let mut o = SessionOptions::new(repo, self.core.engine.config().data_dir.clone());
        o.mode = Some(self.mode);
        o.model = self.model.clone();
        o.interactive = true;
        o.auto_approve = false;
        let session = Session::open(o, self.core.engine.clone(), self.core.sched.clone()).await.map_err(|e| internal(format!("{e:#}")))?;
        let id = session.id().to_string();
        let mode = session.mode();
        self.sessions.lock().insert(id.clone(), Arc::new(Live { session, cancelled: AtomicBool::new(false) }));
        Ok(acp::NewSessionResponse::new(id).modes(modes(mode)))
    }

    fn set_mode(&self, req: &acp::SetSessionModeRequest) -> Result<(), AcpError> {
        let live = self.live(req.session_id.0.as_ref())?;
        let m = Mode::parse(req.mode_id.0.as_ref()).ok_or_else(|| invalid("mode must be verified, ask or plan"))?;
        live.session.set_mode(m);
        Ok(())
    }

    /// A new prompt: forget cancels meant for earlier turns.
    fn arm(&self, id: &str) {
        if let Some(live) = self.sessions.lock().get(id) {
            live.cancelled.store(false, Ordering::SeqCst);
        }
    }

    fn cancel(&self, id: &str) {
        if let Some(live) = self.sessions.lock().get(id).cloned() {
            live.cancelled.store(true, Ordering::SeqCst);
            live.session.interrupt();
        }
    }

    async fn prompt(&self, req: acp::PromptRequest, cx: ConnectionTo<Client>) -> Result<acp::PromptResponse, AcpError> {
        let sid = req.session_id.clone();
        let live = self.live(sid.0.as_ref())?;
        if live.session.is_running() {
            return Err(AcpError::invalid_request().data(json!("a turn is already running in this session; cancel it or wait")));
        }
        let text = prompt_text(&req.prompt, live.session.repo());
        if text.trim().is_empty() {
            return Err(invalid("the prompt has no text"));
        }
        let session = live.session.clone();
        let mut rx = session.subscribe();
        let mut fwd = Forwarder::new(cx.clone(), sid.clone(), session.clone(), &self.seq);
        let runner = session.clone();
        let mut turn = tokio::spawn(async move { runner.send(&text).await });
        let mut events_open = true;
        // Every update of the turn goes out before the prompt response (ACP requires it after a cancel).
        let result = loop {
            tokio::select! {
                biased;
                ev = rx.recv(), if events_open => match ev {
                    Ok(e) => {
                        // A cancel that arrived before the turn installed its stop token.
                        if matches!(&e, SessionEvent::Turn { phase, .. } if phase == "start") && live.cancelled.load(Ordering::SeqCst) {
                            session.interrupt();
                        }
                        fwd.event(e)
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => fwd.say(&format!("\n(throng: skipped {n} progress events)\n")),
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => events_open = false,
                },
                r = &mut turn => {
                    while let Ok(e) = rx.try_recv() {
                        fwd.event(e);
                    }
                    break r;
                }
            }
        };
        fwd.close_open_tool();
        let cancelled = live.cancelled.load(Ordering::SeqCst);
        let outcome = match result {
            Ok(Ok(o)) => o,
            Ok(Err(e)) if cancelled => TurnOutcome { stopped: Some(format!("interrupted ({e:#})")), ..Default::default() },
            Ok(Err(e)) => return Err(internal(format!("{e:#}"))),
            Err(e) => return Err(internal(format!("the turn failed: {e}"))),
        };
        let mode = session.mode();
        let mut verdict = TurnVerdict::of(&outcome, mode);
        if mode == Mode::Ask && !outcome.pending.is_empty() && !cancelled {
            if let Some(files) = ask_apply(&cx, &sid, &session, &outcome, &self.seq).await {
                verdict.applied = files;
                verdict.pending = session.pending();
                verdict.applied_by_user();
            }
        }
        fwd.say(&format!("\n\n{}", verdict.line()));
        let stop = if cancelled || outcome.stopped.as_deref().is_some_and(|s| s.starts_with("interrupted")) {
            acp::StopReason::Cancelled
        } else if outcome.stopped.as_deref() == Some("max steps") {
            acp::StopReason::MaxTurnRequests
        } else {
            acp::StopReason::EndTurn
        };
        let mut meta = acp::Meta::new();
        meta.insert("throng".into(), verdict.json());
        Ok(acp::PromptResponse::new(stop).meta(meta))
    }
}

/// The prompt as one goal: text blocks as they are, file links as @mentions
/// (throng attaches mentioned files), embedded text resources inline.
pub fn prompt_text(blocks: &[acp::ContentBlock], repo: &Path) -> String {
    let mut out: Vec<String> = Vec::new();
    for b in blocks {
        match b {
            acp::ContentBlock::Text(t) => out.push(t.text.clone()),
            acp::ContentBlock::ResourceLink(l) => out.push(mention(&l.uri, repo).unwrap_or_else(|| l.uri.clone())),
            acp::ContentBlock::Resource(r) => {
                if let acp::EmbeddedResourceResource::TextResourceContents(t) = &r.resource {
                    let name = mention(&t.uri, repo).unwrap_or_else(|| t.uri.clone());
                    out.push(format!("{name}:\n```\n{}\n```", t.text.trim_end()));
                }
            }
            _ => {}
        }
    }
    out.join("\n")
}

/// `file:///repo/src/a.rs` -> `@src/a.rs` when the file is inside the repo.
fn mention(uri: &str, repo: &Path) -> Option<String> {
    let raw = uri.strip_prefix("file://")?;
    let decoded = raw.replace("%20", " ");
    // file:///C:/x on Windows: drop the slash before the drive letter.
    let p = if cfg!(windows) && decoded.len() > 2 && decoded.as_bytes()[0] == b'/' && decoded.as_bytes()[2] == b':' { decoded[1..].to_string() } else { decoded };
    let rel = Path::new(&p).strip_prefix(repo).ok()?;
    let rel = rel.to_string_lossy().replace('\\', "/");
    (!rel.is_empty()).then(|| format!("@{rel}"))
}

/// The plain outcome of a turn, as the editor shows it, built from the
/// session's shared verdict (`throng.verdict/1`): `verified` only for a
/// `verified_change`. The line and the prompt response's `_meta.throng`
/// keep their shape; `_meta.throng.verdict` carries the whole verdict.
#[derive(Clone, Debug, PartialEq)]
pub struct TurnVerdict {
    /// verified | not_verified | no_change
    pub outcome: &'static str,
    pub applied: Vec<String>,
    pub pending: Vec<String>,
    pub check: Option<String>,
    pub note: Option<String>,
    pub stopped: Option<String>,
    pub cost_usd: f64,
    pub mode: Mode,
    /// The session's verdict of the turn.
    pub verdict: Option<Verdict>,
}

impl TurnVerdict {
    pub fn of(o: &TurnOutcome, mode: Mode) -> TurnVerdict {
        let changed = !o.pending.is_empty() || !o.changed.is_empty() || !o.applied.is_empty();
        let (outcome, note) = match o.verdict.as_deref() {
            Some(v) => (
                match v.outcome {
                    Outcome::VerifiedChange => "verified",
                    Outcome::NotVerified | Outcome::UncheckedChange => "not_verified",
                    Outcome::Error if changed => "not_verified",
                    Outcome::NoChange | Outcome::Answered | Outcome::Error => "no_change",
                },
                v.note.clone().or_else(|| o.verify_note.clone()),
            ),
            // A turn without a verdict (it did not finish): never verified.
            None => (if changed { "not_verified" } else { "no_change" }, o.verify_note.clone()),
        };
        TurnVerdict {
            outcome,
            applied: o.applied.clone(),
            pending: o.pending.clone(),
            check: o.check.as_ref().map(|c| c.summary.clone()),
            note,
            stopped: o.stopped.clone(),
            cost_usd: o.cost_usd,
            mode,
            verdict: o.verdict.as_deref().cloned(),
        }
    }

    /// Ask mode: the user chose to apply. A change whose checks passed and
    /// that only waited for the user (the verdict's pending note) is now in
    /// the files, so it is a verified change; anything else stays what it was.
    pub fn applied_by_user(&mut self) {
        if self.applied.is_empty() || !self.pending.is_empty() {
            return;
        }
        if let Some(v) = self.verdict.as_mut().filter(|v| v.outcome == Outcome::NotVerified && v.note.as_deref() == Some(verdict::NOTE_ASK_PENDING)) {
            v.outcome = Outcome::VerifiedChange;
            v.exit_code = v.outcome.exit_code();
            v.note = None;
            self.outcome = "verified";
            self.note = None;
        }
    }

    /// One plain line: what happened to the user's files and why.
    pub fn line(&self) -> String {
        let check = self.check.as_deref().map(|c| format!(" Check: {c}.")).unwrap_or_default();
        let stopped = self.stopped.as_deref().map(|s| format!(" Stopped: {s}.")).unwrap_or_default();
        let files = |v: &[String]| v.join(", ");
        match self.outcome {
            "verified" if !self.applied.is_empty() => format!("throng: verified. Applied {}.{check}{stopped}", files(&self.applied)),
            "verified" if !self.pending.is_empty() => format!("throng: verified, not applied yet: {}.{check}{stopped}", files(&self.pending)),
            "verified" => format!("throng: verified.{check}{stopped}"),
            "not_verified" => {
                let why = self.note.as_deref().map(|n| format!(" {n}.")).unwrap_or_default();
                // The unverified edits are in the user's files now; say so, and why:
                // ask mode's "Apply anyway" is the user's choice, while verified mode
                // applies a change its check accepted (no new failures) that the
                // verdict still does not call verified (tests that failed before fail).
                let applied = match (self.applied.is_empty(), self.mode) {
                    (true, _) => String::new(),
                    (false, Mode::Ask) => format!(" Applied anyway, as you chose: {}.", files(&self.applied)),
                    (false, _) => format!(" Applied to your files, because the check found no new failure: {}.", files(&self.applied)),
                };
                let kept = if self.pending.is_empty() {
                    String::new()
                } else if self.applied.is_empty() {
                    format!(" Your files were not changed; the edits to {} stay in throng's workspace.", files(&self.pending))
                } else {
                    format!(" The edits to {} stay in throng's workspace.", files(&self.pending))
                };
                format!("throng: not verified.{why}{check}{applied}{kept}{stopped}")
            }
            _ => format!("throng: no change. No files were edited.{check}{stopped}"),
        }
    }

    pub fn json(&self) -> Value {
        json!({
            "outcome": self.outcome,
            "applied": self.applied,
            "pending": self.pending,
            "check": self.check,
            "note": self.note,
            "stopped": self.stopped,
            "cost_usd": self.cost_usd,
            "mode": self.mode.as_str(),
            "verdict": self.verdict,
        })
    }
}

/// Ask mode: offer to write the turn's edits to the files. Returns the files applied.
async fn ask_apply(cx: &ConnectionTo<Client>, sid: &acp::SessionId, session: &Session, o: &TurnOutcome, seq: &AtomicU64) -> Option<Vec<String>> {
    // Ask mode applies nothing itself: a change whose checks pass waits for this choice.
    let verified = o.verified == Some(true) || o.verdict.as_deref().is_some_and(|v| v.note.as_deref() == Some(verdict::NOTE_ASK_PENDING));
    let title = format!("Apply {} edited file(s){}: {}", o.pending.len(), if verified { " (checks pass)" } else { " (NOT verified)" }, o.pending.join(", "));
    let call = acp::ToolCallUpdate::new(
        format!("apply-{}", seq.fetch_add(1, Ordering::Relaxed) + 1),
        acp::ToolCallUpdateFields::new().title(title).kind(acp::ToolKind::Edit).locations(o.pending.iter().map(|p| acp::ToolCallLocation::new(session.repo().join(p))).collect::<Vec<_>>()),
    );
    let options = vec![
        acp::PermissionOption::new("apply", if verified { "Apply" } else { "Apply anyway" }, acp::PermissionOptionKind::AllowOnce),
        acp::PermissionOption::new("keep", "Keep them unapplied", acp::PermissionOptionKind::RejectOnce),
    ];
    let r = cx.send_request(acp::RequestPermissionRequest::new(sid.clone(), call, options)).block_task().await.ok()?;
    match r.outcome {
        acp::RequestPermissionOutcome::Selected(s) if s.option_id.0.as_ref() == "apply" => session.apply().await.ok(),
        _ => None,
    }
}

fn tool_kind(name: &str) -> acp::ToolKind {
    match name {
        "read_file" | "list_files" | "repo_map" | "git_status" | "git_log" | "git_diff" => acp::ToolKind::Read,
        "search" | "find_code" | "vault_search" | "vault_read" => acp::ToolKind::Search,
        "edit_file" | "write_file" => acp::ToolKind::Edit,
        "check" | "run" | "git_commit" | "git_branch" | "git_pr" => acp::ToolKind::Execute,
        "todo" => acp::ToolKind::Think,
        _ => acp::ToolKind::Other,
    }
}

fn plan(items: &[Todo]) -> acp::Plan {
    acp::Plan::new(
        items
            .iter()
            .map(|t| {
                let status = match t.status.as_str() {
                    "done" => acp::PlanEntryStatus::Completed,
                    "in_progress" => acp::PlanEntryStatus::InProgress,
                    _ => acp::PlanEntryStatus::Pending,
                };
                acp::PlanEntry::new(t.text.clone(), acp::PlanEntryPriority::Medium, status)
            })
            .collect(),
    )
}

/// Turns session events into ACP `session/update` notifications for one turn.
struct Forwarder<'a> {
    cx: ConnectionTo<Client>,
    sid: acp::SessionId,
    session: Session,
    seq: &'a AtomicU64,
    /// The ACP id of the tool call running now (permission prompts belong to it).
    open_tool: Option<String>,
    /// Session call id -> the ACP id it was announced under. Session ids are
    /// not unique within an ACP session (the Ollama lane numbers each reply's
    /// calls from 1, text-format lanes restart every turn), and ACP requires
    /// `toolCallId` to be unique within the session.
    ids: HashMap<String, String>,
    /// Diffs of the running tool call.
    diffs: Vec<acp::ToolCallContent>,
    /// What each edited file holds after the edits reported so far.
    known: HashMap<String, String>,
    /// The workspace when the turn started (old text of a file's first edit).
    ws0: WorkspaceState,
    streamed: bool,
    need_sep: bool,
    /// Hides tool-call markup in streamed text.
    markup: MarkupFilter,
    /// Newlines just sent: never more than one blank line in a row.
    newlines: usize,
}

impl<'a> Forwarder<'a> {
    fn new(cx: ConnectionTo<Client>, sid: acp::SessionId, session: Session, seq: &'a AtomicU64) -> Self {
        let ws0 = session.workspace();
        Forwarder {
            cx,
            sid,
            session,
            seq,
            open_tool: None,
            ids: HashMap::new(),
            diffs: vec![],
            known: HashMap::new(),
            ws0,
            streamed: false,
            need_sep: false,
            markup: MarkupFilter::default(),
            newlines: 0,
        }
    }

    fn update(&self, u: acp::SessionUpdate) {
        let _ = self.cx.send_notification(acp::SessionNotification::new(self.sid.clone(), u));
    }

    fn say(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        self.update(acp::SessionUpdate::AgentMessageChunk(acp::ContentChunk::new(acp::ContentBlock::Text(acp::TextContent::new(text.to_string())))));
    }

    fn text(&mut self, text: &str) {
        let t = if self.need_sep { format!("\n\n{text}") } else { text.to_string() };
        self.need_sep = false;
        let mut out = String::with_capacity(t.len());
        for c in t.chars() {
            if c == '\n' {
                self.newlines += 1;
                if self.newlines > 2 {
                    continue;
                }
            } else if c != '\r' && !(c.is_whitespace() && self.newlines > 0) {
                self.newlines = 0;
            }
            out.push(c);
        }
        self.say(&out);
    }

    fn close_open_tool(&mut self) {
        if let Some(id) = self.open_tool.take() {
            self.update(acp::SessionUpdate::ToolCallUpdate(acp::ToolCallUpdate::new(id, acp::ToolCallUpdateFields::new().status(acp::ToolCallStatus::Failed))));
        }
    }

    fn event(&mut self, e: SessionEvent) {
        match e {
            SessionEvent::Message { phase, role, text } if role == "assistant" => {
                if phase == "delta" {
                    let shown = self.markup.push(&text);
                    if !shown.is_empty() {
                        self.text(&shown);
                    }
                    self.streamed = true;
                } else {
                    let rest = std::mem::take(&mut self.markup).flush();
                    if !rest.is_empty() {
                        self.text(&rest);
                    }
                    if !self.streamed {
                        let shown = visible_text(&text);
                        if !shown.is_empty() {
                            self.text(&shown);
                        }
                    }
                    self.streamed = false;
                    self.need_sep = true;
                }
            }
            SessionEvent::Tool { phase, call_id, name, label, ok, output, .. } => {
                if phase == "start" {
                    self.need_sep = true;
                    self.diffs.clear();
                    let id = format!("tool-{}", self.seq.fetch_add(1, Ordering::Relaxed) + 1);
                    self.ids.insert(call_id, id.clone());
                    self.open_tool = Some(id.clone());
                    let call = acp::ToolCall::new(id, label).kind(tool_kind(&name)).status(acp::ToolCallStatus::InProgress);
                    self.update(acp::SessionUpdate::ToolCall(call));
                } else {
                    let open = self.open_tool.take();
                    let call_id = self.ids.remove(&call_id).or(open).unwrap_or(call_id);
                    let mut content = std::mem::take(&mut self.diffs);
                    if content.is_empty() && !output.trim().is_empty() {
                        content.push(acp::ToolCallContent::Content(acp::Content::new(acp::ContentBlock::Text(acp::TextContent::new(output)))));
                    }
                    let status = if ok == Some(true) { acp::ToolCallStatus::Completed } else { acp::ToolCallStatus::Failed };
                    self.update(acp::SessionUpdate::ToolCallUpdate(acp::ToolCallUpdate::new(call_id, acp::ToolCallUpdateFields::new().status(status).content(content))));
                }
            }
            SessionEvent::Diff { path, diff, .. } => {
                let old = self.known.get(&path).cloned().unwrap_or_else(|| self.ws0.read(&path).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default());
                let new = apply_unified(&old, &diff).unwrap_or_else(|| self.session.workspace().read(&path).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default());
                let had = self.known.contains_key(&path) || self.ws0.read(&path).is_ok();
                let d = acp::Diff::new(self.session.repo().join(&path), new.clone()).old_text(had.then_some(old));
                self.known.insert(path, new);
                let d = acp::ToolCallContent::Diff(d);
                if self.open_tool.is_some() {
                    self.diffs.push(d);
                } else {
                    // A swarm's merged change arrives outside a tool call: its own completed entry.
                    let id = format!("merge-{}", self.seq.fetch_add(1, Ordering::Relaxed) + 1);
                    self.update(acp::SessionUpdate::ToolCall(acp::ToolCall::new(id, "merged swarm change").kind(acp::ToolKind::Edit).status(acp::ToolCallStatus::Completed).content(vec![d])));
                }
            }
            SessionEvent::Check { check, source } if source == "final" => {
                let id = format!("gate-{}", self.seq.fetch_add(1, Ordering::Relaxed) + 1);
                let status = if check.ok { acp::ToolCallStatus::Completed } else { acp::ToolCallStatus::Failed };
                let body = acp::ToolCallContent::Content(acp::Content::new(acp::ContentBlock::Text(acp::TextContent::new(check.summary.clone()))));
                self.update(acp::SessionUpdate::ToolCall(acp::ToolCall::new(id, "verification gate (tests on the changed code)").kind(acp::ToolKind::Execute).status(status).content(vec![body])));
                self.need_sep = true;
            }
            SessionEvent::Todo { items } => self.update(acp::SessionUpdate::Plan(plan(&items))),
            SessionEvent::Permission { id, kind, detail } => self.ask_permission(id, kind, detail),
            SessionEvent::Question { id, question, options } => self.ask_question(id, question, options),
            SessionEvent::Notice { level, text } if level == "warn" || level == "error" => {
                self.need_sep = true;
                self.text(&format!("throng {level}: {text}"));
                self.need_sep = true;
            }
            _ => {}
        }
    }

    /// The session waits for a yes or no: ask the editor (in its own task, so
    /// a cancel still gets through while the editor shows the prompt).
    fn ask_permission(&self, id: String, kind: String, detail: String) {
        let tool = self.open_tool.clone().unwrap_or_else(|| format!("permission-{id}"));
        let call = acp::ToolCallUpdate::new(tool, acp::ToolCallUpdateFields::new().title(format!("{kind}: {detail}")));
        let options = vec![
            acp::PermissionOption::new("y", "Allow once", acp::PermissionOptionKind::AllowOnce),
            acp::PermissionOption::new("a", "Always allow", acp::PermissionOptionKind::AllowAlways),
            acp::PermissionOption::new("n", "Deny", acp::PermissionOptionKind::RejectOnce),
        ];
        let (cx, sid, session) = (self.cx.clone(), self.sid.clone(), self.session.clone());
        tokio::spawn(async move {
            let answer = match cx.send_request(acp::RequestPermissionRequest::new(sid, call, options)).block_task().await {
                Ok(r) => match r.outcome {
                    acp::RequestPermissionOutcome::Selected(s) => s.option_id.0.to_string(),
                    _ => "n".to_string(),
                },
                Err(_) => "n".to_string(),
            };
            session.answer(&id, &answer);
        });
    }

    /// `ask_user` with choices: the choices as permission options; without
    /// choices the lead decides and says what it assumed.
    fn ask_question(&self, id: String, question: String, options: Vec<String>) {
        if options.is_empty() {
            self.session.answer(&id, "");
            return;
        }
        let tool = self.open_tool.clone().unwrap_or_else(|| format!("question-{id}"));
        let call = acp::ToolCallUpdate::new(tool, acp::ToolCallUpdateFields::new().title(question));
        let mut opts: Vec<acp::PermissionOption> = options.iter().enumerate().map(|(i, o)| acp::PermissionOption::new(format!("o{i}"), o.clone(), acp::PermissionOptionKind::AllowOnce)).collect();
        opts.push(acp::PermissionOption::new("skip", "Let throng decide", acp::PermissionOptionKind::RejectOnce));
        let (cx, sid, session) = (self.cx.clone(), self.sid.clone(), self.session.clone());
        tokio::spawn(async move {
            let answer = match cx.send_request(acp::RequestPermissionRequest::new(sid, call, opts)).block_task().await {
                Ok(acp::RequestPermissionResponse { outcome: acp::RequestPermissionOutcome::Selected(s), .. }) => {
                    s.option_id.0.strip_prefix('o').and_then(|i| i.parse::<usize>().ok()).and_then(|i| options.get(i).cloned()).unwrap_or_default()
                }
                _ => String::new(),
            };
            session.answer(&id, &answer);
        });
    }
}

/// Apply a unified diff as `throng_harness::tools::unified_diff` writes it.
/// None when it does not fit `old` (the caller then reads the workspace).
pub fn apply_unified(old: &str, diff: &str) -> Option<String> {
    let src: Vec<&str> = old.split_inclusive('\n').collect();
    let mut out = String::with_capacity(old.len() + diff.len());
    let mut pos = 0usize;
    let mut in_hunk = false;
    let mut last = ' ';
    for l in diff.split_inclusive('\n') {
        if l.starts_with("@@") {
            let a = l.split_whitespace().nth(1)?.strip_prefix('-')?;
            let mut it = a.split(',');
            let start: usize = it.next()?.parse().ok()?;
            let count: usize = match it.next() {
                Some(c) => c.parse().ok()?,
                None => 1,
            };
            let begin = if count == 0 { start } else { start.checked_sub(1)? };
            if begin < pos || begin > src.len() {
                return None;
            }
            for s in &src[pos..begin] {
                out.push_str(s);
            }
            pos = begin;
            in_hunk = true;
            continue;
        }
        if !in_hunk {
            continue;
        }
        let body = &l[1..];
        match l.as_bytes()[0] {
            b' ' => {
                let s = src.get(pos)?;
                if s.trim_end_matches(['\n', '\r']) != body.trim_end_matches(['\n', '\r']) {
                    return None;
                }
                out.push_str(s);
                pos += 1;
                last = ' ';
            }
            b'-' => {
                let s = src.get(pos)?;
                if s.trim_end_matches(['\n', '\r']) != body.trim_end_matches(['\n', '\r']) {
                    return None;
                }
                pos += 1;
                last = '-';
            }
            b'+' => {
                out.push_str(body);
                last = '+';
            }
            b'\\' => {
                // "\ No newline at end of file": the line before it has no newline.
                if last == '+' && out.ends_with('\n') {
                    out.pop();
                }
            }
            _ => return None,
        }
    }
    for s in &src[pos.min(src.len())..] {
        out.push_str(s);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use throng_harness::tools::unified_diff;

    fn roundtrip(old: &str, new: &str) {
        let (d, _, _) = unified_diff("f.txt", old, new);
        assert_eq!(apply_unified(old, &d).as_deref(), Some(new), "diff:\n{d}");
    }

    #[test]
    fn unified_diffs_apply_back() {
        roundtrip("a\nb\nc\n", "a\nB\nc\n");
        roundtrip("", "new file\nline 2\n");
        roundtrip("x\n", "");
        roundtrip("a\nb", "a\nb\nc");
        roundtrip("a\nb\n", "a\nb");
        roundtrip("a\r\nb\r\nc\r\n", "a\r\nB\r\nc\r\n");
        let long: String = (0..40).map(|i| format!("line {i}\n")).collect();
        let edited = long.replace("line 3\n", "LINE 3\n").replace("line 30\n", "line 30\nadded\n");
        roundtrip(&long, &edited);
        assert_eq!(apply_unified("other\n", &unified_diff("f", "a\nb\n", "a\nc\n").0), None);
    }

    fn with_verdict(o: &mut TurnOutcome, outcome: Outcome, note: Option<&str>) {
        let mut v = Verdict::new(outcome);
        v.note = note.map(String::from);
        o.verdict = Some(Box::new(v));
    }

    #[test]
    fn outcomes_are_plain() {
        let mut o = TurnOutcome::default();
        assert_eq!(TurnVerdict::of(&o, Mode::Verified).outcome, "no_change");
        assert!(TurnVerdict::of(&o, Mode::Verified).line().starts_with("throng: no change."));
        o.verified = Some(true);
        o.applied = vec!["calc.py".into()];
        with_verdict(&mut o, Outcome::VerifiedChange, None);
        let v = TurnVerdict::of(&o, Mode::Verified);
        assert_eq!(v.outcome, "verified");
        assert_eq!(v.line(), "throng: verified. Applied calc.py.");
        assert_eq!(v.json()["verdict"]["outcome"], "verified_change");
        // The legacy flag alone never makes a turn verified: the shared verdict decides.
        with_verdict(&mut o, Outcome::NotVerified, Some("the check fails on the change: 1 test failing"));
        let v = TurnVerdict::of(&o, Mode::Verified);
        assert_eq!(v.outcome, "not_verified");
        assert!(v.line().contains("1 test failing"), "{}", v.line());
        // Verified mode applied it (the check accepted it: only failures from before
        // the change are left). The user chose nothing, and the line says what happened.
        assert!(!v.line().contains("as you chose"), "{}", v.line());
        assert!(v.line().contains("Applied to your files, because the check found no new failure: calc.py."), "{}", v.line());
        o.verdict = None;
        assert_eq!(TurnVerdict::of(&o, Mode::Verified).outcome, "not_verified", "no verdict: not verified");
        o.verified = Some(false);
        o.applied.clear();
        o.pending = vec!["calc.py".into()];
        o.verify_note = Some("test_add fails".into());
        with_verdict(&mut o, Outcome::NotVerified, None);
        let v = TurnVerdict::of(&o, Mode::Verified);
        assert_eq!(v.outcome, "not_verified");
        assert!(v.line().contains("not verified. test_add fails."), "{}", v.line());
        assert!(v.line().contains("Your files were not changed"), "{}", v.line());
        assert_eq!(v.json()["outcome"], "not_verified");
        // Ask mode, "Apply anyway": the line must say the unverified edits are in the files now.
        let mut v = TurnVerdict::of(&o, Mode::Ask);
        v.applied = vec!["calc.py".into()];
        v.pending.clear();
        let line = v.line();
        assert!(line.starts_with("throng: not verified. test_add fails."), "{line}");
        assert!(line.contains("Applied anyway, as you chose: calc.py."), "{line}");
        assert!(!line.contains("not changed"), "{line}");
        // FV-8: ask mode's passing change is pending, not verified, until the user applies it.
        o.verify_note = None;
        with_verdict(&mut o, Outcome::NotVerified, Some(verdict::NOTE_ASK_PENDING));
        let mut v = TurnVerdict::of(&o, Mode::Ask);
        assert_eq!(v.outcome, "not_verified");
        assert!(v.line().contains("ask mode does not apply changes") && v.line().contains("Your files were not changed"), "{}", v.line());
        v.applied = vec!["calc.py".into()];
        v.pending.clear();
        v.applied_by_user();
        assert_eq!((v.outcome, v.verdict.as_ref().map(|x| x.outcome)), ("verified", Some(Outcome::VerifiedChange)));
        assert_eq!(v.line(), "throng: verified. Applied calc.py.");
        // A change that failed its checks stays not verified when applied anyway.
        with_verdict(&mut o, Outcome::NotVerified, Some("the check fails on the change: 1 test failing"));
        let mut v = TurnVerdict::of(&o, Mode::Ask);
        v.applied = vec!["calc.py".into()];
        v.pending.clear();
        v.applied_by_user();
        assert_eq!(v.outcome, "not_verified");
    }

    #[test]
    fn placeholders_are_not_markup() {
        // Text that only looks like the start of a tool call stays visible to its end.
        let t = "Run `pytest -k <function_name>` to check it.\nThe <invoked> flag and <functional> tag stay.\nDone.";
        for size in [1, 2, 5, 1000] {
            let mut f = MarkupFilter::default();
            let chars: Vec<char> = t.chars().collect();
            let mut out: String = chars.chunks(size).map(|c| f.push(&c.iter().collect::<String>())).collect();
            out.push_str(&f.flush());
            assert_eq!(out, t, "size {size}");
        }
        assert_eq!(visible_text(t), t);
    }

    #[test]
    fn streamed_markup_is_hidden_at_any_chunk_size() {
        let t = "I'll read the test first.\n\n<tool_call>\n<name>read_file</name>\n<arguments>{\"path\": \"t.py\"}</arguments>\n</tool_call>\n<invoke name=\"read_file\">\n<parameter name=\"path\">t.py</parameter>\n</invoke>\n<function_calls><invoke name=\"check\"></invoke></function_calls>\nThe test expects 5. a < b here.\n<function=check></function>\nDone.";
        for size in [1, 2, 3, 7, 50, 1000] {
            let mut f = MarkupFilter::default();
            let chars: Vec<char> = t.chars().collect();
            let mut out: String = chars.chunks(size).map(|c| f.push(&c.iter().collect::<String>())).collect();
            out.push_str(&f.flush());
            for bad in ["<tool", "</tool", "<invoke", "</invoke", "<function", "</function", "<name>", "read_file"] {
                assert!(!out.contains(bad), "size {size}: {bad} leaked: {out:?}");
            }
            for good in ["I'll read the test first.", "The test expects 5. a < b here.", "Done."] {
                assert!(out.contains(good), "size {size}: lost {good:?}: {out:?}");
            }
        }
    }

    #[test]
    fn tool_markup_is_not_shown() {
        let t =
            "I'll read the test first.\n\n\n<tool_call>\n{\"name\": \"read_file\", \"arguments\": {\"path\": \"t.py\"}}\n</tool_call>\n<tool_call>\n{\"name\": \"check\"}\n</tool_call>\n\nFixed it.";
        assert_eq!(visible_text(t), "I'll read the test first.\n\nFixed it.");
        let t = "Reading.\n<invoke name=\"read_file\">\n<parameter name=\"path\">a.py</parameter>\n</invoke>\nDone.";
        assert_eq!(visible_text(t), "Reading.\n\nDone.");
        assert_eq!(visible_text("<function=check></function>"), "");
        assert_eq!(visible_text("plain answer"), "plain answer");
    }

    #[test]
    fn file_links_become_mentions() {
        let repo = if cfg!(windows) { PathBuf::from("C:/r") } else { PathBuf::from("/r") };
        let uri = if cfg!(windows) { "file:///C:/r/src/a%20b.rs" } else { "file:///r/src/a%20b.rs" };
        assert_eq!(mention(uri, &repo).as_deref(), Some("@src/a b.rs"));
        assert_eq!(mention("https://x", &repo), None);
    }

    #[test]
    fn initialize_offers_terminal_setup() {
        let v = serde_json::to_value(initialize_response(false)).unwrap();
        assert_eq!(v["protocolVersion"], 1);
        let m = &v["authMethods"][0];
        assert_eq!(m["type"], "terminal");
        assert_eq!(m["id"], SETUP_METHOD);
        assert_eq!(m["args"], json!(["--setup"]));
        assert!(m["description"].as_str().unwrap().contains("throng doctor"));
        assert_eq!(v["agentInfo"]["name"], "throng");
    }
}
