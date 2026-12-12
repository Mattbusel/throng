//! Terminal and transient failures of one run. A terminal failure repeats on
//! retry (a refusal, a context overflow, an exhausted budget, a broken arm), so
//! it is an outcome and gets a result row. A transient one (network, HTTP
//! 429/5xx, provider timeout, spawn failure) gets none and is retried on resume.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Refusal,
    Context,
    Budget,
    Arm,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Failure {
    pub kind: Kind,
    /// The first 500 characters of the error.
    pub message: String,
}

impl Failure {
    pub fn new(kind: Kind, message: &str) -> Failure {
        Failure { kind, message: message.chars().take(500).collect() }
    }

    pub fn refused(&self) -> bool {
        self.kind == Kind::Refusal
    }
}

/// Whether an error text is a provider or Claude Code refusal or safeguard block.
pub fn is_refusal(msg: &str) -> bool {
    let m = msg.to_ascii_lowercase();
    // A refused connection is a network error, not a refusal.
    let m = m.replace("connection refused", "").replace("connection was refused", "");
    ["safeguards flagged", "violates", "usage policy", "refus"].iter().any(|k| m.contains(k))
}

fn is_transient(msg: &str) -> bool {
    let m = msg.to_ascii_lowercase();
    if is_refusal(&m) {
        return false;
    }
    let http = |c: &str| m.contains(&format!("http {c}")) || m.contains(&format!("status {c}")) || m.contains(&format!("status: {c}"));
    ["429", "500", "502", "503", "504", "529"].iter().any(|c| http(c))
        || m.contains("http 5")
        || ["rate limit", "timed out", "timeout", "connection", "network", "could not start", "failed to spawn", "dns", "overloaded", "temporarily"].iter().any(|k| m.contains(k))
}

/// `Some` when `msg` is a terminal failure, `None` when a retry may succeed.
pub fn classify(msg: &str) -> Option<Failure> {
    let m = msg.to_ascii_lowercase();
    if is_refusal(msg) {
        return Some(Failure::new(Kind::Refusal, msg));
    }
    if ["context length", "context_length", "context window", "maximum context", "prompt is too long", "too many tokens", "context limit"].iter().any(|k| m.contains(k)) {
        return Some(Failure::new(Kind::Context, msg));
    }
    if is_transient(msg) {
        return None;
    }
    if m.contains("budget") || m.contains("error_max_turns") || m.contains("out of turns") {
        return Some(Failure::new(Kind::Budget, msg));
    }
    None
}
