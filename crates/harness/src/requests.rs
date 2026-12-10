//! Tool requests: agents recommend open-source tools they would like to use,
//! and the user decides what to install. The swarm never installs anything
//! itself; it only notices (by looking at PATH) when a requested tool has
//! become available and tells later agents about it.

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RequestStatus {
    Open,
    Installed,
    Dismissed,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ToolRequest {
    pub id: String,
    pub name: String,
    /// Suggested install command, as the agent wrote it (shown, never run).
    pub install: String,
    /// Why agents want it, one line per distinct reason.
    pub reasons: Vec<String>,
    /// Agents that asked for it.
    pub asked_by: Vec<String>,
    pub first_ms: u64,
    pub last_ms: u64,
    pub status: RequestStatus,
}

pub struct ToolRequests {
    path: PathBuf,
    list: Mutex<Vec<ToolRequest>>,
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// The command name to look for on PATH ("ripgrep" is installed as "rg").
fn binary_name(name: &str) -> String {
    let n = name.trim().to_lowercase();
    match n.as_str() {
        "ripgrep" => "rg".into(),
        "fd-find" => "fd".into(),
        "bat-cat" => "bat".into(),
        "github-cli" | "github cli" => "gh".into(),
        "nodejs" | "node.js" => "node".into(),
        "python3" => "python".into(),
        _ => n.split_whitespace().next().unwrap_or("").to_string(),
    }
}

/// Is a program with this name on PATH?
pub fn on_path(name: &str) -> bool {
    let bin = binary_name(name);
    if bin.is_empty() || bin.contains(['/', '\\']) {
        return false;
    }
    let exts: Vec<String> = if cfg!(windows) {
        std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into()).split(';').map(|e| e.to_lowercase()).collect()
    } else {
        vec![String::new()]
    };
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path).any(|d| exts.iter().any(|e| d.join(format!("{bin}{e}")).is_file()) || d.join(&bin).is_file())
}

impl ToolRequests {
    pub fn open(data_dir: &Path) -> Arc<ToolRequests> {
        let path = data_dir.join("tool_requests.json");
        let list = std::fs::read_to_string(&path).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        Arc::new(ToolRequests { path, list: Mutex::new(list) })
    }

    fn reload(&self) {
        if let Some(v) = std::fs::read_to_string(&self.path).ok().and_then(|t| serde_json::from_str::<Vec<ToolRequest>>(&t).ok()) {
            *self.list.lock() = v;
        }
    }

    fn save(&self, list: &[ToolRequest]) {
        let tmp = self.path.with_extension(format!("{}.tmp", std::process::id()));
        if std::fs::write(&tmp, serde_json::to_string_pretty(list).unwrap_or_default()).is_ok() {
            let _ = std::fs::rename(&tmp, &self.path);
        }
    }

    /// Record an agent's request. The same tool asked for again adds a vote
    /// and a reason instead of a new entry. Returns the request.
    pub fn request(&self, agent: &str, name: &str, why: &str, install: &str) -> ToolRequest {
        self.reload();
        let mut list = self.list.lock();
        let key = name.trim().to_lowercase();
        let why: String = why.trim().chars().take(240).collect();
        let now = now_ms();
        let idx = match list.iter().position(|r| r.name.to_lowercase() == key) {
            Some(i) => i,
            None => {
                let id = format!("T{}", list.len() + 1);
                list.push(ToolRequest {
                    id,
                    name: name.trim().chars().take(60).collect(),
                    install: install.trim().chars().take(200).collect(),
                    reasons: vec![],
                    asked_by: vec![],
                    first_ms: now,
                    last_ms: now,
                    status: RequestStatus::Open,
                });
                list.len() - 1
            }
        };
        let r = &mut list[idx];
        if !why.is_empty() && !r.reasons.contains(&why) && r.reasons.len() < 12 {
            r.reasons.push(why);
        }
        if !r.asked_by.iter().any(|a| a == agent) {
            r.asked_by.push(agent.to_string());
        }
        if r.install.is_empty() && !install.trim().is_empty() {
            r.install = install.trim().chars().take(200).collect();
        }
        r.last_ms = now;
        if r.status == RequestStatus::Open && on_path(&r.name) {
            r.status = RequestStatus::Installed;
        }
        let out = r.clone();
        self.save(&list);
        out
    }

    /// Everything, newest first, with open requests marked installed if the
    /// tool has appeared on PATH since.
    pub fn list(&self) -> Vec<ToolRequest> {
        self.reload();
        let mut list = self.list.lock();
        let mut changed = false;
        for r in list.iter_mut() {
            if r.status == RequestStatus::Open && on_path(&r.name) {
                r.status = RequestStatus::Installed;
                changed = true;
            }
        }
        if changed {
            self.save(&list);
        }
        let mut v = list.clone();
        v.sort_by(|a, b| (a.status != RequestStatus::Open).cmp(&(b.status != RequestStatus::Open)).then(b.asked_by.len().cmp(&a.asked_by.len())).then(b.last_ms.cmp(&a.last_ms)));
        v
    }

    pub fn set_status(&self, id_or_name: &str, status: RequestStatus) -> bool {
        self.reload();
        let mut list = self.list.lock();
        let key = id_or_name.trim().to_lowercase();
        let Some(r) = list.iter_mut().find(|r| r.id.to_lowercase() == key || r.name.to_lowercase() == key) else { return false };
        r.status = status;
        self.save(&list);
        true
    }

    /// A short note for agents: what the user has installed on request, and
    /// what is still pending (so they do not ask again or wait on it).
    pub fn brief(&self) -> String {
        let list = self.list();
        let installed: Vec<String> = list.iter().filter(|r| r.status == RequestStatus::Installed).map(|r| r.name.clone()).take(20).collect();
        let open: Vec<String> = list.iter().filter(|r| r.status == RequestStatus::Open).map(|r| r.name.clone()).take(20).collect();
        let mut s = String::new();
        if !installed.is_empty() {
            s.push_str(&format!("Tools the user installed at the swarm's request (available on PATH): {}.\n", installed.join(", ")));
        }
        if !open.is_empty() {
            s.push_str(&format!("Already requested, not installed yet (do not wait for them): {}.\n", open.join(", ")));
        }
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_merge_votes_and_detect_path() {
        let d = tempfile::tempdir().unwrap();
        let r = ToolRequests::open(d.path());
        r.request("w-1", "hyperfine", "benchmark the parser", "cargo install hyperfine");
        let t = r.request("w-2", "Hyperfine", "compare two implementations", "");
        assert_eq!(t.asked_by.len(), 2);
        assert_eq!(t.reasons.len(), 2);
        assert_eq!(t.install, "cargo install hyperfine");
        assert_eq!(r.list().len(), 1);
        // A tool that is certainly on PATH is marked installed right away.
        let shell = if cfg!(windows) { "cmd" } else { "sh" };
        assert_eq!(r.request("w-3", shell, "run scripts", "").status, RequestStatus::Installed);
        assert!(r.set_status("hyperfine", RequestStatus::Dismissed));
        let again = ToolRequests::open(d.path());
        assert_eq!(again.list().iter().find(|x| x.name == "hyperfine").unwrap().status, RequestStatus::Dismissed);
        assert!(again.brief().contains(shell));
    }
}
