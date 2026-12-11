//! The evaluator contract. The candidate is a file set; the evaluator
//! command runs in the candidate's workspace through the engine (sandboxed,
//! with a timeout, on its job queue) and prints one JSON object on its last
//! stdout line: `{"score": f64, "valid": bool, "metrics": {..}, "feedback": ".."}`.
//! Results are cached by content: (candidate files, evaluator command and files).

use super::archive::{content_hash, Files};
use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use throng_engine::tree::WorkspaceState;
use throng_engine::{Engine, Project};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct EvalResult {
    pub score: f64,
    pub valid: bool,
    #[serde(default)]
    pub metrics: BTreeMap<String, f64>,
    #[serde(default)]
    pub feedback: String,
}

impl EvalResult {
    pub fn invalid(feedback: impl Into<String>) -> EvalResult {
        EvalResult { score: 0.0, valid: false, metrics: BTreeMap::new(), feedback: feedback.into() }
    }
}

fn tail(s: &str, n: usize) -> String {
    let t = s.trim();
    let chars: Vec<char> = t.chars().collect();
    if chars.len() <= n {
        t.to_string()
    } else {
        format!("...{}", chars[chars.len() - n..].iter().collect::<String>())
    }
}

/// Turn a finished evaluator command into a result. Invalid or unparseable
/// output makes an invalid candidate whose feedback is the output's tail.
pub fn parse_output(output: &str, exit_code: i32, timed_out: bool) -> EvalResult {
    if timed_out {
        return EvalResult::invalid(format!("evaluator timed out\n{}", tail(output, 400)));
    }
    if exit_code != 0 {
        return EvalResult::invalid(format!("evaluator exited with code {exit_code}\n{}", tail(output, 600)));
    }
    let Some(last) = output.lines().rev().map(str::trim).find(|l| !l.is_empty()) else {
        return EvalResult::invalid("evaluator printed nothing");
    };
    let v: serde_json::Value = match serde_json::from_str(last) {
        Ok(v) => v,
        Err(e) => return EvalResult::invalid(format!("last output line is not JSON ({e}):\n{}", tail(output, 600))),
    };
    let Some(obj) = v.as_object() else { return EvalResult::invalid(format!("last output line is not a JSON object:\n{}", tail(last, 300))) };
    let Some(score) = obj.get("score").and_then(|s| s.as_f64()).filter(|s| s.is_finite()) else {
        return EvalResult::invalid(format!("evaluator JSON has no finite numeric \"score\":\n{}", tail(last, 300)));
    };
    let valid = obj.get("valid").and_then(|v| v.as_bool()).unwrap_or(true);
    let metrics = obj.get("metrics").and_then(|m| m.as_object()).map(|m| m.iter().filter_map(|(k, v)| v.as_f64().filter(|x| x.is_finite()).map(|x| (k.clone(), x))).collect()).unwrap_or_default();
    let feedback = obj.get("feedback").and_then(|f| f.as_str()).unwrap_or("").to_string();
    EvalResult { score, valid, metrics, feedback }
}

pub struct Evaluator {
    engine: Engine,
    project: Arc<Project>,
    pub command: String,
    pub timeout: Duration,
    support_hash: String,
    cache_dir: PathBuf,
    pub cache_hits: AtomicU64,
    pub runs: AtomicU64,
}

fn rel_of(repo: &Path, p: &str) -> String {
    let path = Path::new(p);
    let rel = if path.is_absolute() {
        let canon = |x: &Path| x.canonicalize().map(|c| throng_engine::tree::strip_verbatim(&c)).unwrap_or_else(|_| x.to_path_buf());
        canon(path).strip_prefix(canon(repo)).map(|r| r.to_path_buf()).unwrap_or_else(|_| PathBuf::from(path.file_name().unwrap_or_default()))
    } else {
        path.to_path_buf()
    };
    rel.to_string_lossy().replace('\\', "/").trim_start_matches("./").to_string()
}

/// Files of the repo an evaluator command names (so they travel with it).
pub fn files_named_in(repo: &Path, command: &str, exclude: &[String]) -> Vec<String> {
    let mut v = Vec::new();
    for tok in command.split_whitespace() {
        let t = tok.trim_matches(|c| c == '"' || c == '\'');
        if t.is_empty() || t.starts_with('-') {
            continue;
        }
        let p = repo.join(t);
        if p.is_file() {
            let r = rel_of(repo, t);
            if !exclude.contains(&r) && !v.contains(&r) {
                v.push(r);
            }
        }
    }
    v
}

impl Evaluator {
    /// Snapshot the seeds and the evaluator's files into `<run>/ws` and open it
    /// as an engine project. `support` are extra files the evaluator needs.
    pub fn open(engine: &Engine, repo: &Path, run_dir: &Path, cache_dir: &Path, command: &str, seeds: &[String], support: &[String], timeout: Duration) -> Result<(Evaluator, Files)> {
        let ws = run_dir.join("ws");
        std::fs::create_dir_all(&ws)?;
        std::fs::create_dir_all(cache_dir)?;
        let seed_rels: Vec<String> = seeds.iter().map(|s| rel_of(repo, s)).collect();
        let mut files = Files::new();
        for (s, rel) in seeds.iter().zip(&seed_rels) {
            let src = if Path::new(s).is_absolute() { PathBuf::from(s) } else { repo.join(s) };
            let text = std::fs::read_to_string(&src).with_context(|| format!("seed {}", src.display()))?;
            files.insert(rel.clone(), text.replace("\r\n", "\n"));
        }
        let mut sup: Vec<String> = support.iter().map(|s| rel_of(repo, s)).collect();
        for f in files_named_in(repo, command, &seed_rels) {
            if !sup.contains(&f) {
                sup.push(f);
            }
        }
        sup.retain(|s| !seed_rels.contains(s));
        sup.sort();
        let mut h = blake3::Hasher::new();
        h.update(command.as_bytes());
        for rel in &sup {
            let bytes = std::fs::read(repo.join(rel)).with_context(|| format!("evaluator file {rel}"))?;
            let dest = ws.join(rel);
            if let Some(p) = dest.parent() {
                std::fs::create_dir_all(p)?;
            }
            std::fs::write(&dest, &bytes)?;
            h.update(rel.as_bytes());
            h.update(&[0]);
            h.update(&bytes);
            h.update(&[1]);
        }
        for (rel, text) in &files {
            let dest = ws.join(rel);
            if let Some(p) = dest.parent() {
                std::fs::create_dir_all(p)?;
            }
            std::fs::write(&dest, text)?;
        }
        let project = engine.open_project(&ws, "evolve")?;
        let ev = Evaluator {
            engine: engine.clone(),
            project,
            command: command.to_string(),
            timeout,
            support_hash: h.finalize().to_hex().to_string(),
            cache_dir: cache_dir.to_path_buf(),
            cache_hits: AtomicU64::new(0),
            runs: AtomicU64::new(0),
        };
        Ok((ev, files))
    }

    /// Cache key: candidate files plus evaluator command and files.
    pub fn cache_key(&self, files: &Files) -> String {
        let mut h = blake3::Hasher::new();
        h.update(content_hash(files).as_bytes());
        h.update(self.support_hash.as_bytes());
        h.finalize().to_hex().to_string()
    }

    fn cache_path(&self, key: &str) -> PathBuf {
        self.cache_dir.join(format!("{key}.json"))
    }

    pub fn cached(&self, files: &Files) -> Option<EvalResult> {
        let t = std::fs::read_to_string(self.cache_path(&self.cache_key(files))).ok()?;
        serde_json::from_str(&t).ok()
    }

    /// Evaluate a candidate: from the cache when its content was scored
    /// before, otherwise by running the evaluator through the engine.
    /// Returns the result and whether it came from the cache.
    pub async fn evaluate(&self, files: &Files, agent: &str) -> Result<(EvalResult, bool)> {
        let key = self.cache_key(files);
        if let Some(r) = self.cached(files) {
            self.cache_hits.fetch_add(1, Ordering::Relaxed);
            return Ok((r, true));
        }
        let mut st = WorkspaceState::new(self.project.base.clone());
        for (rel, text) in files {
            st = st.with_file(rel, text.clone().into_bytes());
        }
        self.runs.fetch_add(1, Ordering::Relaxed);
        let out = self.engine.run_command(&self.project, &st, agent, vec![self.command.clone()], self.timeout, false).await.map_err(|e| anyhow!("evaluator job failed: {e:#}"))?;
        let r = parse_output(&out.output, out.exit_code, out.timed_out);
        // A timeout can be load, not the candidate: do not remember it.
        if !out.timed_out {
            let tmp = self.cache_path(&format!("{key}.tmp{}", self.runs.load(Ordering::Relaxed)));
            if std::fs::write(&tmp, serde_json::to_string(&r)?).is_ok() {
                let _ = std::fs::rename(&tmp, self.cache_path(&key));
            }
        }
        Ok((r, false))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_last_line_json() {
        let r = parse_output("noise\n{\"score\": 2.5, \"metrics\": {\"a\": 1}, \"feedback\": \"ok\"}\n", 0, false);
        assert!(r.valid);
        assert_eq!(r.score, 2.5);
        assert_eq!(r.metrics["a"], 1.0);
        assert_eq!(r.feedback, "ok");
    }

    #[test]
    fn invalid_cases() {
        assert!(!parse_output("hello", 0, false).valid);
        assert!(!parse_output("{\"score\": 1}", 1, false).valid);
        assert!(!parse_output("{\"valid\": true}", 0, false).valid);
        assert!(!parse_output("{\"score\": 1, \"valid\": false}", 0, false).valid);
        let r = parse_output("Traceback...\nValueError: boom", 0, false);
        assert!(r.feedback.contains("boom"));
        assert!(!parse_output("", 0, true).valid);
    }
}
