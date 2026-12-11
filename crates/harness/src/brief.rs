//! The shared localization brief: one explorer agent reads the goal and the
//! repo once and hands every worker a validated pointer to where the work is,
//! so workers stop re-exploring the same code.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use throng_engine::tree::WorkspaceState;

/// Rough ceiling for the rendered brief (~800 tokens at 4 chars per token).
pub const MAX_CHARS: usize = 3200;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct BriefFile {
    pub path: String,
    #[serde(default)]
    pub why: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct BriefSymbol {
    pub path: String,
    pub name: String,
    #[serde(default)]
    pub line: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Brief {
    #[serde(default)]
    pub files: Vec<BriefFile>,
    #[serde(default)]
    pub symbols: Vec<BriefSymbol>,
    #[serde(default)]
    pub root_cause: String,
    #[serde(default)]
    pub plan: String,
    #[serde(default)]
    pub tests_to_run: Vec<String>,
}

impl Brief {
    pub fn is_empty(&self) -> bool {
        self.files.is_empty() && self.symbols.is_empty() && self.root_cause.trim().is_empty() && self.plan.trim().is_empty()
    }

    /// Parse the explorer's final text: the outermost JSON object in it.
    pub fn parse(text: &str) -> Option<Brief> {
        let (a, b) = (text.find('{')?, text.rfind('}')?);
        if b <= a {
            return None;
        }
        let v: serde_json::Value = serde_json::from_str(&text[a..=b]).ok()?;
        let obj = v.as_object()?;
        let s = |k: &str| obj.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string();
        let files = obj
            .get("files")
            .and_then(|x| x.as_array())
            .map(|a| a.iter().filter_map(|f| Some(BriefFile { path: f.get("path")?.as_str()?.to_string(), why: f.get("why").and_then(|w| w.as_str()).unwrap_or("").to_string() })).collect())
            .unwrap_or_default();
        let symbols = obj
            .get("symbols")
            .and_then(|x| x.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|f| {
                        Some(BriefSymbol { path: f.get("path")?.as_str()?.to_string(), name: f.get("name")?.as_str()?.to_string(), line: f.get("line").and_then(|l| l.as_u64()).unwrap_or(0) as usize })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let tests_to_run = obj.get("tests_to_run").and_then(|x| x.as_array()).map(|a| a.iter().filter_map(|t| t.as_str().map(String::from)).collect()).unwrap_or_default();
        Some(Brief { files, symbols, root_cause: s("root_cause"), plan: s("plan"), tests_to_run })
    }

    /// Drop entries that point at nothing: missing paths, lines outside the
    /// file. Returns the number of entries dropped.
    pub fn validate(&mut self, state: &WorkspaceState) -> usize {
        let norm = |p: &str| p.trim().trim_start_matches("./").replace('\\', "/");
        let lines = |p: &str| -> Option<usize> {
            if !state.exists(p) {
                return None;
            }
            Some(state.read(p).map(|b| String::from_utf8_lossy(&b).lines().count()).unwrap_or(0))
        };
        let before = self.files.len() + self.symbols.len();
        for f in &mut self.files {
            f.path = norm(&f.path);
        }
        for s in &mut self.symbols {
            s.path = norm(&s.path);
        }
        self.files.retain(|f| !f.path.is_empty() && lines(&f.path).is_some());
        self.symbols.retain(|s| !s.name.is_empty() && matches!(lines(&s.path), Some(n) if s.line >= 1 && s.line <= n));
        before - (self.files.len() + self.symbols.len())
    }

    /// The text workers receive, capped at about 800 tokens.
    pub fn render(&self) -> String {
        let mut t = String::from("Localization brief (written once by an explorer agent for all workers; start from it, read only what you need, and say so in your summary if it is wrong):\n");
        if !self.files.is_empty() {
            t.push_str("Files:\n");
            for f in &self.files {
                t.push_str(&format!("- {}: {}\n", f.path, f.why));
            }
        }
        if !self.symbols.is_empty() {
            t.push_str("Symbols:\n");
            for s in &self.symbols {
                t.push_str(&format!("- {} in {}:{}\n", s.name, s.path, s.line));
            }
        }
        if !self.root_cause.trim().is_empty() {
            t.push_str(&format!("Root cause: {}\n", self.root_cause.trim()));
        }
        if !self.plan.trim().is_empty() {
            t.push_str(&format!("Plan: {}\n", self.plan.trim()));
        }
        if !self.tests_to_run.is_empty() {
            t.push_str(&format!("Tests to run: {}\n", self.tests_to_run.join(", ")));
        }
        if t.len() > MAX_CHARS {
            let mut cut = MAX_CHARS;
            while !t.is_char_boundary(cut) {
                cut -= 1;
            }
            t.truncate(cut);
            t.push_str("\n[brief truncated]\n");
        }
        t
    }
}

/// Does the goal already name files of the repository (so there is nothing to localize)?
pub fn goal_names_files(goal: &str, state: &WorkspaceState) -> bool {
    state.files().iter().any(|(p, _)| {
        p.contains('/') && goal.contains(p.as_str())
            || p.rsplit('/').next().map(|n| n.contains('.') && n.len() > 3 && goal.split(|c: char| c.is_whitespace() || "`'\",;:()".contains(c)).any(|w| w == p || w == n)).unwrap_or(false)
    })
}

fn cache_path(dir: &Path, state: &WorkspaceState, goal: &str) -> PathBuf {
    let key = format!("{}\n{}", throng_engine::tree::hex(&state.id()), goal);
    dir.join("briefs").join(format!("{}.json", &blake3::hash(key.as_bytes()).to_hex()[..32]))
}

pub fn cache_load(dir: &Path, state: &WorkspaceState, goal: &str) -> Option<Brief> {
    serde_json::from_slice(&std::fs::read(cache_path(dir, state, goal)).ok()?).ok()
}

pub fn cache_store(dir: &Path, state: &WorkspaceState, goal: &str, b: &Brief) {
    let p = cache_path(dir, state, goal);
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let _ = std::fs::write(p, serde_json::to_vec(b).unwrap_or_default());
}
