//! The VictoryModel: JSON, versioned, validated.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

pub const SCHEMA_VERSION: u32 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Direction {
    #[default]
    Maximize,
    Minimize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum MetricKind {
    Risk,
    Coverage,
    #[default]
    Other,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Requirement {
    pub quote: String,
    pub source: String,
    /// Metric id or deliverable that owns the requirement.
    #[serde(default)]
    pub covers: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Category {
    pub name: String,
    #[serde(default)]
    pub fit: f64,
    #[serde(default)]
    pub value: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Ceiling {
    pub value: f64,
    #[serde(default)]
    pub method: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Metric {
    pub id: String,
    #[serde(default)]
    pub definition: String,
    #[serde(default)]
    pub kind: MetricKind,
    #[serde(default)]
    pub direction: Direction,
    #[serde(default)]
    pub unit: String,
    #[serde(default)]
    pub target: Option<f64>,
    #[serde(default)]
    pub ceiling: Option<Ceiling>,
    /// Shell command printing JSON {"value": number} as its last line.
    #[serde(default)]
    pub measure: String,
    /// Seconds the measure command may take (default 120).
    #[serde(default)]
    pub timeout_secs: Option<u64>,
    /// Id of the anti-gaming companion metric.
    #[serde(default)]
    pub pair: Option<String>,
    #[serde(default = "one")]
    pub weight: f64,
}

fn one() -> f64 {
    1.0
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Competitor {
    pub approach: String,
    #[serde(default)]
    pub expected: BTreeMap<String, f64>,
    #[serde(default)]
    pub benchmark: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Assumption {
    pub text: String,
    #[serde(default)]
    pub falsified_by: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Gap {
    pub metric: String,
    #[serde(default)]
    pub current: Option<f64>,
    #[serde(default)]
    pub target: Option<f64>,
    #[serde(default)]
    pub ceiling: Option<f64>,
    #[serde(default)]
    pub hypothesis: String,
    #[serde(default)]
    pub action: String,
    #[serde(default)]
    pub expected_delta: f64,
    #[serde(default)]
    pub hours: f64,
    #[serde(default)]
    pub p_success: f64,
}

/// One change the Critic made to the model, with its reason.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Change {
    pub what: String,
    #[serde(default)]
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VictoryModel {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default)]
    pub success: String,
    #[serde(default)]
    pub requirements: Vec<Requirement>,
    #[serde(default)]
    pub categories: Vec<Category>,
    #[serde(default)]
    pub metrics: Vec<Metric>,
    #[serde(default)]
    pub competitors: Vec<Competitor>,
    #[serde(default)]
    pub constraints: Vec<String>,
    #[serde(default)]
    pub assumptions: Vec<Assumption>,
    #[serde(default)]
    pub gaps: Vec<Gap>,
    /// What the Critic changed relative to the previous version.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changes: Vec<Change>,
}

fn default_version() -> u32 {
    SCHEMA_VERSION
}

impl Default for VictoryModel {
    fn default() -> Self {
        VictoryModel {
            version: SCHEMA_VERSION,
            success: String::new(),
            requirements: vec![],
            categories: vec![],
            metrics: vec![],
            competitors: vec![],
            constraints: vec![],
            assumptions: vec![],
            gaps: vec![],
            changes: vec![],
        }
    }
}

impl VictoryModel {
    pub fn metric(&self, id: &str) -> Option<&Metric> {
        self.metrics.iter().find(|m| m.id == id)
    }

    /// All schema violations (empty = valid). I3: every metric has a measure
    /// and a target. I4: a risk metric needs a coverage pair. Pairs must exist.
    pub fn problems(&self) -> Vec<String> {
        let mut p = Vec::new();
        for m in &self.metrics {
            if m.measure.trim().is_empty() {
                p.push(format!("metric '{}' has no measure command (I3)", m.id));
            }
            if m.target.is_none() {
                p.push(format!("metric '{}' has no target (I3)", m.id));
            }
            if let Some(pid) = &m.pair {
                match self.metric(pid) {
                    None => p.push(format!("metric '{}' pairs with unknown metric '{pid}'", m.id)),
                    Some(o) if m.kind == MetricKind::Risk && o.kind != MetricKind::Coverage => p.push(format!("risk metric '{}' must pair with a coverage metric, but '{pid}' is not one (I4)", m.id)),
                    _ => {}
                }
            } else if m.kind == MetricKind::Risk {
                p.push(format!("risk metric '{}' has no coverage pair (I4)", m.id));
            }
        }
        let mut seen = std::collections::HashSet::new();
        for m in &self.metrics {
            if !seen.insert(&m.id) {
                p.push(format!("duplicate metric id '{}'", m.id));
            }
        }
        p
    }

    pub fn validate(&self) -> Result<()> {
        let p = self.problems();
        if p.is_empty() {
            Ok(())
        } else {
            anyhow::bail!("invalid victory model:\n  {}", p.join("\n  "))
        }
    }

    pub fn load(path: &Path) -> Result<VictoryModel> {
        let s = std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
        let m: VictoryModel = serde_json::from_str(&s).with_context(|| format!("parse {}", path.display()))?;
        Ok(m)
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        std::fs::write(path, serde_json::to_string_pretty(self)?)?;
        Ok(())
    }
}
