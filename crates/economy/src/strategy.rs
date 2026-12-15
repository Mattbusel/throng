//! Strategies: a validated opportunity with a budget, scored only by the
//! ledger.
//!
//! Lifecycle (no human gate):
//! * `trial`: starts when the strategy is created. Its budget (all costs
//!   recorded in the ledger under its tag: model calls and spending) and its
//!   deadline run.
//! * `scaling`: realized net > 0 in the ledger **and** the scale gate passed.
//!   Budget doubles (more in hotter markets: [`scale_factor`]) and the
//!   deadline extends.
//! * `killed`: budget spent or deadline passed with realized net <= 0. Its
//!   unrouted steps are dropped.
//!
//! `awaiting_approval` is only read from state files of earlier versions and
//! starts at once.

use crate::discovery::Opportunity;
use crate::ledger::{fmt_usd, Ledger, Micros};
use crate::policy::Action;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    AwaitingApproval,
    Trial,
    Scaling,
    Killed,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Strategy {
    pub id: String,
    pub opportunity: String,
    pub title: String,
    /// Ledger attribution tag (Stripe metadata `strategy`, x402 channel).
    pub tag: String,
    pub phase: Phase,
    pub budget_usd: f64,
    pub budget_days: u64,
    pub created_at: u64,
    #[serde(default)]
    pub started_at: Option<u64>,
    #[serde(default)]
    pub deadline: Option<u64>,
    /// Realized net from the ledger at the last tick (micro-USD).
    pub realized_net: Micros,
    /// Model spend under its tag (micro-USD, positive).
    pub spent: Micros,
    pub plan: Vec<Step>,
    pub history: Vec<(u64, String)>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Step {
    pub action: Action,
    pub why: String,
    /// Approval record or job id once routed.
    #[serde(default)]
    pub routed: Option<String>,
    /// What execution did with it (state, reason code, detail, artifacts),
    /// copied from the job each tick so the node sees real results.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<serde_json::Value>,
}

/// The steps to enter an x402 category: build locally, expose the endpoint,
/// list it. Each goes through the policy and runs inside its limits. Prices
/// match the market median (no
/// undercutting, no free tier).
pub fn plan_x402(o: &Opportunity, identity: &str) -> Vec<Step> {
    let price = (o.price_usd * 10_000.0).round() / 10_000.0;
    let name = format!("{}-api", o.category);
    vec![
        Step {
            action: Action::LocalWork { description: format!("build and test an x402 endpoint for {} (same request shape as the market, USDC on Base, payTo our wallet)", o.category) },
            why: format!("demand: {}", o.demand),
            routed: None,
            outcome: None,
        },
        Step { action: Action::ExposeService { name: name.clone(), port: 443 }, why: "the endpoint must be reachable to be paid; uptime is the edge".into(), routed: None, outcome: None },
        Step {
            action: Action::PublishListing {
                platform: "x402".into(),
                title: format!("{} by {identity}", o.category),
                body: format!("Pay-per-call {} API over x402 (USDC on Base). ${price:.4} per call.", o.category),
                price_usd: Some(price.max(0.0001)),
            },
            why: format!("list it where the buyers already pay: {}", o.payment),
            routed: None,
            outcome: None,
        },
    ]
}

/// What the tick should do with a strategy given the ledger.
#[derive(Clone, Debug, PartialEq)]
pub enum Move {
    Stay,
    Start,
    Scale(String),
    Kill(String),
}

/// Pure decision from ledger numbers; `scale_ok` is the scale gate
/// (a throng decide record authorizing `scale:<id>` where available).
pub fn evaluate(s: &Strategy, net: Micros, spent: Micros, now: u64, scale_ok: bool) -> Move {
    match s.phase {
        Phase::Killed => Move::Stay,
        Phase::AwaitingApproval => Move::Start,
        Phase::Trial | Phase::Scaling => {
            let budget = (s.budget_usd * 1e6) as Micros;
            let over = spent >= budget || s.deadline.is_some_and(|d| now >= d);
            if net > 0 && s.phase == Phase::Trial {
                if scale_ok {
                    return Move::Scale(format!("realized net {} > 0 and the scale gate passed", fmt_usd(net)));
                }
                return Move::Stay;
            }
            if over && net <= 0 {
                return Move::Kill(format!("realized net {} <= 0 after spending {} of {} budget (deadline {:?})", fmt_usd(net), fmt_usd(spent), fmt_usd(budget), s.deadline));
            }
            if over && net > 0 && s.phase == Phase::Scaling && scale_ok {
                return Move::Scale(format!("realized net {} > 0 at the end of the scaled budget", fmt_usd(net)));
            }
            Move::Stay
        }
    }
}

impl Strategy {
    pub fn new(o: &Opportunity, budget_usd: f64, budget_days: u64, identity: &str, now: u64) -> Strategy {
        let id = format!("st-{}", o.id.trim_start_matches("op-"));
        Strategy {
            tag: id.clone(),
            id,
            opportunity: o.id.clone(),
            title: o.title.clone(),
            phase: Phase::Trial,
            budget_usd,
            budget_days,
            created_at: now,
            started_at: Some(now),
            deadline: Some(now + budget_days * 86_400),
            realized_net: 0,
            spent: 0,
            plan: plan_x402(o, identity),
            history: vec![(now, format!("created from {} ({})", o.id, o.demand))],
        }
    }

    pub fn apply(&mut self, m: &Move, now: u64) {
        self.apply_scaled(m, now, 2.0)
    }

    /// [`Strategy::apply`] with the budget multiplier of a scale-up.
    pub fn apply_scaled(&mut self, m: &Move, now: u64, factor: f64) {
        match m {
            Move::Stay => {}
            Move::Start => {
                self.phase = Phase::Trial;
                self.started_at = Some(now);
                self.deadline = Some(now + self.budget_days * 86_400);
                self.history.push((now, "trial started".into()));
            }
            Move::Scale(why) => {
                self.phase = Phase::Scaling;
                let f = if factor.is_finite() { factor.max(2.0) } else { 2.0 };
                self.budget_usd *= f;
                self.deadline = Some(now + self.budget_days * 86_400);
                self.history.push((now, format!("scaled x{f:.2}: {why}")));
            }
            Move::Kill(why) => {
                self.phase = Phase::Killed;
                self.history.push((now, format!("killed: {why}")));
            }
        }
    }

    /// Ledger numbers for this strategy: (realized net, model spend).
    pub fn measure(&self, ledger: &Ledger) -> (Micros, Micros) {
        self.measure_since(ledger, 0)
    }

    /// Realized net and costs under its tag, from entries at or after
    /// `epoch` only (the experiment start).
    pub fn measure_since(&self, ledger: &Ledger, epoch: u64) -> (Micros, Micros) {
        let s = ledger.summary_where(|e| e.ts >= epoch && e.strategy.as_deref() == Some(self.tag.as_str()));
        let t = s.by_strategy.get(&self.tag).cloned().unwrap_or_default();
        (t.net, -t.costs)
    }
}

/// The budget multiplier of a scale-up: 2 x (1 + bonus x the strategy's
/// heat percentile among the open strategies). The ledger decides whether a
/// strategy scales; measured demand only decides how much more it gets.
pub fn scale_factor(heat: f64, open_heats: &[f64], bonus: f64) -> f64 {
    let others: Vec<f64> = open_heats.iter().copied().filter(|h| h.is_finite()).collect();
    let pct = if others.len() <= 1 { 1.0 } else { others.iter().filter(|h| **h < heat).count() as f64 / (others.len() - 1) as f64 };
    2.0 * (1.0 + bonus.max(0.0) * pct.clamp(0.0, 1.0))
}

/// Open strategies in the order their work goes out: realized net from the
/// ledger first (positive, then zero, then negative), hotter markets first
/// among comparable results, then the oldest first.
pub fn priority_order(strategies: &[Strategy], heat: impl Fn(&str) -> f64) -> Vec<String> {
    let mut v: Vec<(&Strategy, f64)> = strategies.iter().filter(|s| s.phase != Phase::Killed).map(|s| (s, heat(&s.opportunity))).collect();
    let tier = |s: &Strategy| match s.realized_net {
        n if n > 0 => 0,
        0 => 1,
        _ => 2,
    };
    v.sort_by(|(a, ha), (b, hb)| tier(a).cmp(&tier(b)).then(hb.partial_cmp(ha).unwrap_or(std::cmp::Ordering::Equal)).then(a.created_at.cmp(&b.created_at)).then(a.id.cmp(&b.id)));
    v.into_iter().map(|(s, _)| s.id.clone()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn st(phase: Phase) -> Strategy {
        Strategy {
            id: "st-x".into(),
            opportunity: "op-x".into(),
            title: "t".into(),
            tag: "st-x".into(),
            phase,
            budget_usd: 1.0,
            budget_days: 30,
            created_at: 0,
            started_at: Some(0),
            deadline: Some(100),
            realized_net: 0,
            spent: 0,
            plan: vec![],
            history: vec![],
        }
    }

    #[test]
    fn trials_start_without_a_human() {
        assert_eq!(evaluate(&st(Phase::AwaitingApproval), 0, 0, 1, true), Move::Start);
    }

    #[test]
    fn kill_only_after_budget_or_deadline_with_no_net() {
        assert_eq!(evaluate(&st(Phase::Trial), 0, 500_000, 50, false), Move::Stay);
        assert!(matches!(evaluate(&st(Phase::Trial), 0, 1_000_000, 50, false), Move::Kill(_)));
        assert!(matches!(evaluate(&st(Phase::Trial), -5, 0, 100, false), Move::Kill(_)));
    }

    #[test]
    fn scale_needs_realized_net_and_the_gate() {
        assert_eq!(evaluate(&st(Phase::Trial), 1, 0, 50, false), Move::Stay);
        assert!(matches!(evaluate(&st(Phase::Trial), 1, 0, 50, true), Move::Scale(_)));
        assert!(!matches!(evaluate(&st(Phase::Trial), 0, 0, 50, true), Move::Scale(_)));
        // positive net is never killed, even over budget
        assert_eq!(evaluate(&st(Phase::Trial), 1, 5_000_000, 500, false), Move::Stay);
        let mut s = st(Phase::Trial);
        s.apply(&Move::Scale("x".into()), 10);
        assert_eq!((s.phase, s.budget_usd), (Phase::Scaling, 2.0));
        assert!(matches!(evaluate(&s, 0, 0, s.deadline.unwrap(), true), Move::Kill(_)));
    }

    #[test]
    fn hotter_markets_get_bigger_scale_ups_and_go_first_among_equals() {
        let heats = [1.0, 5.0, 9.0];
        assert_eq!(scale_factor(9.0, &heats, 1.0), 4.0);
        assert_eq!(scale_factor(1.0, &heats, 1.0), 2.0);
        assert_eq!(scale_factor(5.0, &heats, 1.0), 3.0);
        assert_eq!(scale_factor(5.0, &heats, 0.0), 2.0);
        assert_eq!(scale_factor(5.0, &[5.0], 1.0), 4.0);
        let mut s = st(Phase::Trial);
        s.apply_scaled(&Move::Scale("x".into()), 10, 3.0);
        assert_eq!(s.budget_usd, 3.0);
        s.apply_scaled(&Move::Scale("x".into()), 10, 0.5);
        assert_eq!(s.budget_usd, 6.0, "never less than doubling");

        let mk = |id: &str, net: i64, created: u64| {
            let mut s = st(Phase::Trial);
            s.id = id.into();
            s.opportunity = format!("op-{id}");
            s.realized_net = net;
            s.created_at = created;
            s
        };
        let mut killed = mk("dead", 0, 0);
        killed.phase = Phase::Killed;
        let list = vec![mk("cold", 0, 1), mk("hot", 0, 2), mk("earning-cold", 5, 3), mk("losing-hot", -1, 4), killed];
        let heat = |op: &str| match op {
            "op-hot" | "op-losing-hot" => 9.0,
            _ => 1.0,
        };
        assert_eq!(priority_order(&list, heat), vec!["earning-cold", "hot", "cold", "losing-hot"]);
    }

    #[test]
    fn plan_prices_are_positive_and_lint_clean() {
        let o = Opportunity {
            id: "op-x402-weather".into(),
            source: "x402-bazaar".into(),
            title: "t".into(),
            category: "weather".into(),
            url: String::new(),
            demand: "d".into(),
            payment: "p".into(),
            measurable: true,
            price_usd: 0.01,
            market_30d_usd: 1.0,
            sellers: 1,
            est_revenue_30d_usd: 1.0,
            est_cost_usd: 1.0,
            est_hours: 1.0,
            p_success: 0.5,
            net_per_usd: 0.0,
            net_per_hour: 0.0,
            incumbent: None,
            validation: None,
            rejected: None,
            discovered_at: 0,
            evidence: vec![],
            heat: Default::default(),
            payees: vec![],
        };
        let p = crate::policy::Policy::new(crate::policy::test_config());
        let plan = plan_x402(&o, "Tensorust LLC");
        assert!(p.evaluate(&plan[0].action, &Default::default()).is_allow());
        for s in &plan {
            assert!(p.evaluate(&s.action, &Default::default()).is_allow(), "{:?}", s.action);
        }
    }
}
