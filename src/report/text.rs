//! Human-readable text output.

use crate::finding::Finding;
use std::fmt::Write;

pub fn render(findings: &[Finding], files_scanned: usize) -> String {
    let mut s = String::new();
    for f in findings {
        let _ = writeln!(
            s,
            "{}:{}: {}[{}] {}",
            f.path, f.line, f.severity, f.rule_id, f.message
        );
        if !f.snippet.is_empty() {
            let _ = writeln!(s, "    | {}", f.snippet);
        }
    }
    let (e, w, n) = super::counts(findings);
    if !findings.is_empty() {
        s.push('\n');
    }
    let _ = writeln!(
        s,
        "agentguard: {} finding{} ({e} error{}, {w} warning{}, {n} note{}) in {files_scanned} files scanned",
        findings.len(),
        if findings.len() == 1 { "" } else { "s" },
        if e == 1 { "" } else { "s" },
        if w == 1 { "" } else { "s" },
        if n == 1 { "" } else { "s" },
    );
    if !findings.is_empty() {
        let _ = writeln!(
            s,
            "Run `agentguard explain <RULE_ID>` for details and fixes."
        );
    }
    s
}
