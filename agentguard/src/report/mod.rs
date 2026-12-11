//! Output formats.

pub mod json;
pub mod sarif;
pub mod text;

use crate::finding::{Finding, Severity};

/// Count findings by severity: (errors, warnings, notes).
pub fn counts(findings: &[Finding]) -> (usize, usize, usize) {
    let c = |s: Severity| findings.iter().filter(|f| f.severity == s).count();
    (c(Severity::Error), c(Severity::Warning), c(Severity::Note))
}
