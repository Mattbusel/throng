//! Delegation: the Converger never edits the world itself. It hands bounded
//! experiments to agents, which modify observable reality in a fork of the
//! workspace. The default delegate is a conventional throng agent
//! (`throng run --agents 1 --apply` on the fork), so Converger and agents
//! share one execution substrate and the model stays interchangeable.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

#[derive(Clone, Debug, Default)]
pub struct Report {
    pub ok: bool,
    pub summary: String,
    pub tokens: u64,
    pub usd: f64,
    pub seconds: f64,
}

pub trait Delegate: Send + Sync {
    fn execute(&self, ws: &Path, instruction: &str) -> Report;
}

/// Runs a throng agent (or swarm) as a subprocess on the fork.
pub struct ThrongAgent {
    pub exe: PathBuf,
    pub provider: String,
    pub model: String,
    pub agents: usize,
    pub max_steps: Option<usize>,
    pub timeout: Duration,
    pub extra: Vec<String>,
}

impl ThrongAgent {
    pub fn args(&self, ws: &Path, instruction: &str) -> Vec<String> {
        let mut a: Vec<String> = vec!["run".into(), "--repo".into(), ws.display().to_string(), "--goal".into(), instruction.into(), "--agents".into(), self.agents.to_string(), "--provider".into(), self.provider.clone(), "--model".into(), self.model.clone(), "--apply".into()];
        if let Some(s) = self.max_steps {
            a.extend(["--max-steps".into(), s.to_string()]);
        }
        a.extend(self.extra.iter().cloned());
        a
    }
}

impl Delegate for ThrongAgent {
    fn execute(&self, ws: &Path, instruction: &str) -> Report {
        let t0 = Instant::now();
        let mut c = Command::new(&self.exe);
        c.args(self.args(ws, instruction)).current_dir(ws);
        let (ok, out) = super::world::run_timed(c, self.timeout);
        let (tokens, usd) = parse_spend(&out);
        let verified = ok == Some(true) && out.lines().any(|l| l.starts_with("status") && l.contains("verified") && !l.contains("unverified"));
        let mut summary = summarize(&out);
        // An experiment's partial work is the Converger's to judge, not the
        // agent gate's: when throng did not apply it, apply its patch here.
        if !verified {
            let re = regex::Regex::new(r"(?m)^patch\s+(.+?)\s*$").unwrap();
            if let Some(p) = re.captures(&out).map(|c| PathBuf::from(c[1].trim())) {
                if let Ok(text) = std::fs::read(&p) {
                    let files = apply_patch(ws, &String::from_utf8_lossy(&text));
                    summary.push_str(&format!("\n[unverified by the agent gate; its edits to {} applied for measurement]", if files.is_empty() { "no files".to_string() } else { files.join(", ") }));
                }
            }
        }
        Report { ok: verified, summary, tokens, usd, seconds: t0.elapsed().as_secs_f64() }
    }
}

/// Tokens and dollars from a `throng run` transcript (best effort: the last
/// "tokens" and "$" figures it prints).
pub fn parse_spend(out: &str) -> (u64, f64) {
    // The run's closing summary: `tokens     610854  cost $0.0106`.
    let fin = regex::Regex::new(r"(?m)^tokens\s+(\d+)\s+cost \$([\d.]+)").unwrap();
    if let Some(c) = fin.captures_iter(out).last() {
        return (c[1].parse().unwrap_or(0), c[2].parse().unwrap_or(0.0));
    }
    let tok = regex::Regex::new(r"(?i)([\d,]+)\s*tokens").unwrap();
    let usd = regex::Regex::new(r"\$\s*([\d]+\.[\d]+)").unwrap();
    let t = tok.captures_iter(out).filter_map(|c| c[1].replace(',', "").parse::<u64>().ok()).last().unwrap_or(0);
    let d = usd.captures_iter(out).filter_map(|c| c[1].parse::<f64>().ok()).last().unwrap_or(0.0);
    (t, d)
}

fn summarize(out: &str) -> String {
    let keep: Vec<&str> = out.lines().filter(|l| {
        let l = l.to_lowercase();
        l.contains("verified") || l.contains("summary") || l.contains("done") || l.contains("fail") || l.contains("applied") || l.contains("error")
    }).collect();
    let s = if keep.is_empty() { super::world::tail(out, 600) } else { keep.iter().rev().take(12).rev().cloned().collect::<Vec<_>>().join("\n") };
    super::reasoner::cap(&s, 1200)
}

/// A scripted delegate for tests: applies a closure to the fork.
pub struct Scripted<F: Fn(&Path, &str) -> bool + Send + Sync>(pub F);

impl<F: Fn(&Path, &str) -> bool + Send + Sync> Delegate for Scripted<F> {
    fn execute(&self, ws: &Path, instruction: &str) -> Report {
        let ok = (self.0)(ws, instruction);
        Report { ok, summary: format!("scripted: {instruction}"), tokens: 100, usd: 0.0, seconds: 0.0 }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn spend_parses_last_figures() {
        assert_eq!(super::parse_spend("used 1,200 tokens ($0.0100)\nfinal: 3,400 tokens, $0.0250"), (3400, 0.025));
        assert_eq!(super::parse_spend("wave 1: 231270 tokens, $0.0030\ntokens     610854  cost $0.0106\n"), (610854, 0.0106));
    }
}

/// Apply a unified diff (as `throng run` writes `result.patch`) to `root`.
/// Sections for caches, bytecode or non-text files are skipped. Each hunk is
/// placed at its stated line when the old text matches there, else at the
/// nearest place it matches. Returns the files written.
pub fn apply_patch(root: &Path, patch: &str) -> Vec<String> {
    let mut written = vec![];
    let lines: Vec<&str> = patch.split('\n').collect();
    let mut i = 0;
    while i < lines.len() {
        if !(lines[i].starts_with("--- ") && i + 1 < lines.len() && lines[i + 1].starts_with("+++ ")) {
            i += 1;
            continue;
        }
        let path = lines[i + 1][4..].trim().trim_start_matches("b/").to_string();
        let old_path = lines[i][4..].trim();
        i += 2;
        let mut hunks: Vec<(usize, Vec<String>, Vec<String>)> = vec![];
        while i < lines.len() && !(lines[i].starts_with("--- ") && i + 1 < lines.len() && lines[i + 1].starts_with("+++ ")) {
            if let Some(h) = lines[i].strip_prefix("@@ -") {
                let start: usize = h.split(|c| c == ',' || c == ' ').next().and_then(|x| x.parse().ok()).unwrap_or(1);
                let (mut old, mut new) = (vec![], vec![]);
                i += 1;
                while i < lines.len() && !lines[i].starts_with("@@ ") && !(lines[i].starts_with("--- ") && i + 1 < lines.len() && lines[i + 1].starts_with("+++ ")) {
                    let l = lines[i];
                    if let Some(x) = l.strip_prefix(' ') {
                        old.push(x.to_string());
                        new.push(x.to_string());
                    } else if let Some(x) = l.strip_prefix('-') {
                        old.push(x.to_string());
                    } else if let Some(x) = l.strip_prefix('+') {
                        new.push(x.to_string());
                    } else if l.is_empty() && i + 1 < lines.len() {
                        old.push(String::new());
                        new.push(String::new());
                    }
                    i += 1;
                }
                hunks.push((start, old, new));
            } else {
                i += 1;
            }
        }
        let skip = path.contains("__pycache__") || path.ends_with(".pyc") || path.contains(".pytest_cache") || path == "/dev/null";
        if skip {
            continue;
        }
        let file = root.join(&path);
        let deleted = (old_path != "/dev/null" && hunks.iter().all(|(_, _, n)| n.is_empty()) && !hunks.is_empty() && !file.exists());
        if deleted {
            continue;
        }
        let text = std::fs::read_to_string(&file).unwrap_or_default();
        let had_nl = text.ends_with('\n');
        let mut cur: Vec<String> = if text.is_empty() { vec![] } else { text.trim_end_matches('\n').split('\n').map(|s| s.trim_end_matches('\r').to_string()).collect() };
        let mut offset: isize = 0;
        let mut ok = true;
        for (start, old, new) in &hunks {
            let want = ((*start as isize - 1) + offset).max(0) as usize;
            let at = if old.is_empty() {
                Some(want.min(cur.len()))
            } else {
                let fits = |p: usize| p + old.len() <= cur.len() && cur[p..p + old.len()] == old[..];
                if fits(want) {
                    Some(want)
                } else {
                    (0..=cur.len().saturating_sub(old.len())).filter(|p| fits(*p)).min_by_key(|p| (*p as isize - want as isize).abs())
                }
            };
            match at {
                Some(p) => {
                    cur.splice(p..p + old.len(), new.iter().cloned());
                    offset += new.len() as isize - old.len() as isize;
                }
                None => {
                    ok = false;
                    break;
                }
            }
        }
        if !ok {
            continue;
        }
        if let Some(p) = file.parent() {
            let _ = std::fs::create_dir_all(p);
        }
        let mut out = cur.join("\n");
        if had_nl || text.is_empty() {
            out.push('\n');
        }
        if std::fs::write(&file, out).is_ok() {
            written.push(path);
        }
    }
    written
}

#[cfg(test)]
mod patch_tests {
    #[test]
    fn applies_edits_and_new_files_and_skips_bytecode() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("m.py"), "a = 1\nb = 2\nc = 3\n").unwrap();
        let patch = "--- a/pkg/__pycache__/m.cpython-312.pyc\n+++ b/pkg/__pycache__/m.cpython-312.pyc\n@@ -0,0 +1,1 @@\n+junk\n--- a/m.py\n+++ b/m.py\n@@ -1,3 +1,3 @@\n a = 1\n-b = 2\n+b = 20\n c = 3\n--- a/new.py\n+++ b/new.py\n@@ -0,0 +1,2 @@\n+x = 1\n+y = 2\n";
        let w = super::apply_patch(d.path(), patch);
        assert_eq!(w, vec!["m.py".to_string(), "new.py".to_string()]);
        assert_eq!(std::fs::read_to_string(d.path().join("m.py")).unwrap(), "a = 1\nb = 20\nc = 3\n");
        assert_eq!(std::fs::read_to_string(d.path().join("new.py")).unwrap(), "x = 1\ny = 2\n");
        assert!(!d.path().join("pkg").exists());
    }
}
