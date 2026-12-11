//! Plain JSON output (stable, tool-friendly).

use crate::finding::Finding;
use serde_json::json;

pub fn render(findings: &[Finding], files_scanned: usize) -> String {
    let (e, w, n) = super::counts(findings);
    let v = json!({
        "tool": "agentguard",
        "version": crate::VERSION,
        "summary": { "files_scanned": files_scanned, "errors": e, "warnings": w, "notes": n, "total": findings.len() },
        "findings": findings,
    });
    serde_json::to_string_pretty(&v).expect("serializable") + "\n"
}
