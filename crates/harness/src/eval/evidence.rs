//! Executed evidence. throng runs every script a model writes and records the
//! real exit code and output; what a model says its script printed is never
//! evidence.

use super::python;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// Wall-clock cap of one model-written script.
pub const SCRIPT_TIMEOUT: Duration = Duration::from_secs(120);
const OUTPUT_BYTES: usize = 8000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Kind {
    Counterexample,
    Check,
    RefutationFailed,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Evidence {
    pub kind: Kind,
    pub claim: String,
    pub script: String,
    pub stdout: String,
    pub exit_code: i32,
    /// A counterexample that demonstrated, or a check that held.
    pub passed: bool,
}

/// At most `max` bytes of `s`, cut at a character boundary.
pub fn clip(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n[clipped]", &s[..end])
}

/// Long output keeps its start and its end, where the verdict is.
fn keep(output: &str) -> String {
    let s = crate::redact::redact(output).into_owned();
    if s.len() <= OUTPUT_BYTES {
        return s;
    }
    let mut from = s.len() - OUTPUT_BYTES / 2;
    while !s.is_char_boundary(from) {
        from += 1;
    }
    format!("{}\n{}", clip(&s, OUTPUT_BYTES / 2), &s[from..])
}

impl Evidence {
    pub fn last_line(&self) -> String {
        clip(self.stdout.lines().rev().map(str::trim).find(|l| !l.is_empty()).unwrap_or("(no output)"), 200)
    }

    /// One line of an "Evidence" section.
    pub fn line(&self) -> String {
        let kind = match self.kind {
            Kind::Counterexample => "counterexample",
            Kind::Check => "check",
            Kind::RefutationFailed => "refutation-failed",
        };
        format!("- [{kind}] {} | exit {} | last line: {}", clip(&self.claim.replace('\n', " "), 300), self.exit_code, self.last_line())
    }
}

/// A refuter's script: it refutes only if it exited 0 in time and printed a
/// line starting `REFUTED:`.
pub async fn refutation(claim: &str, script: &str) -> Result<Evidence> {
    let (r, _) = python::run_isolated(script, SCRIPT_TIMEOUT).await?;
    let reason = r.stdout.lines().map(str::trim).find(|l| l.starts_with("REFUTED:"));
    let passed = !r.timed_out && r.exit_code == 0 && reason.is_some();
    let claim = match reason {
        Some(reason) if passed => format!("{claim}: {}", clip(reason, 300)),
        _ => claim.to_string(),
    };
    let kind = if passed { Kind::Counterexample } else { Kind::RefutationFailed };
    Ok(Evidence { kind, claim, script: script.to_string(), stdout: keep(&r.stdout), exit_code: r.exit_code, passed })
}

/// A claim's check: it holds iff it exits 0 in time. Also returns what it
/// wrote to stderr.
pub async fn check(claim: &str, script: &str) -> Result<(Evidence, String)> {
    let (r, stderr) = python::run_isolated(script, SCRIPT_TIMEOUT).await?;
    let passed = !r.timed_out && r.exit_code == 0;
    let e = Evidence { kind: Kind::Check, claim: claim.to_string(), script: script.to_string(), stdout: keep(&r.stdout), exit_code: r.exit_code, passed };
    Ok((e, keep(&stderr)))
}

/// A fenced block, with the prose between it and the previous block.
pub struct Block {
    pub before: String,
    pub lang: String,
    pub body: String,
}

/// The closed ``` blocks of `text`; a block's indentation is removed.
pub fn blocks(text: &str) -> Vec<Block> {
    let mut out = Vec::new();
    let mut before = String::new();
    let mut open: Option<(usize, String, String)> = None;
    for line in text.lines() {
        let t = line.trim_start();
        match &mut open {
            None => match t.strip_prefix("```") {
                Some(lang) => open = Some((line.len() - t.len(), lang.trim().to_ascii_lowercase(), String::new())),
                None => {
                    before.push_str(line);
                    before.push('\n');
                }
            },
            Some((indent, lang, body)) => {
                if t.trim_end() == "```" {
                    out.push(Block { before: std::mem::take(&mut before), lang: std::mem::take(lang), body: std::mem::take(body) });
                    open = None;
                } else {
                    let cut = line.len() - t.len();
                    body.push_str(&line[cut.min(*indent)..]);
                    body.push('\n');
                }
            }
        }
    }
    out
}

pub fn is_python(lang: &str) -> bool {
    matches!(lang, "" | "python" | "py" | "python3")
}
