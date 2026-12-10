//! The conversational session over the bridge (`throng serve`) and the
//! desktop app: the same `Session` the terminal drives.
//!
//! Commands (POST `/api/<cmd>` with a JSON body; Tauri `api` invoke):
//!
//! | cmd | body | returns |
//! | --- | --- | --- |
//! | `session.open` | `{repo, mode?, model?, resume?, budget?}` | `{id, status}` |
//! | `session.list` | `{repo?}` | sessions, newest first |
//! | `session.send` | `{id, text}` | `{started: true}`; the turn streams as events |
//! | `session.interrupt` | `{id}` | `true` |
//! | `session.answer` | `{id, answer_id, text}` | `true` if something waited (permission: `y`, `a`, `n`) |
//! | `session.state` | `{id}` | messages, todos, mode, status, pending files, cost, routing |
//! | `session.mode` | `{id, mode}` | status |
//! | `session.model` | `{id, role?, model}` | routing |
//! | `session.budget` | `{id, usd}` | status |
//! | `session.diff` | `{id}` | `{diff}` (unapplied edits) |
//! | `session.files` | `{id, query?, limit?}` | workspace paths for @file completion |
//! | `session.apply`, `session.undo`, `session.discard` | `{id}` | `{files}` |
//! | `session.verify` | `{id, profile?}` | check |
//! | `session.swarm` | `{id, goal, pattern?, agents?, items?}` | `{started: true}` |
//! | `session.compact` | `{id, focus?}` | `{before, after}` |
//! | `session.clear`, `session.close` | `{id}` | `true` |
//! | `session.rewind` | `{id, index}` | `{text}` |
//!
//! Events arrive on the WebSocket as `{"t": "session", "session": id, "event": {...}}`
//! where `event.type` is one of session.started, session.turn, session.message
//! (phase delta|final), session.tool (phase start|end), session.diff,
//! session.check, session.todo, session.cost, session.permission,
//! session.question, session.status, session.swarm (a SwarmEvent of a swarm
//! the lead started), session.applied, session.notice.

use crate::core::Core;
use anyhow::{anyhow, Result};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Arc;
use throng_harness::session::config::ModelSpec;
use throng_harness::session::{Mode, Session, SessionOptions};

fn s(args: &Value, k: &str) -> Option<String> {
    args.get(k).and_then(|v| v.as_str()).map(String::from)
}

fn get(core: &Core, args: &Value) -> Result<Session> {
    let id = s(args, "id").ok_or_else(|| anyhow!("id required"))?;
    core.sessions.lock().get(&id).cloned().ok_or_else(|| anyhow!("no open session {id} (session.open first)"))
}

fn attach(core: &Arc<Core>, session: &Session) {
    let mut rx = session.subscribe();
    let id = session.id().to_string();
    let c = core.clone();
    tokio::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(e) => c.broadcast(json!({"t": "session", "session": id, "event": e}).to_string()),
                Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                    c.broadcast(json!({"t": "session", "session": id, "event": {"type": "session.notice", "level": "warn", "text": format!("UI skipped {n} events")}}).to_string())
                }
                Err(_) => break,
            }
        }
    });
}

fn state(session: &Session) -> Value {
    let msgs: Vec<Value> = session
        .messages()
        .iter()
        .map(|m| {
            let text = if m.role == throng_harness::llm::Role::Assistant { throng_harness::session::visible_text(&m.content) } else { m.content.chars().take(20_000).collect() };
            json!({"role": m.role, "text": text, "tools": m.tool_calls.iter().map(|c| json!({"id": c.id, "name": c.name, "label": throng_harness::session::tools::label(&c.name, &c.args)})).collect::<Vec<_>>(), "tool_call_id": m.tool_call_id})
        })
        .collect();
    json!({
        "id": session.id(),
        "repo": session.repo(),
        "messages": msgs,
        "todos": session.todos(),
        "mode": session.mode(),
        "status": session.status(),
        "pending": session.pending(),
        "cost": session.ledger(),
        "routing": session.routing(),
        "turns": session.turns(),
    })
}

pub async fn call(core: &Arc<Core>, cmd: &str, args: Value) -> Result<Value> {
    match cmd {
        "session.open" => {
            let repo = PathBuf::from(s(&args, "repo").ok_or_else(|| anyhow!("repo required"))?);
            let mut o = SessionOptions::new(repo, core.engine.config().data_dir.clone());
            o.mode = s(&args, "mode").and_then(|m| Mode::parse(&m));
            o.model = s(&args, "model").and_then(|m| ModelSpec::parse(&m));
            o.resume = s(&args, "resume");
            o.budget_usd = args.get("budget").and_then(|v| v.as_f64());
            o.interactive = true;
            let session = Session::open(o, core.engine.clone(), core.sched.clone()).await?;
            attach(core, &session);
            let id = session.id().to_string();
            let st = session.status();
            core.sessions.lock().insert(id.clone(), session);
            Ok(json!({"id": id, "status": st}))
        }
        "session.list" => {
            let repo = s(&args, "repo").map(PathBuf::from);
            Ok(serde_json::to_value(Session::list(&core.engine.config().data_dir, repo.as_deref()))?)
        }
        "session.send" => {
            let session = get(core, &args)?;
            let text = s(&args, "text").filter(|t| !t.trim().is_empty()).ok_or_else(|| anyhow!("text required"))?;
            if session.is_running() {
                return Err(anyhow!("a turn is running; interrupt it or wait"));
            }
            tokio::spawn(async move {
                let _ = session.send(&text).await;
            });
            Ok(json!({"started": true}))
        }
        "session.interrupt" => {
            get(core, &args)?.interrupt();
            Ok(json!(true))
        }
        "session.answer" => {
            let session = get(core, &args)?;
            let aid = s(&args, "answer_id").ok_or_else(|| anyhow!("answer_id required"))?;
            Ok(json!(session.answer(&aid, &s(&args, "text").unwrap_or_default())))
        }
        "session.state" => Ok(state(&get(core, &args)?)),
        "session.mode" => {
            let session = get(core, &args)?;
            let m = s(&args, "mode").and_then(|m| Mode::parse(&m)).ok_or_else(|| anyhow!("mode must be ask, verified or plan"))?;
            session.set_mode(m);
            Ok(serde_json::to_value(session.status())?)
        }
        "session.model" => {
            let session = get(core, &args)?;
            let m = s(&args, "model").and_then(|m| ModelSpec::parse(&m)).ok_or_else(|| anyhow!("model required, as provider/model"))?;
            let role = s(&args, "role").unwrap_or_else(|| "lead".into());
            session.set_model(&role, m);
            Ok(json!(session.routing()))
        }
        "session.budget" => {
            let session = get(core, &args)?;
            session.set_budget(args.get("usd").and_then(|v| v.as_f64()));
            Ok(serde_json::to_value(session.status())?)
        }
        "session.files" => {
            // Paths for @file completion: basename matches first, then path matches.
            let session = get(core, &args)?;
            let q = s(&args, "query").unwrap_or_default().to_lowercase();
            let limit = args.get("limit").and_then(|v| v.as_u64()).unwrap_or(50).clamp(1, 500) as usize;
            let mut hits: Vec<(u8, String)> = session
                .workspace()
                .files()
                .into_iter()
                .filter_map(|(p, _)| {
                    let low = p.to_lowercase();
                    let base = low.rsplit('/').next().unwrap_or(low.as_str()).to_string();
                    let rank = if q.is_empty() || base.starts_with(&q) {
                        0
                    } else if base.contains(&q) {
                        1
                    } else if low.contains(&q) {
                        2
                    } else {
                        return None;
                    };
                    Some((rank, p))
                })
                .collect();
            hits.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.len().cmp(&b.1.len())).then(a.1.cmp(&b.1)));
            Ok(json!(hits.into_iter().take(limit).map(|(_, p)| p).collect::<Vec<_>>()))
        }
        "session.diff" => Ok(json!({"diff": get(core, &args)?.pending_diff()})),
        "session.apply" => Ok(json!({"files": get(core, &args)?.apply().await?})),
        "session.undo" => Ok(json!({"files": get(core, &args)?.undo().await?})),
        "session.discard" => Ok(json!({"files": get(core, &args)?.discard()})),
        "session.verify" => {
            let session = get(core, &args)?;
            let p = s(&args, "profile");
            Ok(serde_json::to_value(session.verify(p.as_deref()).await?)?)
        }
        "session.swarm" => {
            let session = get(core, &args)?;
            let goal = s(&args, "goal").ok_or_else(|| anyhow!("goal required"))?;
            let pattern = s(&args, "pattern").unwrap_or_else(|| "fanout".into());
            let agents = args.get("agents").and_then(|v| v.as_u64()).map(|n| n as usize);
            let items: Vec<String> = args.get("items").and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default();
            tokio::spawn(async move {
                let _ = session.run_swarm(&goal, &pattern, agents, items).await;
            });
            Ok(json!({"started": true}))
        }
        "session.compact" => {
            let session = get(core, &args)?;
            let f = s(&args, "focus");
            let (b, a) = session.compact(f.as_deref()).await?;
            Ok(json!({"before": b, "after": a}))
        }
        "session.clear" => {
            get(core, &args)?.clear();
            Ok(json!(true))
        }
        "session.rewind" => {
            let session = get(core, &args)?;
            let i = args.get("index").and_then(|v| v.as_u64()).ok_or_else(|| anyhow!("index required"))? as usize;
            Ok(json!({"text": session.rewind(i)?}))
        }
        "session.close" => {
            let id = s(&args, "id").ok_or_else(|| anyhow!("id required"))?;
            if let Some(sess) = core.sessions.lock().remove(&id) {
                sess.interrupt();
            }
            Ok(json!(true))
        }
        other => Err(anyhow!("unknown session command '{other}'")),
    }
}
