//! `.agentguard.toml` configuration and inline `agentguard:ignore` comments.

use anyhow::{Context, Result};
use globset::{Glob, GlobSet, GlobSetBuilder};
use regex::Regex;
use serde::Deserialize;
use std::path::Path;
use std::sync::LazyLock;

pub const CONFIG_FILE: &str = ".agentguard.toml";

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawConfig {
    #[serde(default)]
    ignore: RawIgnore,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawIgnore {
    #[serde(default)]
    rules: Vec<String>,
    #[serde(default)]
    paths: Vec<String>,
}

/// Loaded project configuration.
#[derive(Debug, Default)]
pub struct Config {
    pub ignored_rules: Vec<String>,
    ignored_paths: Option<GlobSet>,
}

impl Config {
    /// Load `.agentguard.toml` from the scan root, if present.
    pub fn load(root: &Path) -> Result<Config> {
        let p = root.join(CONFIG_FILE);
        if !p.is_file() {
            return Ok(Config::default());
        }
        let text =
            std::fs::read_to_string(&p).with_context(|| format!("reading {}", p.display()))?;
        Config::parse(&text).with_context(|| format!("parsing {}", p.display()))
    }

    pub fn parse(text: &str) -> Result<Config> {
        let raw: RawConfig = toml::from_str(text)?;
        let mut b = GlobSetBuilder::new();
        for p in &raw.ignore.paths {
            b.add(Glob::new(p).with_context(|| format!("invalid glob {p:?}"))?);
            // `dir/**` should also match `dir` itself; plain `dir` should match its contents.
            if !p.contains('*') {
                b.add(Glob::new(&format!("{}/**", p.trim_end_matches('/')))?);
            }
        }
        Ok(Config {
            ignored_rules: raw
                .ignore
                .rules
                .iter()
                .map(|r| r.trim().to_ascii_uppercase())
                .collect(),
            ignored_paths: if raw.ignore.paths.is_empty() {
                None
            } else {
                Some(b.build()?)
            },
        })
    }

    pub fn rule_ignored(&self, id: &str) -> bool {
        self.ignored_rules.iter().any(|r| r == id)
    }

    pub fn path_ignored(&self, rel: &str) -> bool {
        self.ignored_paths.as_ref().is_some_and(|g| g.is_match(rel))
    }
}

static IGNORE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"agentguard:ignore\b((?:[\s,:=]+AG\d{3})*)").unwrap());
static ID_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"AG\d{3}").unwrap());

/// If `line` carries an `agentguard:ignore` marker, return the rule ids it
/// names (empty = all rules).
pub fn ignore_marker(line: &str) -> Option<Vec<String>> {
    let caps = IGNORE_RE.captures(line)?;
    let ids = caps.get(1).map(|m| m.as_str()).unwrap_or("");
    Some(
        ID_RE
            .find_iter(ids)
            .map(|m| m.as_str().to_string())
            .collect(),
    )
}

/// True if a finding of `rule` on 1-based `line` is suppressed by a marker on
/// that line or the line directly above it.
pub fn inline_suppressed(text: &str, line: usize, rule: &str) -> bool {
    let lines: Vec<&str> = text.lines().collect();
    let mut candidates = Vec::new();
    if line >= 1 && line <= lines.len() {
        candidates.push(lines[line - 1]);
    }
    if line >= 2 && line - 1 <= lines.len() {
        candidates.push(lines[line - 2]);
    }
    candidates.iter().any(|l| match ignore_marker(l) {
        Some(ids) => ids.is_empty() || ids.iter().any(|i| i == rule),
        None => false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markers() {
        assert_eq!(ignore_marker("# agentguard:ignore"), Some(vec![]));
        assert_eq!(
            ignore_marker("x # agentguard:ignore AG102, AG104"),
            Some(vec!["AG102".into(), "AG104".into()])
        );
        assert_eq!(ignore_marker("nothing here"), None);
        let t = "a\n# agentguard:ignore AG105\nrun: bad\nrun: bad2 # agentguard:ignore\n";
        assert!(inline_suppressed(t, 3, "AG105"));
        assert!(!inline_suppressed(t, 3, "AG104"));
        assert!(inline_suppressed(t, 4, "AG999"));
        assert!(!inline_suppressed(t, 1, "AG105"));
    }

    #[test]
    fn config_parse() {
        let c = Config::parse(
            "[ignore]\nrules = [\"ag302\"]\npaths = [\"tests/fixtures/**\", \"vendor\"]\n",
        )
        .unwrap();
        assert!(c.rule_ignored("AG302"));
        assert!(!c.rule_ignored("AG301"));
        assert!(c.path_ignored("tests/fixtures/x/.mcp.json"));
        assert!(c.path_ignored("vendor/a/b.json"));
        assert!(!c.path_ignored("src/main.rs"));
        assert!(Config::parse("[bogus]\n").is_err());
    }
}
