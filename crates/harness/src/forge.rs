//! Forge registry: tools throng's swarms have built.
//!
//! A forged tool is a standalone Rust command-line program in
//! `<home>/<name>`, built by a target swarm until its acceptance tests pass,
//! then installed as `<home>/bin/<name>`. This module is the shared record of
//! them, read by agents (so later swarms can use what earlier ones built) and
//! by the app (to forge and list). The home is THRONG_TOOLS_HOME, or
//! `~/throng-tools`.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ForgedTool {
    pub name: String,
    pub description: String,
    /// How to call it, e.g. `csvq <file> <column>`.
    pub usage: String,
    /// "building", "ready" or "failed".
    pub status: String,
    /// The installed binary, once ready.
    #[serde(default)]
    pub bin: Option<String>,
    /// Acceptance tests passing / total at the last build.
    #[serde(default)]
    pub tests_passed: u64,
    #[serde(default)]
    pub tests_total: u64,
    /// The throng run that built it (its record is in the tool's git history).
    #[serde(default)]
    pub run: Option<String>,
    #[serde(default)]
    pub detail: String,
    pub created_ms: u64,
    pub updated_ms: u64,
}

pub fn home() -> PathBuf {
    std::env::var_os("THRONG_TOOLS_HOME").map(PathBuf::from).unwrap_or_else(|| {
        let h = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
        h.join("throng-tools")
    })
}

pub fn bin_dir() -> PathBuf {
    home().join("bin")
}

fn registry_path() -> PathBuf {
    home().join("registry.json")
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// Every forged tool, newest first.
pub fn list() -> Vec<ForgedTool> {
    let mut v: Vec<ForgedTool> = std::fs::read_to_string(registry_path()).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    v.sort_by(|a, b| b.updated_ms.cmp(&a.updated_ms));
    v
}

/// Tools that are built and installed.
pub fn ready() -> Vec<ForgedTool> {
    list().into_iter().filter(|t| t.status == "ready" && t.bin.as_ref().is_some_and(|b| std::path::Path::new(b).is_file())).collect()
}

/// Insert or replace a tool's record.
pub fn upsert(t: ForgedTool) -> std::io::Result<()> {
    let mut v = list();
    v.retain(|x| x.name != t.name);
    v.push(t);
    std::fs::create_dir_all(home())?;
    let tmp = registry_path().with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(&v).unwrap_or_default())?;
    std::fs::rename(tmp, registry_path())
}

/// A tool name that is safe as a crate, binary and directory name.
pub fn valid_name(n: &str) -> bool {
    (2..=40).contains(&n.len()) && n.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-') && n.starts_with(|c: char| c.is_ascii_lowercase())
}

/// A short briefing on the ready tools, for agents.
pub fn brief() -> String {
    let tools = ready();
    if tools.is_empty() {
        return String::new();
    }
    let mut s = String::from("Tools built by earlier throng swarms are installed and on your PATH (each passed its acceptance tests):\n");
    for t in tools {
        s.push_str(&format!("- `{}`: {} Usage: `{}`\n", t.name, t.description, t.usage));
    }
    s
}
