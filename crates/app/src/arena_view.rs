//! What the UI's Arena view shows: a repository's arena results, read from
//! the arena's files (metrics, archive, retained branches). Read-only and
//! in every build; running the arena needs the `arena` feature.

use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use throng_engine::tree::{hash_bytes, hex, strip_verbatim};

/// The arena dir of `repo` under `data_dir` (same rule as throng_arena::arena_dir).
pub fn arena_dir(data_dir: &Path, repo: &Path) -> PathBuf {
    let canon = std::fs::canonicalize(repo).unwrap_or_else(|_| repo.to_path_buf());
    let canon = strip_verbatim(&canon);
    let id = hex(&hash_bytes(canon.to_string_lossy().to_lowercase().as_bytes()))[..12].to_string();
    data_dir.join("arena").join(id)
}

fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let mut c = std::process::Command::new("git");
    c.args(args).current_dir(dir).env("GIT_TERMINAL_PROMPT", "0");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000);
    }
    let o = c.output().ok()?;
    o.status.success().then(|| String::from_utf8_lossy(&o.stdout).to_string())
}

pub fn view(data_dir: &Path, repo: &Path) -> Value {
    let dir = arena_dir(data_dir, repo);
    let generations: Vec<Value> = std::fs::read_to_string(dir.join("metrics.jsonl")).map(|t| t.lines().filter_map(|l| serde_json::from_str(l).ok()).collect()).unwrap_or_default();
    let mut latest: std::collections::BTreeMap<String, Value> = std::collections::BTreeMap::new();
    if let Ok(t) = std::fs::read_to_string(dir.join("archive").join("verdicts.jsonl")) {
        for l in t.lines() {
            if let Ok(v) = serde_json::from_str::<Value>(l) {
                if let Some(id) = v.get("id").and_then(|x| x.as_str()) {
                    latest.insert(id.to_string(), v);
                }
            }
        }
    }
    let mut scenarios: Vec<Value> = std::fs::read_dir(dir.join("archive").join("scenarios"))
        .map(|rd| {
            rd.flatten()
                .filter_map(|e| std::fs::read_to_string(e.path()).ok())
                .filter_map(|t| serde_json::from_str::<Value>(&t).ok())
                .map(|e| {
                    let id = e.get("id").and_then(|x| x.as_str()).unwrap_or("").to_string();
                    json!({
                        "id": id,
                        "found_generation": e.get("found_generation"),
                        "broke": e.get("broke"),
                        "undelivered": e.get("undelivered"),
                        "scenario": e.get("scenario"),
                        "latest": latest.get(&id),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    scenarios.sort_by_key(|s| (s["found_generation"].as_u64().unwrap_or(0), s["id"].as_str().unwrap_or("").to_string()));
    let copy = dir.join("repo");
    let mut accepted = Vec::new();
    if copy.join(".git").exists() {
        let branches = git(&copy, &["for-each-ref", "--format=%(refname:short)", "refs/heads/arena/"]).unwrap_or_default();
        let mut gens: Vec<&str> = branches.lines().filter(|b| b.starts_with("arena/gen-")).collect();
        gens.sort_by_key(|b| b.trim_start_matches("arena/gen-").parse::<u32>().unwrap_or(0));
        for b in gens {
            let log = git(&copy, &["log", "--format=%H%x1f%s%x1f%b%x1e", &format!("arena/base..{b}")]).unwrap_or_default();
            for rec in log.split('\u{1e}').map(str::trim).filter(|r| !r.is_empty()) {
                let f: Vec<&str> = rec.split('\u{1f}').collect();
                accepted.push(json!({ "branch": b, "commit": f.first().unwrap_or(&""), "subject": f.get(1).unwrap_or(&""), "body": f.get(2).unwrap_or(&"").trim() }));
            }
        }
    }
    let state: Value = std::fs::read_to_string(dir.join("state.json")).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
    json!({ "dir": dir.display().to_string(), "exists": dir.is_dir(), "generations": generations, "scenarios": scenarios, "accepted": accepted, "state": state })
}
