//! Strategies: a validated opportunity with a budget, scored only by the
//! ledger.
//!
//! Lifecycle (no human gate):
//! * `trial`: starts when the strategy is created. Its budget (all costs
//!   recorded in the ledger under its tag: model calls and spending) and its
//!   deadline run.
//! * `scaling`: realized net > 0 in the ledger **and** the scale gate passed.
//!   Budget doubles and the deadline extends.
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
                self.budget_usd *= 2.0;
                self.deadline = Some(now + self.budget_days * 86_400);
                self.history.push((now, format!("scaled: {why}")));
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
        };
        let p = crate::policy::Policy::new(crate::policy::test_config());
        let plan = plan_x402(&o, "Tensorust LLC");
        assert!(p.evaluate(&plan[0].action, &Default::default()).is_allow());
        for s in &plan {
            assert!(p.evaluate(&s.action, &Default::default()).is_allow(), "{:?}", s.action);
        }
    }
}
