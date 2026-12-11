//! Failing-job log excerpts: what the attempts are told and what a diagnosis shows.

use regex::Regex;
use std::sync::OnceLock;

fn ansi() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"\x1b\[[0-9;?]*[ -/]*[@-~]").unwrap())
}

fn stamp() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(\.\d+)?Z ?").unwrap())
}

fn signal() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"(?i)(^error|error\[|\berror:|##\[error\]|panicked at|assertion|failed|failures:|traceback|exception|expected|FAIL\b|✕|exit code [1-9])").unwrap())
}

/// Strip timestamps and colour codes, drop runner noise.
pub fn clean(raw: &str) -> Vec<String> {
    raw.lines().map(|l| stamp().replace(&ansi().replace_all(l, ""), "").trim_end().to_string()).filter(|l| !l.starts_with("##[group]") && !l.starts_with("##[endgroup]")).collect()
}

/// The part of a log worth reading: a window around each line that looks
/// like a failure, plus the tail, capped at `max_bytes`. Secrets the runner
/// masked stay masked; anything still token-shaped is redacted.
pub fn excerpt(raw: &str, max_bytes: usize) -> String {
    let lines = clean(raw);
    let n = lines.len();
    let mut keep = vec![false; n];
    for (i, l) in lines.iter().enumerate() {
        if signal().is_match(l) {
            for k in keep.iter_mut().take((i + 8).min(n)).skip(i.saturating_sub(3)) {
                *k = true;
            }
        }
    }
    for k in keep.iter_mut().skip(n.saturating_sub(30)) {
        *k = true;
    }
    let mut out = Vec::new();
    let mut gap = false;
    for (i, l) in lines.iter().enumerate() {
        if keep[i] {
            if gap && !out.is_empty() {
                out.push("…".to_string());
            }
            out.push(l.clone());
            gap = false;
        } else {
            gap = true;
        }
    }
    let joined = out.join("\n");
    let text = throng_harness::redact::redact(&joined);
    clip_tail(&text, max_bytes)
}

/// Keep the last `max` bytes, cut on a char boundary.
pub fn clip_tail(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut start = s.len() - max;
    while !s.is_char_boundary(start) {
        start += 1;
    }
    format!("…{}", &s[start..])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_and_keeps_failures() {
        let mut raw = String::new();
        for i in 0..200 {
            raw.push_str(&format!("2026-12-01T10:00:{:02}.123Z noise line {i}\n", i % 60));
        }
        raw.push_str("2026-12-01T10:01:00Z \x1b[31merror[E0308]: mismatched types\x1b[0m\n");
        for i in 0..100 {
            raw.push_str(&format!("2026-12-01T10:02:00Z more noise {i}\n"));
        }
        let e = excerpt(&raw, 100_000);
        assert!(e.contains("error[E0308]: mismatched types"));
        assert!(!e.contains("\x1b["));
        assert!(!e.contains("2026-12-01T"));
        assert!(!e.contains("noise line 50"));
        assert!(e.contains("more noise 99"), "tail kept");
        assert!(e.len() < raw.len() / 3);
    }

    #[test]
    fn clips_on_char_boundary() {
        let s = "é".repeat(100);
        let c = clip_tail(&s, 51);
        assert!(c.starts_with('…'));
        assert!(c.len() <= 51 + '…'.len_utf8());
    }
}
