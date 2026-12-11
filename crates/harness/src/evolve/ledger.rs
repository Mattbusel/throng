//! The run ledger (`ledger.jsonl`, one line per child), the run's saved
//! settings (`run.json`) and the summary computed from the ledger alone,
//! which `throng evolve status` prints.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

/// How a child ended.
pub mod status {
    pub const SEED: &str = "seed";
    pub const OK: &str = "ok";
    pub const INVALID: &str = "invalid";
    pub const MALFORMED: &str = "malformed";
    pub const DUPLICATE: &str = "duplicate";
    pub const LLM_ERROR: &str = "llm_error";
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Line {
    pub id: u64,
    pub parent: Option<u64>,
    pub island: usize,
    pub model: String,
    pub tokens: u64,
    pub cost: f64,
    pub score: Option<f64>,
    pub valid: bool,
    pub cell: Option<(i64, i64)>,
    pub status: String,
    #[serde(default)]
    pub gen: u64,
    /// Utility gain over the parent (direction-adjusted; may be negative).
    #[serde(default)]
    pub gain: f64,
    /// Score came from the evaluation cache.
    #[serde(default)]
    pub cached: bool,
    /// The child became the elite of its cell.
    #[serde(default)]
    pub kept: bool,
    #[serde(default)]
    pub norm: Option<String>,
    #[serde(default)]
    pub metrics: BTreeMap<String, f64>,
    #[serde(default)]
    pub feedback: String,
    #[serde(default)]
    pub ts_ms: u64,
}

pub fn append(run_dir: &Path, l: &Line) -> std::io::Result<()> {
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(run_dir.join("ledger.jsonl"))?;
    writeln!(f, "{}", serde_json::to_string(l).unwrap_or_default())
}

pub fn read(run_dir: &Path) -> Vec<Line> {
    std::fs::read_to_string(run_dir.join("ledger.jsonl")).map(|t| t.lines().filter_map(|l| serde_json::from_str(l).ok()).collect()).unwrap_or_default()
}

#[derive(Clone, Debug, Serialize)]
pub struct ModelRow {
    pub model: String,
    pub children: u64,
    pub valid: u64,
    pub valid_rate: f64,
    pub improvements: u64,
    pub cost_usd: f64,
    pub tokens: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct Summary {
    pub run: String,
    pub direction: String,
    pub best_score: Option<f64>,
    pub best_id: Option<u64>,
    /// Children generated until the best score was first reached (0 = a seed).
    pub samples_to_best: Option<u64>,
    pub samples: u64,
    pub valid: u64,
    pub malformed: u64,
    pub duplicates: u64,
    pub invalid: u64,
    pub cache_hits: u64,
    pub cost_usd: f64,
    pub tokens: u64,
    pub models: Vec<ModelRow>,
    pub stopped: String,
}

/// Compute the summary from ledger lines. `max` = true when higher is better.
pub fn summarize(run: &str, direction: &str, lines: &[Line], stopped: &str) -> Summary {
    let max = direction != "min";
    let mut s = Summary {
        run: run.into(),
        direction: direction.into(),
        best_score: None,
        best_id: None,
        samples_to_best: None,
        samples: 0,
        valid: 0,
        malformed: 0,
        duplicates: 0,
        invalid: 0,
        cache_hits: 0,
        cost_usd: 0.0,
        tokens: 0,
        models: vec![],
        stopped: stopped.into(),
    };
    let mut rows: BTreeMap<String, ModelRow> = BTreeMap::new();
    let mut children = 0u64;
    for l in lines {
        s.cost_usd += l.cost;
        s.tokens += l.tokens;
        if l.cached {
            s.cache_hits += 1;
        }
        let is_seed = l.status == status::SEED;
        if !is_seed {
            children += 1;
            s.samples += 1;
            match l.status.as_str() {
                status::MALFORMED => s.malformed += 1,
                status::DUPLICATE => s.duplicates += 1,
                status::INVALID => s.invalid += 1,
                _ => {}
            }
            let r = rows.entry(l.model.clone()).or_insert_with(|| ModelRow { model: l.model.clone(), children: 0, valid: 0, valid_rate: 0.0, improvements: 0, cost_usd: 0.0, tokens: 0 });
            r.children += 1;
            r.cost_usd += l.cost;
            r.tokens += l.tokens;
            if l.valid {
                r.valid += 1;
                s.valid += 1;
                if l.gain > 0.0 {
                    r.improvements += 1;
                }
            }
        }
        if let (true, Some(sc)) = (l.valid, l.score) {
            let better = match s.best_score {
                None => true,
                Some(b) => {
                    if max {
                        sc > b
                    } else {
                        sc < b
                    }
                }
            };
            if better {
                s.best_score = Some(sc);
                s.best_id = Some(l.id);
                s.samples_to_best = Some(if is_seed { 0 } else { children });
            }
        }
    }
    for r in rows.values_mut() {
        r.valid_rate = if r.children == 0 { 0.0 } else { r.valid as f64 / r.children as f64 };
    }
    s.models = rows.into_values().collect();
    s
}

impl Summary {
    pub fn render(&self) -> String {
        let mut o = String::new();
        o.push_str(&format!("run {}  ({}imize)  {}\n", self.run, if self.direction == "min" { "min" } else { "max" }, self.stopped));
        match self.best_score {
            Some(b) => o.push_str(&format!("best score        {b}   (candidate {}, reached after {} samples)\n", self.best_id.unwrap_or(0), self.samples_to_best.unwrap_or(0))),
            None => o.push_str("best score        none yet\n"),
        }
        o.push_str(&format!("samples           {}  ({} valid, {} invalid, {} malformed, {} duplicate)\n", self.samples, self.valid, self.invalid, self.malformed, self.duplicates));
        o.push_str(&format!("evaluation cache  {} hits\n", self.cache_hits));
        o.push_str(&format!("cost              ${:.4}  {} tokens\n", self.cost_usd, self.tokens));
        if !self.models.is_empty() {
            o.push_str(&format!("{:<40} {:>8} {:>7} {:>6} {:>13} {:>10}\n", "model", "children", "valid%", "valid", "improvements", "cost"));
            for m in &self.models {
                o.push_str(&format!("{:<40} {:>8} {:>6.0}% {:>6} {:>13} {:>9.4}$\n", m.model, m.children, m.valid_rate * 100.0, m.valid, m.improvements, m.cost_usd));
            }
        }
        o
    }
}

pub fn evolve_root(repo: &Path) -> PathBuf {
    repo.join(".throng").join("evolve")
}

pub fn run_dir(repo: &Path, run: &str) -> PathBuf {
    evolve_root(repo).join(run)
}
