//! Session persistence: one append-only JSON-lines file per session in
//! `<data dir>/sessions/<id>.jsonl`. Replaying the lines rebuilds the
//! conversation, todos, cost, mode, models and unapplied edits.

use super::cost::Ledger;
use super::Todo;
use crate::llm::Message;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum Entry {
    Meta {
        id: String,
        repo: String,
        created_ms: u64,
        model: String,
        mode: String,
    },
    Msg {
        m: Message,
    },
    /// Older messages were replaced by a digest; the last `kept` stay.
    Compact {
        kept: usize,
        digest: String,
    },
    Todo {
        items: Vec<Todo>,
    },
    Cost {
        ledger: Ledger,
    },
    Mode {
        mode: String,
    },
    Model {
        role: String,
        spec: String,
    },
    Budget {
        usd: Option<f64>,
    },
    /// The unapplied edits at the end of a turn (path -> text, or null if deleted).
    Pending {
        files: BTreeMap<String, Option<String>>,
    },
    /// The conversation was cut back to its first `to` messages.
    Rewind {
        to: usize,
    },
    Clear,
    Title {
        title: String,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SessionMeta {
    pub id: String,
    pub repo: String,
    pub created_ms: u64,
    pub modified_ms: u64,
    pub title: String,
    pub messages: usize,
    pub model: String,
}

/// Everything a replay recovers.
#[derive(Default)]
pub struct Replay {
    pub meta: Option<(String, String, u64, String, String)>,
    pub messages: Vec<Message>,
    pub todos: Vec<Todo>,
    pub ledger: Ledger,
    pub mode: Option<String>,
    pub models: BTreeMap<String, String>,
    pub budget: Option<Option<f64>>,
    pub pending: BTreeMap<String, Option<String>>,
    pub title: String,
}

pub fn sessions_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("sessions")
}

pub struct Store {
    pub path: PathBuf,
}

impl Store {
    pub fn new(data_dir: &Path, id: &str) -> Store {
        Store { path: sessions_dir(data_dir).join(format!("{id}.jsonl")) }
    }

    pub fn append(&self, e: &Entry) {
        if let Some(d) = self.path.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&self.path) {
            // Unapplied edits are the user's file contents; everything else is redacted.
            let line = match (e, serde_json::to_value(e)) {
                (Entry::Pending { .. }, _) | (_, Err(_)) => serde_json::to_string(e).unwrap_or_default(),
                (_, Ok(mut v)) => {
                    crate::redact::redact_json(&mut v);
                    v.to_string()
                }
            };
            let _ = writeln!(f, "{line}");
        }
    }

    pub fn replay(&self) -> anyhow::Result<Replay> {
        let text = std::fs::read_to_string(&self.path)?;
        let mut r = Replay::default();
        for line in text.lines() {
            let Ok(e) = serde_json::from_str::<Entry>(line) else { continue };
            match e {
                Entry::Meta { id, repo, created_ms, model, mode } => r.meta = Some((id, repo, created_ms, model, mode)),
                Entry::Msg { m } => r.messages.push(m),
                Entry::Compact { kept, digest } => {
                    let n = r.messages.len();
                    let tail: Vec<Message> = r.messages.split_off(n.saturating_sub(kept));
                    r.messages = super::compact::with_digest(&digest, tail);
                }
                Entry::Todo { items } => r.todos = items,
                Entry::Cost { ledger } => r.ledger = ledger,
                Entry::Mode { mode } => r.mode = Some(mode),
                Entry::Model { role, spec } => {
                    r.models.insert(role, spec);
                }
                Entry::Budget { usd } => r.budget = Some(usd),
                Entry::Pending { files } => r.pending = files,
                Entry::Rewind { to } => r.messages.truncate(to),
                Entry::Clear => {
                    r.messages.clear();
                    r.todos.clear();
                }
                Entry::Title { title } => r.title = title,
            }
        }
        Ok(r)
    }
}

/// Sessions on `repo` (or all when None), newest first.
pub fn list(data_dir: &Path, repo: Option<&Path>) -> Vec<SessionMeta> {
    let want = repo.map(canonical);
    let Ok(rd) = std::fs::read_dir(sessions_dir(data_dir)) else { return vec![] };
    let mut out = Vec::new();
    for e in rd.flatten() {
        let p = e.path();
        if p.extension().and_then(|x| x.to_str()) != Some("jsonl") {
            continue;
        }
        let modified_ms = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_millis() as u64).unwrap_or(0);
        let st = Store { path: p.clone() };
        let Ok(r) = st.replay() else { continue };
        let Some((id, repo_s, created_ms, model, _)) = r.meta.clone() else { continue };
        if let Some(w) = &want {
            if &repo_s != w {
                continue;
            }
        }
        let title = if r.title.is_empty() {
            r.messages.iter().find(|m| m.role == crate::llm::Role::User).map(|m| m.content.lines().next().unwrap_or("").chars().take(80).collect()).unwrap_or_default()
        } else {
            r.title.clone()
        };
        out.push(SessionMeta { id, repo: repo_s, created_ms, modified_ms, title, messages: r.messages.len(), model });
    }
    out.sort_by(|a, b| b.modified_ms.cmp(&a.modified_ms));
    out
}

pub fn canonical(p: &Path) -> String {
    let c = p.canonicalize().map(|c| throng_engine::tree::strip_verbatim(&c)).unwrap_or_else(|_| p.to_path_buf());
    c.to_string_lossy().replace('\\', "/").to_lowercase()
}
