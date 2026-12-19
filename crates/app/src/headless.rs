//! `throng -p "goal"`: one turn of the lead, no terminal UI. Prints the final
//! answer (or, with `--json`, every session event as a JSON line and a final
//! `result` line whose `verdict` field is the turn's verdict, schema
//! `throng.verdict/1`). Every run ends with exactly one `result` line under
//! `--json`, errors included.
//!
//! Exit codes follow the verdict (`throng_harness::session::verdict`):
//! 0 verified change (written to the files), or an answer in ask/plan mode;
//! 3 not verified, not applied, changed without a check, or no change
//! (verified mode asks for a change); 1 error (no model, provider failure,
//! bad arguments); 2 usage error. Under apply policy `best` (the default,
//! `--apply best`) a change that exits 3 may be in the files: the turn's best
//! attempt is written, and the verdict's `applied` field and its line
//! ("applied: yes (not verified)") say so. Under `--apply verified`, or when
//! no attempt qualifies, it stays pending in the session, and
//! [`apply_hint`] says how to write it anyway.

use crate::core::Core;
use serde_json::json;
use std::io::{IsTerminal, Read, Write};
use std::path::PathBuf;
use throng_harness::session::config::ModelSpec;
use throng_harness::session::verdict::{self, Verdict};
use throng_harness::session::{Mode, Session, SessionEvent, SessionOptions, TurnOutcome};

pub struct PrintArgs {
    pub prompt: String,
    pub json: bool,
    pub mode: Option<Mode>,
    pub model: Option<ModelSpec>,
    pub yes: bool,
    pub budget: Option<f64>,
    pub resume: Option<String>,
    pub repo: Option<PathBuf>,
    pub proof: ProofFlags,
}

/// `--no-proof`, `--examiner`, `--keep-proof-tests`: the proof gate's
/// command-line settings, over the `[proof]` config; and `--apply`, the
/// apply policy over `[session] apply`.
#[derive(Clone, Debug, Default)]
pub struct ProofFlags {
    pub off: bool,
    pub examiner: Option<ModelSpec>,
    pub keep_tests: bool,
    pub apply: Option<throng_harness::session::config::ApplyPolicy>,
}

impl ProofFlags {
    pub fn apply(&self, c: &mut throng_harness::session::config::Config) {
        if self.off {
            c.proof.enabled = Some(false);
        }
        if let Some(e) = &self.examiner {
            c.proof.examiner = Some(e.label());
        }
        if self.keep_tests {
            c.proof.keep_tests = Some(true);
        }
        if let Some(p) = self.apply {
            c.session.apply = Some(p.as_str().to_string());
        }
    }
}

/// Exit code of a turn: its verdict's. A turn without a verdict (never from
/// `Session::send`) exits 0 only when its change was verified.
pub fn exit_code(o: &TurnOutcome) -> i32 {
    if let Some(v) = &o.verdict {
        return v.exit_code;
    }
    if o.stopped.as_deref().is_some_and(|s| s.starts_with("error")) {
        return verdict::EXIT_ERROR;
    }
    if o.verified == Some(true) {
        verdict::EXIT_OK
    } else {
        verdict::EXIT_NOT_DONE
    }
}

/// How to write a turn's pending change to the files anyway: resume its
/// session, then `/apply` (the session's own apply, which refuses files
/// that changed on disk since).
pub fn apply_hint(session: &str, repo: Option<&std::path::Path>) -> String {
    let repo = repo.map(|r| format!(" --repo \"{}\"", r.display())).unwrap_or_default();
    format!("throng --resume {session}{repo}, then type /apply")
}

/// "NOT applied: 1 file(s) stay pending in session s1 (README.md). To apply
/// anyway: throng --resume s1, then type /apply". None when nothing is pending.
pub fn not_applied_line(o: &TurnOutcome, session: &str, repo: Option<&std::path::Path>) -> Option<String> {
    if o.pending.is_empty() {
        return None;
    }
    // "anyway" when the change did not pass its checks; ask mode's passing change only waits for you.
    let passed = o.verdict.as_deref().is_some_and(|v| v.outcome == verdict::Outcome::VerifiedChange || v.note.as_deref() == Some(verdict::NOTE_ASK_PENDING));
    let anyway = if passed { "" } else { " anyway" };
    let shown: Vec<&str> = o.pending.iter().take(5).map(String::as_str).collect();
    let more = if o.pending.len() > shown.len() { format!(" and {} more", o.pending.len() - shown.len()) } else { String::new() };
    Some(format!("NOT applied: {} file(s) stay pending in session {session} ({}{more}). To apply{anyway}: {}", o.pending.len(), shown.join(", "), apply_hint(session, repo)))
}

/// The `--json` result line of a run that ended without a turn (no model, bad
/// arguments, the session could not open): an error verdict.
pub fn error_result(message: &str, code: i32, model: Option<&ModelSpec>) -> serde_json::Value {
    let mut v = Verdict::error(message, code);
    if let Some(m) = model {
        v.model = m.label();
    }
    json!({"type": "result", "exit_code": code, "error": message, "verdict": v})
}

/// Report an error that ends the run: the `--json` result line on stdout, the
/// message on stderr. Returns the exit code.
fn fail(json_out: bool, message: &str, code: i32, model: Option<&ModelSpec>) -> i32 {
    if json_out {
        println!("{}", error_result(message, code, model));
    }
    eprintln!("throng: {message}");
    code
}

pub async fn run(data_dir: Option<PathBuf>, a: PrintArgs) -> anyhow::Result<i32> {
    let mut prompt = a.prompt.clone();
    if prompt == "-" || (prompt.is_empty() && !std::io::stdin().is_terminal()) {
        let mut s = String::new();
        std::io::stdin().read_to_string(&mut s)?;
        prompt = s;
    }
    if prompt.trim().is_empty() {
        return Ok(fail(a.json, "-p needs a prompt (or - to read it from stdin)", verdict::EXIT_USAGE, a.model.as_ref()));
    }
    let core = Core::new(data_dir);
    let data = core.engine.config().data_dir.clone();
    let repo = match &a.repo {
        Some(r) => r.clone(),
        None => crate::repl::repo_root(&std::env::current_dir()?),
    };
    let mut o = SessionOptions::new(repo, data);
    o.mode = Some(a.mode.unwrap_or(Mode::Verified));
    o.model = a.model.clone();
    o.resume = a.resume.clone();
    o.budget_usd = a.budget;
    o.interactive = false;
    o.auto_approve = a.yes;
    a.proof.apply(&mut o.config);
    let session = match Session::open(o, core.engine.clone(), core.sched.clone()).await {
        Ok(s) => s,
        Err(e) => return Ok(fail(a.json, &format!("{e:#}"), verdict::EXIT_ERROR, a.model.as_ref())),
    };
    let mut rx = session.subscribe();
    let json_out = a.json;
    let printer = tokio::spawn(async move {
        let mut out = std::io::stdout();
        let mut err = std::io::stderr();
        let tty = err.is_terminal();
        while let Ok(e) = rx.recv().await {
            let end = matches!(&e, SessionEvent::Turn { phase, .. } if phase == "end");
            if json_out {
                let _ = writeln!(out, "{}", serde_json::to_string(&e).unwrap_or_default());
                let _ = out.flush();
            } else {
                // Progress on stderr, so stdout carries only the answer.
                let line = match &e {
                    SessionEvent::Tool { phase, name, label, ok, .. } if phase == "end" => Some(format!(
                        "{} {label}",
                        if *ok == Some(true) {
                            "ok  "
                        } else if name == "check" {
                            "fail"
                        } else {
                            "err "
                        }
                    )),
                    SessionEvent::Check { check, source } if source == "final" => Some(format!("check {}: {}", if check.ok { "pass" } else { "FAIL" }, check.summary)),
                    SessionEvent::Swarm { event: throng_harness::events::SwarmEvent::SwarmDone { status, .. }, swarm } => Some(format!("swarm {swarm}: {status}")),
                    SessionEvent::Applied { files } => Some(format!("applied {}", files.join(", "))),
                    SessionEvent::Notice { level, text } if level != "info" => Some(format!("{level}: {text}")),
                    _ => None,
                };
                if let Some(l) = line {
                    let _ = writeln!(err, "{}throng: {l}{}", if tty { "\x1b[2m" } else { "" }, if tty { "\x1b[0m" } else { "" });
                }
            }
            if end {
                break;
            }
        }
    });
    let r = session.send(&prompt).await;
    let _ = tokio::time::timeout(std::time::Duration::from_secs(3), printer).await;
    match r {
        Ok(outcome) => {
            let code = exit_code(&outcome);
            let v = outcome.verdict.clone();
            if let Some(hint) = v.as_deref().and_then(verdict::unchecked_hint) {
                eprintln!("throng: {hint}");
            }
            let not_applied = not_applied_line(&outcome, &session.id(), a.repo.as_deref());
            if a.json {
                let mut r = json!({"type": "result", "exit_code": code, "session": session.id(), "outcome": outcome, "cost": session.ledger(), "verdict": v});
                if let Some(l) = &not_applied {
                    r["not_applied"] = json!({"files": outcome.pending, "apply": apply_hint(&session.id(), a.repo.as_deref()), "message": l});
                    eprintln!("throng: {l}");
                }
                println!("{r}");
            } else {
                println!("{}", outcome.text.trim());
                let line = match &v {
                    Some(v) => v.line(),
                    None => format!("{} · ${:.4}", if outcome.verified == Some(true) { "verified" } else { "NOT verified" }, outcome.cost_usd),
                };
                let applied = if outcome.applied.is_empty() { String::new() } else { format!(" · applied {}", outcome.applied.join(", ")) };
                let pending = not_applied.map(|l| format!(" · {l}")).unwrap_or_default();
                eprintln!("throng: {line}{applied}{pending}");
            }
            Ok(code)
        }
        Err(e) => Ok(fail(a.json, &format!("{e:#}"), verdict::EXIT_ERROR, a.model.as_ref())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use throng_harness::session::verdict::Outcome;

    #[test]
    fn exit_codes() {
        // Without a verdict, only a verified change exits 0: a no-op does not.
        let mut o = TurnOutcome::default();
        assert_eq!(exit_code(&o), 3);
        o.verified = Some(true);
        assert_eq!(exit_code(&o), 0);
        o.verified = Some(false);
        assert_eq!(exit_code(&o), 3);
        o.stopped = Some("error: boom".into());
        assert_eq!(exit_code(&o), 1);
        // The verdict decides when there is one.
        for (out, code) in [(Outcome::NoChange, 3), (Outcome::Answered, 0), (Outcome::VerifiedChange, 0), (Outcome::Error, 1)] {
            let o = TurnOutcome { verdict: Some(Box::new(Verdict::new(out))), ..Default::default() };
            assert_eq!(exit_code(&o), code, "{out:?}");
        }
        let r = error_result("no model found", 1, None);
        assert_eq!((r["type"].as_str(), r["exit_code"].as_i64(), r["verdict"]["outcome"].as_str()), (Some("result"), Some(1), Some("error")));
    }

    /// A change that is not applied says so, and names the way to apply it anyway.
    #[test]
    fn a_pending_change_says_it_was_not_applied_and_how_to_apply_it() {
        let mut o = TurnOutcome { verdict: Some(Box::new(Verdict::new(Outcome::NotVerified))), pending: vec!["README.md".into()], ..Default::default() };
        let l = not_applied_line(&o, "s1", None).unwrap();
        assert_eq!(l, "NOT applied: 1 file(s) stay pending in session s1 (README.md). To apply anyway: throng --resume s1, then type /apply");
        let l = not_applied_line(&o, "s1", Some(std::path::Path::new("repo"))).unwrap();
        assert!(l.ends_with("throng --resume s1 --repo \"repo\", then type /apply"), "{l}");
        o.verdict.as_mut().unwrap().note = Some(verdict::NOTE_ASK_PENDING.into());
        assert!(not_applied_line(&o, "s1", None).unwrap().contains(". To apply: throng --resume s1"));
        o.pending.clear();
        assert!(not_applied_line(&o, "s1", None).is_none());
    }
}
