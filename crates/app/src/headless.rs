//! `throng -p "goal"`: one turn of the lead, no terminal UI. Prints the final
//! answer (or, with `--json`, every session event as a JSON line and a final
//! `result` line). Exit codes: 0 verified (or nothing to verify), 3 not
//! verified, 1 error. This is what `throng ci` and the GitHub Action build on.

use crate::core::Core;
use serde_json::json;
use std::io::{IsTerminal, Read, Write};
use std::path::PathBuf;
use throng_harness::session::config::ModelSpec;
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
}

/// Exit code for an outcome: 0 verified or nothing to verify, 3 not verified, 1 error.
pub fn exit_code(o: &TurnOutcome) -> i32 {
    if o.stopped.as_deref().map(|s| s.starts_with("error")).unwrap_or(false) {
        return 1;
    }
    match o.verified {
        Some(false) => 3,
        Some(true) => 0,
        None if o.stopped.is_some() && !o.pending.is_empty() => 3,
        None => 0,
    }
}

pub async fn run(data_dir: Option<PathBuf>, a: PrintArgs) -> anyhow::Result<i32> {
    let mut prompt = a.prompt.clone();
    if prompt == "-" || (prompt.is_empty() && !std::io::stdin().is_terminal()) {
        let mut s = String::new();
        std::io::stdin().read_to_string(&mut s)?;
        prompt = s;
    }
    if prompt.trim().is_empty() {
        anyhow::bail!("-p needs a prompt (or - to read it from stdin)");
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
    let session = match Session::open(o, core.engine.clone(), core.sched.clone()).await {
        Ok(s) => s,
        Err(e) => {
            if a.json {
                println!("{}", json!({"type": "result", "exit_code": 1, "error": format!("{e:#}")}));
            }
            return Err(e);
        }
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
            if a.json {
                println!("{}", json!({"type": "result", "exit_code": code, "session": session.id(), "outcome": outcome, "cost": session.ledger()}));
            } else {
                println!("{}", outcome.text.trim());
                let verdict = match outcome.verified {
                    Some(true) => outcome.verify_note.clone().filter(|n| n.starts_with("verified")).unwrap_or_else(|| "verified".to_string()),
                    Some(false) => match &outcome.verify_note {
                        Some(n) => format!("NOT verified ({n})"),
                        None => "NOT verified".to_string(),
                    },
                    None => "no changes".to_string(),
                };
                let applied = if outcome.applied.is_empty() { String::new() } else { format!(" · applied {}", outcome.applied.join(", ")) };
                let pending = if outcome.pending.is_empty() {
                    String::new()
                } else {
                    format!(" · {} file(s) not applied (session {}; throng --resume {} to continue)", outcome.pending.len(), session.id(), session.id())
                };
                eprintln!("throng: {verdict}{applied}{pending} · ${:.4}{}", outcome.cost_usd, outcome.stopped.as_ref().map(|s| format!(" · stopped: {s}")).unwrap_or_default());
            }
            Ok(code)
        }
        Err(e) => {
            if a.json {
                println!("{}", json!({"type": "result", "exit_code": 1, "error": format!("{e:#}")}));
            }
            Err(e)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_codes() {
        let mut o = TurnOutcome::default();
        assert_eq!(exit_code(&o), 0);
        o.verified = Some(true);
        assert_eq!(exit_code(&o), 0);
        o.verified = Some(false);
        assert_eq!(exit_code(&o), 3);
        o.stopped = Some("error: boom".into());
        assert_eq!(exit_code(&o), 1);
        let o = TurnOutcome { stopped: Some("budget".into()), pending: vec!["a".into()], ..Default::default() };
        assert_eq!(exit_code(&o), 3);
    }
}
