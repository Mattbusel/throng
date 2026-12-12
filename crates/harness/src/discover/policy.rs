//! Scheduling policies of `discover` and the one the `discover-policy` decide
//! slug currently adopts. See docs/discover.md ("Optimizing the optimizer").

use crate::decide;
use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use std::path::Path;

/// The decide slug that chooses among policies.
pub const SLUG: &str = "discover-policy";
pub const DEFAULT: &str = "kg-per-cost";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Fifo,
    Uniform,
    Thompson,
    KgPerCost,
}

/// A scheduling policy. Names: `fifo`, `uniform`, `thompson`, `kg-per-cost`,
/// and `kg-per-cost:ps<prior strength>:b<batch>` (either part optional).
#[derive(Clone, Debug, PartialEq)]
pub struct Policy {
    pub kind: Kind,
    /// Overrides `params.prior_strength` (kg-per-cost only).
    pub prior_strength: Option<f64>,
    /// Overrides the slug's decide `batch` as the measurement size.
    pub batch: Option<u64>,
}

impl Default for Policy {
    fn default() -> Self {
        Policy { kind: Kind::KgPerCost, prior_strength: None, batch: None }
    }
}

impl Policy {
    pub fn parse(s: &str) -> Result<Policy> {
        let mut parts = s.split(':');
        let kind = match parts.next().unwrap_or_default() {
            "fifo" => Kind::Fifo,
            "uniform" => Kind::Uniform,
            "thompson" => Kind::Thompson,
            "kg-per-cost" => Kind::KgPerCost,
            _ => bail!("unknown policy '{s}': fifo, uniform, thompson, kg-per-cost[:ps<x>][:b<n>], or grid"),
        };
        let mut p = Policy { kind, prior_strength: None, batch: None };
        for part in parts {
            if let Some(x) = part.strip_prefix("ps").and_then(|x| x.parse::<f64>().ok()).filter(|x| x.is_finite() && *x >= 0.0) {
                p.prior_strength = Some(x);
            } else if let Some(n) = part.strip_prefix('b').and_then(|x| x.parse::<u64>().ok()).filter(|n| (1..=10_000).contains(n)) {
                p.batch = Some(n);
            } else {
                bail!("bad policy parameter '{part}' in '{s}'");
            }
        }
        if kind != Kind::KgPerCost && p.prior_strength.is_some() {
            bail!("only kg-per-cost takes a prior strength");
        }
        Ok(p)
    }

    pub fn name(&self) -> String {
        let base = match self.kind {
            Kind::Fifo => "fifo",
            Kind::Uniform => "uniform",
            Kind::Thompson => "thompson",
            Kind::KgPerCost => "kg-per-cost",
        };
        let mut s = base.to_string();
        if let Some(x) = self.prior_strength {
            s.push_str(&format!(":ps{x}"));
        }
        if let Some(b) = self.batch {
            s.push_str(&format!(":b{b}"));
        }
        s
    }

    pub fn is_kg(&self) -> bool {
        self.kind == Kind::KgPerCost
    }

    /// Only kg-per-cost runs the anytime-valid early-rejection test (level 0.01).
    pub fn early_drop(&self) -> bool {
        self.is_kg()
    }
}

/// kg-per-cost's parameter grid: prior strength x batch size.
pub fn grid() -> Vec<String> {
    let mut out = Vec::new();
    for ps in [1, 4, 16] {
        for b in [5, 10, 20] {
            out.push(format!("kg-per-cost:ps{ps}:b{b}"));
        }
    }
    out
}

/// `--policies` list: names separated by commas; `grid` expands to the grid and
/// `all` to the three baselines, the default kg-per-cost and the grid.
pub fn parse_list(list: &str) -> Result<Vec<Policy>> {
    let mut names: Vec<String> = Vec::new();
    for item in list.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        match item {
            "grid" => names.extend(grid()),
            "all" => {
                names.extend(["fifo", "uniform", "thompson", "kg-per-cost"].map(String::from));
                names.extend(grid());
            }
            n => names.push(n.to_string()),
        }
    }
    let mut out: Vec<Policy> = Vec::new();
    for n in names {
        let p = Policy::parse(&n)?;
        if !out.contains(&p) {
            out.push(p);
        }
    }
    if out.is_empty() {
        bail!("--policies is empty");
    }
    Ok(out)
}

/// The policy a record was made with.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Choice {
    pub name: String,
    /// "default", or the replaying `discover-policy` decision that adopted it.
    pub source: String,
}

impl Default for Choice {
    fn default() -> Self {
        Choice { name: DEFAULT.into(), source: "default".into() }
    }
}

/// The policy the `discover-policy` slug currently adopts: its latest replaying
/// adoption not since rejected; kg-per-cost until there is one.
pub fn current(root: &Path) -> Choice {
    let Ok(recs) = decide::records(root, SLUG) else { return Choice::default() };
    let mut adopted: Option<Choice> = None;
    for r in recs {
        if let Some(a) = &adopted {
            if r.result.rejected.contains(&a.name) {
                adopted = None;
            }
        }
        if r.result.action == "adopt" && Policy::parse(&r.result.arm).is_ok() && decide::gate::replay(root, SLUG, &r.id).is_ok() {
            adopted = Some(Choice { name: r.result.arm.clone(), source: format!("decide {SLUG} {}", r.id) });
        }
    }
    adopted.unwrap_or_default()
}
