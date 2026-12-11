//! The [`Finding`] type shared by every rule and reporter.

use serde::Serialize;
use sha2::{Digest, Sha256};
use std::fmt;

/// Finding severity. Ordered so that `Note < Warning < Error`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Note,
    Warning,
    Error,
}

impl Severity {
    pub fn as_str(self) -> &'static str {
        match self {
            Severity::Note => "note",
            Severity::Warning => "warning",
            Severity::Error => "error",
        }
    }
}

impl fmt::Display for Severity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One reported problem.
#[derive(Clone, Debug, Serialize)]
pub struct Finding {
    pub rule_id: &'static str,
    pub severity: Severity,
    pub message: String,
    /// Path relative to the scan root, with forward slashes.
    pub path: String,
    /// 1-based line number.
    pub line: usize,
    /// The (redacted) source line, filled in by the scanner if left empty.
    pub snippet: String,
    /// Stable fingerprint: hash of rule id + path + normalized snippet.
    pub fingerprint: String,
    /// Hash of the raw secret value, used to de-duplicate secret findings
    /// across rules. Never serialized.
    #[serde(skip)]
    pub secret_hash: Option<String>,
    /// Raw sensitive values that must be masked wherever the snippet or
    /// message is rendered. Never serialized.
    #[serde(skip)]
    pub sensitive: Vec<String>,
}

impl Finding {
    pub fn new(
        rule_id: &'static str,
        severity: Severity,
        path: impl Into<String>,
        line: usize,
        message: impl Into<String>,
    ) -> Self {
        Finding {
            rule_id,
            severity,
            message: message.into(),
            path: path.into(),
            line: line.max(1),
            snippet: String::new(),
            fingerprint: String::new(),
            secret_hash: None,
            sensitive: Vec::new(),
        }
    }

    pub fn snippet(mut self, s: impl Into<String>) -> Self {
        self.snippet = s.into();
        self
    }

    pub fn secret(mut self, raw: &str) -> Self {
        self.secret_hash = Some(crate::secrets::hash_secret(raw));
        self.sensitive.push(raw.to_string());
        self
    }

    pub fn sensitive(mut self, raw: &str) -> Self {
        if !raw.is_empty() {
            self.sensitive.push(raw.to_string());
        }
        self
    }

    /// Compute the stable fingerprint from rule id, path and the normalized
    /// (whitespace-collapsed, already redacted) snippet. Line numbers are
    /// deliberately excluded so findings survive unrelated edits.
    pub fn compute_fingerprint(&mut self) {
        let normalized: Vec<&str> = self.snippet.split_whitespace().collect();
        let mut h = Sha256::new();
        h.update(self.rule_id.as_bytes());
        h.update([0u8]);
        h.update(self.path.as_bytes());
        h.update([0u8]);
        h.update(normalized.join(" ").as_bytes());
        h.update([0u8]);
        // The message distinguishes several findings on one line.
        h.update(self.message.as_bytes());
        let digest = h.finalize();
        self.fingerprint = digest.iter().take(16).map(|b| format!("{b:02x}")).collect();
    }
}
