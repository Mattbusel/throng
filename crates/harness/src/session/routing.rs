//! Model routing per role. `fixed` uses the configured model for each role.
//! `auto` puts the lead on the strongest configured model and workers on the
//! cheapest model that has passed verification on this repo before, and
//! escalates to a stronger model after two failed verifications in a row.

use super::config::{Config, ModelSpec};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct ModelRecord {
    pub verified: u32,
    pub failed: u32,
}

/// What each model achieved on one repo (persisted next to the sessions).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct RouteStats {
    pub models: BTreeMap<String, ModelRecord>,
    #[serde(skip)]
    path: Option<PathBuf>,
}

impl RouteStats {
    pub fn open(data_dir: &Path, repo: &Path) -> RouteStats {
        let key = crate::knowledge::project_key(repo);
        let path = data_dir.join("sessions").join(format!("routing-{key}.json"));
        let mut s: RouteStats = std::fs::read_to_string(&path).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        s.path = Some(path);
        s
    }
    pub fn note(&mut self, model: &ModelSpec, ok: bool) {
        let r = self.models.entry(model.label()).or_default();
        if ok {
            r.verified += 1;
        } else {
            r.failed += 1;
        }
        if let Some(p) = &self.path {
            if let Some(d) = p.parent() {
                let _ = std::fs::create_dir_all(d);
            }
            let _ = std::fs::write(p, serde_json::to_string_pretty(self).unwrap_or_default());
        }
    }
    pub fn passed_before(&self, model: &ModelSpec) -> bool {
        self.models.get(&model.label()).map(|r| r.verified > 0 && r.verified * 2 >= r.failed).unwrap_or(false)
    }
}

/// Relative strength of a model: its output price (local models are free and
/// rank lowest), with a name tiebreak for models the price table lacks.
pub fn strength(m: &ModelSpec) -> f64 {
    if m.is_local() {
        let size: f64 = m.model.split(|c: char| !c.is_ascii_digit() && c != '.').filter_map(|p| p.parse::<f64>().ok()).fold(0.0, f64::max);
        return size.min(1000.0) / 1000.0;
    }
    let price = crate::llm::pricing::price_for(&m.provider, &m.model).map(|p| p.output).unwrap_or(0.0);
    let n = m.model.to_ascii_lowercase();
    let tier = if n.contains("opus") || n.contains("gpt-5") && !n.contains("mini") && !n.contains("nano") || n.contains("pro") {
        3.0
    } else if n.contains("sonnet") || n.contains("gpt-4.1") || n.contains("grok-4") {
        2.0
    } else if n.contains("haiku") || n.contains("mini") || n.contains("flash") || n.contains("nano") {
        1.0
    } else {
        1.5
    };
    1.0 + price + tier / 10.0
}

pub fn cheapness(m: &ModelSpec) -> f64 {
    if m.is_local() {
        return 0.0;
    }
    crate::llm::pricing::price_for(&m.provider, &m.model).map(|p| p.input + p.output).unwrap_or(1.0)
}

/// Input price in $/Mtok used to order the cost ladder. Local models are $0
/// and sit at the bottom; models without a price sit above every priced one
/// they could undercut only by name, so they are placed at 1.0.
pub fn input_price(m: &ModelSpec) -> f64 {
    if m.is_local() {
        return 0.0;
    }
    crate::llm::pricing::price_for(&m.provider, &m.model).map(|p| p.input).unwrap_or(1.0)
}

/// Same for a provider config: an explicit user price wins, then local = $0.
pub fn input_price_pc(pc: &crate::llm::ProviderConfig) -> f64 {
    if let Some(p) = pc.price_in {
        return p;
    }
    if matches!(pc.kind.as_str(), "ollama" | "lmstudio" | "vllm") {
        return 0.0;
    }
    crate::llm::pricing::price_for(&pc.kind, &pc.model).map(|p| p.input).unwrap_or(1.0)
}

pub fn label_pc(pc: &crate::llm::ProviderConfig) -> String {
    format!("{}/{}", pc.kind, pc.model)
}

/// Cheapest to strongest by input price (stable, so ties keep config order).
pub fn ladder_pc(pool: &[crate::llm::ProviderConfig]) -> Vec<crate::llm::ProviderConfig> {
    let mut v = pool.to_vec();
    v.sort_by(|a, b| input_price_pc(a).partial_cmp(&input_price_pc(b)).unwrap_or(std::cmp::Ordering::Equal));
    v
}

/// Which rung a worker on a `kind` task starts on: the cheapest rung with a
/// recorded verified success for this repo and kind, else the bottom rung;
/// then one rung up per failed verification, capped at the top.
pub fn pick_rung(labels: &[String], kind: &str, k: &crate::knowledge::Knowledge, failures: usize) -> usize {
    if labels.is_empty() {
        return 0;
    }
    // No success recorded on this repo: start where the global verified
    // outcomes (calibration + every project's ladder) say is cheapest per pass.
    let start = labels.iter().position(|l| k.has_verified(kind, l)).or_else(|| crate::models::router::global().and_then(|r| r.start_rung(labels, kind))).unwrap_or(0);
    (start + failures).min(labels.len() - 1)
}

/// The worker model for a task by the cost ladder (route = "auto").
pub fn pick_pc(ladder: &[crate::llm::ProviderConfig], kind: &str, k: &crate::knowledge::Knowledge, failures: usize) -> Option<crate::llm::ProviderConfig> {
    let labels: Vec<String> = ladder.iter().map(label_pc).collect();
    ladder.get(pick_rung(&labels, kind, k, failures)).cloned()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Router {
    pub roles: BTreeMap<String, ModelSpec>,
    pub auto: bool,
    pub pool: Vec<ModelSpec>,
    /// Lead model after escalation, if any.
    pub escalated: Option<ModelSpec>,
    /// Failed verifications in a row on the current lead model.
    pub fail_streak: u32,
}

impl Router {
    pub fn new(cfg: &Config, default_lead: ModelSpec) -> Router {
        let mut roles = BTreeMap::new();
        let lead = cfg.role("lead").unwrap_or(default_lead);
        roles.insert("lead".to_string(), lead.clone());
        for r in ["worker", "planner", "reviewer"] {
            if let Some(m) = cfg.role(r) {
                roles.insert(r.to_string(), m);
            }
        }
        let mut pool: Vec<ModelSpec> = roles.values().cloned().collect();
        pool.extend(cfg.models.pool.iter().filter_map(|s| ModelSpec::parse(s)));
        pool.sort();
        pool.dedup();
        let auto = match cfg.models.routing.as_deref() {
            Some("fixed") => false,
            Some(_) => true,
            None => pool.len() > 1,
        };
        Router { roles, auto, pool, escalated: None, fail_streak: 0 }
    }

    pub fn set(&mut self, role: &str, m: ModelSpec) {
        if role == "lead" {
            self.escalated = None;
            self.fail_streak = 0;
        }
        if !self.pool.contains(&m) {
            self.pool.push(m.clone());
        }
        self.roles.insert(role.to_string(), m);
    }

    fn strongest(&self) -> Option<ModelSpec> {
        self.pool.iter().max_by(|a, b| strength(a).partial_cmp(&strength(b)).unwrap_or(std::cmp::Ordering::Equal)).cloned()
    }

    pub fn lead(&self) -> ModelSpec {
        if let Some(e) = &self.escalated {
            return e.clone();
        }
        let configured = self.roles["lead"].clone();
        if self.auto {
            // An explicitly configured lead wins; auto only fills the gaps.
            return configured;
        }
        configured
    }

    /// Model for swarm workers.
    pub fn worker(&self, stats: &RouteStats) -> ModelSpec {
        if let Some(w) = self.roles.get("worker") {
            if !self.auto {
                return w.clone();
            }
        }
        if self.auto {
            let mut proven: Vec<&ModelSpec> = self.pool.iter().filter(|m| stats.passed_before(m)).collect();
            proven.sort_by(|a, b| cheapness(a).partial_cmp(&cheapness(b)).unwrap_or(std::cmp::Ordering::Equal));
            if let Some(m) = proven.first() {
                return (*m).clone();
            }
        }
        if self.auto && !self.roles.contains_key("worker") {
            // Not pinned: the model with the lowest verified cost per pass, if it is in the pool.
            if let Some(p) = crate::models::router::global().and_then(|r| r.pick("bug", None, None)) {
                let spec = p.route.spec();
                if self.pool.contains(&spec) {
                    return spec;
                }
            }
        }
        self.roles.get("worker").cloned().unwrap_or_else(|| self.lead())
    }

    /// route = "auto" unless the user pinned a worker model or set route = "fixed".
    pub fn route_auto(cfg: &Config) -> bool {
        match cfg.models.route.as_deref() {
            Some("fixed") => false,
            Some(_) => true,
            None => cfg.models.worker.is_none(),
        }
    }

    /// Worker model for one task on the cost ladder built from the pool.
    pub fn worker_for_task(&self, kind: &str, k: &crate::knowledge::Knowledge, failures: usize) -> ModelSpec {
        let mut pool = self.pool.clone();
        pool.sort_by(|a, b| input_price(a).partial_cmp(&input_price(b)).unwrap_or(std::cmp::Ordering::Equal));
        let labels: Vec<String> = pool.iter().map(|m| m.label()).collect();
        match pool.get(pick_rung(&labels, kind, k, failures)) {
            Some(m) => m.clone(),
            None => self.lead(),
        }
    }

    pub fn role(&self, role: &str, stats: &RouteStats) -> ModelSpec {
        match role {
            "lead" => self.lead(),
            "worker" => self.worker(stats),
            r => self.roles.get(r).cloned().unwrap_or_else(|| self.worker(stats)),
        }
    }

    /// Record a verification by the lead. Returns the model escalated to,
    /// when two failures in a row move the lead to a stronger model.
    pub fn note_lead_check(&mut self, ok: bool) -> Option<ModelSpec> {
        if ok {
            self.fail_streak = 0;
            return None;
        }
        self.fail_streak += 1;
        if self.fail_streak < 2 {
            return None;
        }
        let cur = self.lead();
        let s = strength(&cur);
        let next = self.pool.iter().filter(|m| strength(m) > s).min_by(|a, b| strength(a).partial_cmp(&strength(b)).unwrap_or(std::cmp::Ordering::Equal)).cloned();
        if let Some(n) = &next {
            self.escalated = Some(n.clone());
            self.fail_streak = 0;
        }
        next
    }

    pub fn describe(&self, stats: &RouteStats) -> String {
        let mut s = format!("routing {}\n", if self.auto { "auto" } else { "fixed" });
        for r in ["lead", "worker", "planner", "reviewer"] {
            s.push_str(&format!("{r:<9} {}\n", self.role(r, stats)));
        }
        if let Some(e) = &self.escalated {
            s.push_str(&format!("escalated to {e} after failed verifications\n"));
        }
        if self.pool.len() > 1 {
            s.push_str(&format!("pool     {}\n", self.pool.iter().map(|m| m.label()).collect::<Vec<_>>().join(", ")));
        }
        let _ = self.strongest();
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escalates_after_two_failures_and_routes_workers() {
        let cfg = Config::parse("[models]\nlead = \"anthropic/claude-sonnet-4-6\"\nworker = \"ollama/qwen3.5:9b\"\npool = [\"anthropic/claude-opus-5\"]\n").unwrap();
        let mut r = Router::new(&cfg, ModelSpec::new("ollama", "x"));
        assert!(r.auto);
        assert_eq!(r.lead().model, "claude-sonnet-4-6");
        assert!(r.note_lead_check(false).is_none());
        let up = r.note_lead_check(false).expect("escalates");
        assert_eq!(up.model, "claude-opus-5");
        assert_eq!(r.lead().model, "claude-opus-5");
        // Nothing stronger left: no further escalation.
        r.note_lead_check(false);
        assert!(r.note_lead_check(false).is_none());

        let dir = tempfile::tempdir().unwrap();
        let mut stats = RouteStats::open(dir.path(), dir.path());
        // No history: the configured worker.
        assert_eq!(r.worker(&stats).provider, "ollama");
        stats.note(&ModelSpec::new("anthropic", "claude-sonnet-4-6"), true);
        // auto: proven + cheapest. The local worker has no record, sonnet has one.
        assert_eq!(r.worker(&stats).model, "claude-sonnet-4-6");
        stats.note(&ModelSpec::new("ollama", "qwen3.5:9b"), true);
        assert_eq!(r.worker(&stats).provider, "ollama");
        let reread = RouteStats::open(dir.path(), dir.path());
        assert_eq!(reread.models.len(), 2);
    }

    #[test]
    fn fixed_routing() {
        let cfg = Config::parse("[models]\nlead = \"ollama/a:1b\"\nworker = \"ollama/b:2b\"\nrouting = \"fixed\"\n").unwrap();
        let r = Router::new(&cfg, ModelSpec::new("ollama", "x"));
        assert!(!r.auto);
        let stats = RouteStats::default();
        assert_eq!(r.worker(&stats).model, "b:2b");
        assert_eq!(r.role("planner", &stats).model, "b:2b");
    }
}
