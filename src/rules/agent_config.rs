//! AG2xx: secrets in AI agent configuration (current tree and git history)
//! and committed local-only settings files.

use crate::finding::{Finding, Severity};
use crate::rules::paths;
use crate::scan::ScanContext;
use crate::secrets::{self, AWS_KEY_ID, AWS_SECRET};
use std::collections::HashMap;

pub fn check(ctx: &ScanContext) -> Vec<Finding> {
    let mut out = Vec::new();
    out.extend(current_secrets(ctx));
    out.extend(local_only_files(ctx));
    out.extend(history_secrets(ctx));
    out
}

/// AG201
fn current_secrets(ctx: &ScanContext) -> Vec<Finding> {
    let mut out = Vec::new();
    for rel in ctx.files.iter().filter(|r| paths::is_agent_config(r)) {
        let Some(text) = ctx.read(rel) else { continue };
        let hits = secrets::scan_text(&text);
        let has_aws_secret = hits.iter().any(|(_, m)| m.kind == AWS_SECRET);
        for (line, m) in hits {
            let extra = if m.kind == AWS_KEY_ID && has_aws_secret {
                " A matching AWS secret access key is in the same file, so this is a usable credential pair."
            } else {
                ""
            };
            out.push(
                Finding::new(
                    "AG201",
                    Severity::Error,
                    rel.as_str(),
                    line,
                    format!(
                        "Hard-coded {} `{}` in agent configuration.{} Move it to an environment variable or secret store and rotate it.",
                        m.kind,
                        secrets::redact(&m.value),
                        extra
                    ),
                )
                .secret(&m.value),
            );
        }
    }
    out
}

/// AG202
fn local_only_files(ctx: &ScanContext) -> Vec<Finding> {
    let mut out = Vec::new();
    match &ctx.git {
        // In a repo, ask git directly: a force-added file can be tracked even
        // though .gitignore hides it from the file walker.
        Some(g) => {
            let mut tracked: Vec<String> = g
                .tracked_files()
                .into_iter()
                .filter(|r| paths::is_local_only(r))
                .collect();
            tracked.sort();
            for rel in tracked {
                out.push(Finding::new(
                    "AG202",
                    Severity::Warning,
                    rel.as_str(),
                    1,
                    format!(
                        "`{rel}` is tracked by git. It is meant to hold personal, machine-local agent settings (permissions, tokens) and should be listed in .gitignore and removed with `git rm --cached`."
                    ),
                ));
            }
        }
        None => {
            for rel in ctx.files.iter().filter(|r| paths::is_local_only(r)) {
                out.push(Finding::new(
                    "AG202",
                    Severity::Warning,
                    rel.as_str(),
                    1,
                    format!("`{rel}` is present. It is meant to stay local; make sure it is gitignored and never committed."),
                ));
            }
        }
    }
    out
}

/// AG203
fn history_secrets(ctx: &ScanContext) -> Vec<Finding> {
    let Some(git) = &ctx.git else {
        return Vec::new();
    };
    if ctx.opts.history_depth == 0 {
        return Vec::new();
    }
    let added = git.added_lines(ctx.opts.history_depth, paths::HISTORY_PATHSPECS);
    // git log lists newest first; keep the oldest occurrence (the commit that
    // introduced the secret).
    let mut seen: HashMap<String, Finding> = HashMap::new();
    let mut order: Vec<String> = Vec::new();
    for a in &added {
        for m in secrets::scan_line(&a.text) {
            let h = secrets::hash_secret(&m.value);
            let short: String = a.commit.chars().take(12).collect();
            let f = Finding::new(
                "AG203",
                Severity::Error,
                a.path.as_str(),
                a.line,
                format!(
                    "{} `{}` was committed to `{}` in commit {}. It stays retrievable from git history even if the file changed later; rotate it.",
                    m.kind,
                    secrets::redact(&m.value),
                    a.path,
                    short
                ),
            )
            .snippet(a.text.trim())
            .secret(&m.value);
            if !seen.contains_key(&h) {
                order.push(h.clone());
            }
            seen.insert(h, f);
        }
    }
    order.into_iter().filter_map(|h| seen.remove(&h)).collect()
}
