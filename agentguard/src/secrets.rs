//! Secret detectors, placeholder filtering, entropy and redaction.
//!
//! Detectors are deliberately high-signal: provider-specific prefixes plus a
//! generic `key = "value"` detector gated on Shannon entropy.

use regex::Regex;
use sha2::{Digest, Sha256};
use std::sync::LazyLock;

/// One secret found in a line of text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SecretMatch {
    /// Human-readable kind, e.g. "Anthropic API key".
    pub kind: &'static str,
    /// The raw matched secret value. Never print this; use [`redact`].
    pub value: String,
    /// Byte offsets of `value` within the line.
    pub start: usize,
    pub end: usize,
}

struct Detector {
    kind: &'static str,
    re: Regex,
    /// Capture group holding the secret value (0 = whole match).
    group: usize,
    /// Minimum Shannon entropy (bits/char) of the value.
    min_entropy: f64,
}

fn det(kind: &'static str, re: &str, group: usize, min_entropy: f64) -> Detector {
    Detector {
        kind,
        re: Regex::new(re).expect("valid detector regex"),
        group,
        min_entropy,
    }
}

/// Kind label used for AWS access key ids (used for pairing).
pub const AWS_KEY_ID: &str = "AWS access key ID";
/// Kind label used for AWS secret access keys (used for pairing).
pub const AWS_SECRET: &str = "AWS secret access key";

static DETECTORS: LazyLock<Vec<Detector>> = LazyLock::new(|| {
    vec![
        det(
            "Anthropic API key",
            r"sk-ant-[A-Za-z0-9][A-Za-z0-9_\-]{30,}",
            0,
            3.0,
        ),
        det(
            "OpenAI API key",
            r"sk-(?:proj|svcacct|admin)-[A-Za-z0-9_\-]{20,}",
            0,
            3.0,
        ),
        det(
            "OpenAI API key",
            r"\bsk-[A-Za-z0-9]{20}T3BlbkFJ[A-Za-z0-9]{20}\b|\bsk-[A-Za-z0-9]{48}\b",
            0,
            3.0,
        ),
        det(
            "GitHub token",
            r"\b(?:ghp|gho|ghu|ghs|ghr)_[A-Za-z0-9]{36,}\b",
            0,
            3.0,
        ),
        det(
            "GitHub fine-grained token",
            r"\bgithub_pat_[A-Za-z0-9_]{50,}\b",
            0,
            3.0,
        ),
        det(AWS_KEY_ID, r"\b(?:AKIA|ASIA)[A-Z0-9]{16}\b", 0, 2.5),
        det(
            AWS_SECRET,
            r#"(?i)aws[_\-.\s]?(?:secret[_\-.\s]?(?:access[_\-.\s]?)?key)["'\s]*[:=]\s*["']?([A-Za-z0-9/+]{40})(?:["'\s,;]|$)"#,
            1,
            3.5,
        ),
        det(
            "Slack token",
            r"\bxox[abprs]-[A-Za-z0-9]{6,}-[A-Za-z0-9\-]{6,}",
            0,
            3.0,
        ),
        det(
            "Stripe live key",
            r"\b(?:sk|rk)_live_[A-Za-z0-9]{20,}\b",
            0,
            3.0,
        ),
        det("Google API key", r"\bAIza[0-9A-Za-z_\-]{35}\b", 0, 3.0),
        det(
            "credential",
            r#"(?i)["']?[a-z0-9_.\-]*(?:api[_\-]?key|apikey|access[_\-]?key|auth[_\-]?token|token|secret|password|passwd)["']?\s*[:=]\s*["']([^"'\s]{16,})["']"#,
            1,
            3.5,
        ),
    ]
});

/// Shannon entropy of `s` in bits per character.
pub fn shannon_entropy(s: &str) -> f64 {
    let n = s.chars().count();
    if n == 0 {
        return 0.0;
    }
    let mut counts = std::collections::HashMap::new();
    for c in s.chars() {
        *counts.entry(c).or_insert(0usize) += 1;
    }
    counts
        .values()
        .map(|&c| {
            let p = c as f64 / n as f64;
            -p * p.log2()
        })
        .sum()
}

/// True for values that are obviously not real secrets: variable/env
/// references, template markers and common filler words.
pub fn is_placeholder(value: &str) -> bool {
    let v = value.trim().trim_matches(|c| c == '"' || c == '\'');
    if v.is_empty() {
        return true;
    }
    let lower = v.to_ascii_lowercase();
    if v.starts_with('$') || v.contains("${") || v.contains("{{") || v.contains("$(") {
        return true;
    }
    if (v.starts_with('<') && v.ends_with('>')) || (v.starts_with('%') && v.ends_with('%')) {
        return true;
    }
    const WORDS: &[&str] = &[
        "xxx",
        "***",
        "...",
        "changeme",
        "change_me",
        "change-me",
        "your-",
        "your_",
        "yourkey",
        "yourtoken",
        "example",
        "placeholder",
        "redacted",
        "replace",
        "insert",
        "dummy",
        "env:",
        "env.",
        "process.env",
        "os.environ",
        "secrets.",
        "op://",
        "vault:",
    ];
    if WORDS.iter().any(|w| lower.contains(w)) {
        return true;
    }
    // A run of a single repeated character ("aaaa...", "0000...").
    let first = v.chars().next().unwrap();
    if v.chars().all(|c| c == first) {
        return true;
    }
    false
}

/// Find all secrets in one line. Overlapping matches are resolved in favour
/// of the more specific (earlier) detector.
pub fn scan_line(line: &str) -> Vec<SecretMatch> {
    let mut out: Vec<SecretMatch> = Vec::new();
    for d in DETECTORS.iter() {
        for caps in d.re.captures_iter(line) {
            let Some(m) = caps.get(d.group) else { continue };
            let value = m.as_str();
            if is_placeholder(value) {
                continue;
            }
            if d.kind == "credential" && (value.contains("://") || value.starts_with('/')) {
                continue;
            }
            if shannon_entropy(value) < d.min_entropy {
                continue;
            }
            let (s, e) = (m.start(), m.end());
            if out.iter().any(|o| s < o.end && o.start < e) {
                continue;
            }
            out.push(SecretMatch {
                kind: d.kind,
                value: value.to_string(),
                start: s,
                end: e,
            });
        }
    }
    out.sort_by_key(|m| m.start);
    out
}

/// Scan a whole text; returns `(line_number, match)` pairs.
pub fn scan_text(text: &str) -> Vec<(usize, SecretMatch)> {
    text.lines()
        .enumerate()
        .flat_map(|(i, l)| scan_line(l).into_iter().map(move |m| (i + 1, m)))
        .collect()
}

/// Redact a secret: keep the first 4 characters and append an ellipsis.
pub fn redact(secret: &str) -> String {
    let keep: String = secret.chars().take(4).collect();
    format!("{keep}…")
}

/// Redact every detected secret in a line.
pub fn redact_line(line: &str) -> String {
    let matches = scan_line(line);
    if matches.is_empty() {
        return line.to_string();
    }
    let mut out = String::with_capacity(line.len());
    let mut last = 0;
    for m in matches {
        out.push_str(&line[last..m.start]);
        out.push_str(&redact(&m.value));
        last = m.end;
    }
    out.push_str(&line[last..]);
    out
}

/// Stable hash of a raw secret, for de-duplication without retaining it.
pub fn hash_secret(s: &str) -> String {
    let d = Sha256::digest(s.as_bytes());
    d.iter().take(12).map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Build clearly fake but detector-matching values at runtime, so this
    /// source file never contains a contiguous secret-looking literal.
    pub fn fake(prefix: &str) -> String {
        format!(
            "{}{}",
            prefix, "FAKEfake0123456789abcdefGHIJKLmnopqrSTUVwxyz"
        )
    }

    #[test]
    fn detects_provider_tokens() {
        let cases = [
            (fake(concat!("sk-", "ant-api03-")), "Anthropic API key"),
            (fake(concat!("sk-", "proj-")), "OpenAI API key"),
            (fake(concat!("gh", "p_")), "GitHub token"),
            (fake(concat!("xox", "b-1234567-")), "Slack token"),
            (fake(concat!("sk_", "live_")), "Stripe live key"),
        ];
        for (tok, kind) in cases {
            let line = format!("  \"value\": \"{tok}\"");
            let m = scan_line(&line);
            assert_eq!(m.len(), 1, "{kind}: {m:?}");
            assert_eq!(m[0].kind, kind);
            assert_eq!(m[0].value, tok);
        }
        let g = format!(
            "{}{}",
            concat!("AI", "za"),
            "FAKEfake0123456789abcdefGHIJKLmnopq"
        );
        assert_eq!(scan_line(&g)[0].kind, "Google API key");
        let aws = format!("{}{}", concat!("AK", "IA"), "Z7FAKE3EXAMQ2KEY");
        assert_eq!(scan_line(&aws)[0].kind, AWS_KEY_ID);
    }

    #[test]
    fn generic_needs_entropy() {
        let hi = format!("\"api_key\": \"{}\"", "q8Zr2LmX4vT9pWc7Kd3N");
        assert_eq!(scan_line(&hi).len(), 1);
        let lo = "\"api_key\": \"aaaaaaaaaaaaaaaaaaaaaaaa\"";
        assert!(scan_line(lo).is_empty());
        let url = "\"token_url\": \"https://example.org/oauth/token/abc\"";
        assert!(scan_line(url).is_empty());
    }

    #[test]
    fn placeholders_ignored() {
        for v in [
            "${ANTHROPIC_API_KEY}",
            "$TOKEN",
            "<your-token>",
            "xxxxxxxxxxxxxxxxxxxx",
            "changeme-changeme-changeme",
            "your-api-key-goes-here-1234",
            "${env:GITHUB_TOKEN}",
        ] {
            assert!(is_placeholder(v), "{v}");
            let line = format!("\"api_key\": \"{v}\"");
            assert!(scan_line(&line).is_empty(), "{v}");
        }
        let low = format!("{}{}", concat!("gh", "p_"), "A".repeat(36));
        assert!(scan_line(&low).is_empty());
    }

    #[test]
    fn redaction() {
        let tok = fake(concat!("sk-", "ant-api03-"));
        let line = format!("key: {tok} end");
        let r = redact_line(&line);
        assert!(!r.contains(&tok));
        assert!(r.contains("sk-a…"));
        assert!(r.ends_with(" end"));
        assert_eq!(redact("abcdefgh"), "abcd…");
    }

    #[test]
    fn entropy() {
        assert_eq!(shannon_entropy("aaaa"), 0.0);
        assert!((shannon_entropy("ab") - 1.0).abs() < 1e-9);
    }
}
