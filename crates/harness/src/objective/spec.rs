//! The objective spec: `.throng/objectives/<slug>/objective.toml`.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Constraint {
    Forbid(String),
    BudgetUsd(f64),
    MaxParallel(u32),
    MaxHours(f64),
    Custom(String),
}

impl Constraint {
    /// Parse `k=v` (forbid, budget_usd, max_parallel, max_hours, custom).
    pub fn parse(kv: &str) -> Result<Constraint> {
        let (k, v) = kv.split_once('=').with_context(|| format!("constraint '{kv}' must be k=v"))?;
        let (k, v) = (k.trim(), v.trim());
        Ok(match k {
            "forbid" => Constraint::Forbid(v.to_string()),
            "budget_usd" => Constraint::BudgetUsd(v.parse().with_context(|| format!("budget_usd '{v}'"))?),
            "max_parallel" => Constraint::MaxParallel(v.parse().with_context(|| format!("max_parallel '{v}'"))?),
            "max_hours" => Constraint::MaxHours(v.parse().with_context(|| format!("max_hours '{v}'"))?),
            "custom" => Constraint::Custom(v.to_string()),
            _ => bail!("unknown constraint '{k}' (forbid, budget_usd, max_parallel, max_hours, custom)"),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Spec {
    pub objective: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline: Option<String>,
    #[serde(default)]
    pub sources: Vec<String>,
    #[serde(default)]
    pub workspace: PathBuf,
    #[serde(default)]
    pub models: Vec<String>,
    #[serde(default)]
    pub constraints: Vec<Constraint>,
}

/// Loose RFC3339 check: `YYYY-MM-DDTHH:MM:SS` plus `Z` or an offset.
pub fn valid_rfc3339(s: &str) -> bool {
    let re = regex::Regex::new(r"^\d{4}-\d{2}-\d{2}[Tt ]\d{2}:\d{2}:\d{2}(\.\d+)?([Zz]|[+-]\d{2}:\d{2})$").unwrap();
    re.is_match(s)
}

/// Lowercase dash-joined first words of the objective.
pub fn slugify(text: &str) -> String {
    let words: Vec<String> = text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .take(6)
        .map(|w| w.to_lowercase())
        .collect();
    let mut s = words.join("-");
    s.truncate(40);
    let s = s.trim_matches('-').to_string();
    if s.is_empty() { "objective".into() } else { s }
}

impl Spec {
    pub fn new(objective: &str) -> Spec {
        Spec { objective: objective.to_string(), deadline: None, sources: vec![], workspace: PathBuf::from("."), models: vec![], constraints: vec![] }
    }

    pub fn validate(&self) -> Result<()> {
        if self.objective.trim().is_empty() {
            bail!("objective text is empty");
        }
        if let Some(d) = &self.deadline {
            if !valid_rfc3339(d) {
                bail!("deadline '{d}' is not RFC3339 (e.g. 2026-12-31T23:59:00Z)");
            }
        }
        Ok(())
    }

    pub fn to_toml(&self) -> Result<String> {
        Ok(toml::to_string_pretty(self)?)
    }

    pub fn from_toml(s: &str) -> Result<Spec> {
        Ok(toml::from_str(s)?)
    }

    pub fn load(dir: &Path) -> Result<Spec> {
        let p = dir.join("objective.toml");
        Spec::from_toml(&std::fs::read_to_string(&p).with_context(|| format!("read {}", p.display()))?)
    }

    pub fn save(&self, dir: &Path) -> Result<()> {
        std::fs::create_dir_all(dir)?;
        std::fs::write(dir.join("objective.toml"), self.to_toml()?)?;
        Ok(())
    }

    /// Write a new objective under `root`, choosing a free slug.
    pub fn init(&self, root: &Path) -> Result<String> {
        self.validate()?;
        let base = slugify(&self.objective);
        let mut slug = base.clone();
        let mut n = 2;
        while super::objectives_dir(root).join(&slug).exists() {
            slug = format!("{base}-{n}");
            n += 1;
        }
        self.save(&super::objectives_dir(root).join(&slug))?;
        Ok(slug)
    }
}
