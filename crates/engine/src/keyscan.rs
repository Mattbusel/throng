//! Built-in `secrets` gate profile: scans only the lines a change ADDS for
//! key-shaped strings and high-entropy literals assigned to secret-looking
//! names. No external tool needed. A line containing `throng: allow-secret`
//! is exempt (test fixtures).
//!
//! `SHAPES` is shared with the harness's output redaction.

use crate::tree::WorkspaceState;
use regex::Regex;
use std::sync::LazyLock;

/// Key shapes with a label (the harness redactor masks these too).
pub const SHAPES: &[(&str, &str)] = &[
    ("private-key", r"-----BEGIN [A-Z ]*PRIVATE KEY-----[\s\S]*?(?:-----END [A-Z ]*PRIVATE KEY-----|\z)"),
    ("anthropic-key", r"sk-ant-[A-Za-z0-9_\-]{8,}"),
    ("openai-key", r"sk-(?:proj-)?[A-Za-z0-9_\-]{20,}"),
    ("github-token", r"gh[pos]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,}"),
    ("aws-key", r"\bAKIA[0-9A-Z]{16}\b"),
    ("google-key", r"AIza[0-9A-Za-z_\-]{35}"),
    ("stripe-key", r"\b(?:sk|rk)_(?:live|test)_[0-9A-Za-z]{10,}"),
    ("slack-token", r"xox[abp]-[A-Za-z0-9\-]{10,}"),
];

pub const ALLOW_MARKER: &str = "throng: allow-secret";

static SHAPE_RES: LazyLock<Vec<(&'static str, Regex)>> = LazyLock::new(|| SHAPES.iter().map(|(n, p)| (*n, Regex::new(p).expect("shape regex"))).collect());

static ASSIGN_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)["']?([A-Za-z0-9_.\-]*(?:key|token|secret|passw(?:or)?d|passwd|credential)[A-Za-z0-9_.\-]*)["']?\s*(?::\s*[A-Za-z0-9_&<>']+\s*)?[:=]+\s*(?:&\s*)?"([^"\s]{16,})"|["']?([A-Za-z0-9_.\-]*(?:key|token|secret|passw(?:or)?d|passwd|credential)[A-Za-z0-9_.\-]*)["']?\s*[:=]+\s*'([^'\s]{16,})'"#).expect("assign regex")
});

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Finding {
    pub file: String,
    pub line: usize,
    pub kind: String,
}

impl std::fmt::Display for Finding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:{}: {}", self.file, self.line, self.kind)
    }
}

/// Shannon entropy in bits per character.
pub fn entropy(s: &str) -> f64 {
    let mut counts = std::collections::HashMap::new();
    let mut n = 0f64;
    for c in s.chars() {
        *counts.entry(c).or_insert(0f64) += 1.0;
        n += 1.0;
    }
    if n == 0.0 {
        return 0.0;
    }
    counts.values().map(|c| -(c / n) * (c / n).log2()).sum()
}

fn looks_random(v: &str) -> bool {
    let l = v.to_ascii_lowercase();
    if l.starts_with("${")
        || l.starts_with("$(")
        || l.starts_with("{{")
        || l.starts_with("[redacted")
        || l.contains("example")
        || l.contains("placeholder")
        || l.contains("changeme")
        || l.contains("xxxx")
    {
        return false;
    }
    v.len() >= 20 && v.chars().any(|c| c.is_ascii_digit()) && v.chars().any(|c| c.is_ascii_alphabetic()) && !v.contains("::") && !v.contains('/')
}

/// What kind of secret, if any, one line holds.
pub fn scan_line(line: &str) -> Option<String> {
    if line.len() < 8 || line.contains(ALLOW_MARKER) {
        return None;
    }
    for (name, re) in SHAPE_RES.iter() {
        if re.is_match(line) {
            return Some(format!("{name} (key-shaped string)"));
        }
    }
    for c in ASSIGN_RE.captures_iter(line) {
        let (name, val) = match (c.get(1), c.get(2), c.get(3), c.get(4)) {
            (Some(n), Some(v), _, _) => (n.as_str(), v.as_str()),
            (_, _, Some(n), Some(v)) => (n.as_str(), v.as_str()),
            _ => continue,
        };
        if looks_random(val) && entropy(val) >= 3.5 {
            return Some(format!("high-entropy string assigned to `{name}`"));
        }
    }
    None
}

/// Scan the lines `state` adds over `base`.
pub fn scan_added(base: &WorkspaceState, state: &WorkspaceState) -> Vec<Finding> {
    let mut out = Vec::new();
    for rel in state.changed() {
        let Ok(new) = state.read(&rel) else { continue };
        if new.len() > 2_000_000 {
            continue;
        }
        let Ok(new) = String::from_utf8(new) else { continue };
        let old = base.read(&rel).ok().and_then(|b| String::from_utf8(b).ok()).unwrap_or_default();
        let diff = similar::TextDiff::from_lines(&old, &new);
        for ch in diff.iter_all_changes() {
            if ch.tag() != similar::ChangeTag::Insert {
                continue;
            }
            if let Some(kind) = scan_line(ch.value()) {
                out.push(Finding { file: rel.clone(), line: ch.new_index().map(|i| i + 1).unwrap_or(0), kind });
            }
        }
    }
    out
}
