//! File discovery and scan orchestration: runs every rule group, applies
//! suppressions, redacts snippets and computes fingerprints.

use crate::config::{self, Config};
use crate::finding::Finding;
use crate::git::GitRepo;
use crate::registry::Registry;
use crate::rules;
use anyhow::{Context, Result, bail};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Files larger than this are not read.
const MAX_FILE: u64 = 4 * 1024 * 1024;

/// User-controllable scan options.
#[derive(Debug, Clone)]
pub struct ScanOptions {
    pub no_network: bool,
    pub history_depth: usize,
    pub base: Option<String>,
    pub min_age_days: i64,
    /// "Today" in days since the Unix epoch (injectable for tests).
    pub today_days: i64,
}

impl Default for ScanOptions {
    fn default() -> Self {
        ScanOptions {
            no_network: false,
            history_depth: 500,
            base: None,
            min_age_days: 30,
            today_days: crate::registry::today_days(),
        }
    }
}

/// Shared state handed to every rule group.
pub struct ScanContext<'a> {
    pub root: PathBuf,
    /// Discovered files, relative to `root`, forward slashes, sorted.
    pub files: Vec<String>,
    pub git: Option<GitRepo>,
    pub opts: &'a ScanOptions,
    pub registry: Option<&'a dyn Registry>,
    cache: Mutex<HashMap<String, Option<String>>>,
    notes: Mutex<Vec<String>>,
}

impl<'a> ScanContext<'a> {
    pub fn new(
        root: &Path,
        files: Vec<String>,
        git: Option<GitRepo>,
        opts: &'a ScanOptions,
        registry: Option<&'a dyn Registry>,
    ) -> Self {
        ScanContext {
            root: root.to_path_buf(),
            files,
            git,
            opts,
            registry,
            cache: Mutex::new(HashMap::new()),
            notes: Mutex::new(Vec::new()),
        }
    }

    /// Read a file (relative path) as UTF-8 text, cached. Binary/oversized
    /// files yield `None`.
    pub fn read(&self, rel: &str) -> Option<String> {
        if let Some(v) = self.cache.lock().unwrap().get(rel) {
            return v.clone();
        }
        let p = self.root.join(rel);
        let v = std::fs::metadata(&p)
            .ok()
            .filter(|m| m.len() <= MAX_FILE)
            .and_then(|_| std::fs::read(&p).ok())
            .and_then(|b| String::from_utf8(b).ok());
        self.cache
            .lock()
            .unwrap()
            .insert(rel.to_string(), v.clone());
        v
    }

    /// Record an informational note (printed on stderr by the CLI).
    pub fn note(&self, msg: impl Into<String>) {
        self.notes.lock().unwrap().push(msg.into());
    }
}

/// Outcome of a scan.
#[derive(Debug, Default)]
pub struct ScanResult {
    pub findings: Vec<Finding>,
    pub notes: Vec<String>,
    pub files_scanned: usize,
}

/// Walk `root`, honouring .gitignore and skipping `.git`, `node_modules`
/// and `target`.
pub fn discover(root: &Path, cfg: &Config) -> Vec<String> {
    let mut out = Vec::new();
    let walker = ignore::WalkBuilder::new(root)
        .hidden(false)
        .git_ignore(true)
        .git_exclude(true)
        .git_global(false)
        .ignore(false)
        .parents(true)
        .filter_entry(|e| {
            let n = e.file_name().to_string_lossy();
            !(e.depth() > 0
                && e.file_type().is_some_and(|t| t.is_dir())
                && matches!(n.as_ref(), ".git" | "node_modules" | "target"))
        })
        .build();
    for entry in walker.flatten() {
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let Ok(rel) = entry.path().strip_prefix(root) else {
            continue;
        };
        let rel = rel.to_string_lossy().replace('\\', "/");
        if rel.is_empty() || cfg.path_ignored(&rel) {
            continue;
        }
        out.push(rel);
    }
    out.sort();
    out
}

/// Run a full scan of `root`.
pub fn scan(
    root: &Path,
    opts: &ScanOptions,
    registry: Option<&dyn Registry>,
) -> Result<ScanResult> {
    if !root.exists() {
        bail!("path does not exist: {}", root.display());
    }
    let root = root
        .canonicalize()
        .with_context(|| format!("resolving {}", root.display()))?;
    if !root.is_dir() {
        bail!("not a directory: {}", root.display());
    }
    let cfg = Config::load(&root)?;
    let files = discover(&root, &cfg);
    let git = GitRepo::open(&root);
    let ctx = ScanContext::new(&root, files, git, opts, registry);

    let mut findings = Vec::new();
    findings.extend(rules::workflows::check(&ctx));
    findings.extend(rules::agent_config::check(&ctx));
    findings.extend(rules::mcp::check(&ctx));
    findings.extend(rules::supply_chain::check(&ctx));

    let findings = postprocess(&ctx, &cfg, findings);
    let notes = ctx.notes.lock().unwrap().clone();
    Ok(ScanResult {
        findings,
        notes,
        files_scanned: ctx.files.len(),
    })
}

fn postprocess(ctx: &ScanContext, cfg: &Config, mut findings: Vec<Finding>) -> Vec<Finding> {
    // A secret inside an MCP server definition is reported by AG403/AG404;
    // don't repeat it as AG201 on the same line.
    let mcp_lines: HashSet<(String, usize)> = findings
        .iter()
        .filter(|f| matches!(f.rule_id, "AG403" | "AG404"))
        .map(|f| (f.path.clone(), f.line))
        .collect();
    findings.retain(|f| !(f.rule_id == "AG201" && mcp_lines.contains(&(f.path.clone(), f.line))));

    // Secrets still present in the tree are reported once, by the
    // current-tree rule rather than again by the history rule.
    let current: HashSet<String> = findings
        .iter()
        .filter(|f| f.rule_id != "AG203")
        .filter_map(|f| f.secret_hash.clone())
        .collect();
    findings.retain(|f| {
        f.rule_id != "AG203" || f.secret_hash.as_ref().is_none_or(|h| !current.contains(h))
    });

    findings.retain(|f| !cfg.rule_ignored(f.rule_id) && !cfg.path_ignored(&f.path));

    findings.retain(|f| match ctx.read(&f.path) {
        Some(text) => !config::inline_suppressed(&text, f.line, f.rule_id),
        None => true,
    });

    for f in &mut findings {
        if f.snippet.is_empty() {
            if let Some(text) = ctx.read(&f.path) {
                if let Some(l) = crate::text::line_at(&text, f.line) {
                    f.snippet = l.trim().to_string();
                }
            }
        }
        f.snippet = sanitize(&f.snippet, &f.sensitive);
        f.message = sanitize(&f.message, &f.sensitive);
        if f.snippet.chars().count() > 200 {
            f.snippet = f.snippet.chars().take(200).collect::<String>() + "…";
        }
        f.compute_fingerprint();
    }

    findings.sort_by(|a, b| {
        (&a.path, a.line, a.rule_id, &a.message).cmp(&(&b.path, b.line, b.rule_id, &b.message))
    });
    findings.dedup_by(|a, b| a.fingerprint == b.fingerprint && a.line == b.line);
    findings
}

/// Mask known sensitive values and anything the detectors recognise.
fn sanitize(s: &str, sensitive: &[String]) -> String {
    let mut out = s.to_string();
    for v in sensitive {
        if v.chars().count() >= 4 && out.contains(v.as_str()) {
            out = out.replace(v.as_str(), &crate::secrets::redact(v));
        }
    }
    crate::secrets::redact_line(&out)
}
