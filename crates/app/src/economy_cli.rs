//! `throng economy`: the Economic Node (docs/economy.md), with throng decide
//! as the scale gate.
//!
//! The standalone router binary (`throng-economy`) scales on realized net > 0
//! alone. Here a strategy scales only when a replayable `throng decide`
//! record (slug `economy`, under the node home) adopts it over the `hold`
//! arm, from one evidence row per completed UTC day of realized net read
//! from the ledger.

use anyhow::Result;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use throng_economy::cli::{run_with, Common, EconomyCmd};
use throng_economy::ledger::{usd, Ledger};
use throng_economy::strategy::Strategy;
use throng_economy::util::day;
use throng_harness::decide::{self, evidence, Candidate, Metric, MetricKind, Origin, Params, Spec};

pub const SLUG: &str = "economy";
pub const HOLD: &str = "hold";

pub fn run(common: Common, cmd: EconomyCmd) -> Result<i32> {
    run_with(&common, cmd, |mut node| {
        let home = node.home.clone();
        node.scale_gate = Box::new(move |s| match decide_gate(&home, s) {
            Ok(ok) => ok,
            Err(e) => {
                eprintln!("economy: decide gate for {}: {e:#}", s.id);
                false
            }
        });
        node
    })
}

fn ensure_spec(home: &Path) -> Result<()> {
    if decide::load_spec(home, SLUG).is_ok() {
        return Ok(());
    }
    let spec = Spec {
        objective: "maximize realized net earnings per day (settled income minus refunds, fees and attributable costs, from the economy ledger)".into(),
        utility: "net_usd".into(),
        incumbent: HOLD.into(),
        metrics: vec![Metric { name: "net_usd".into(), kind: MetricKind::Continuous }],
        constraints: vec![],
        params: Params { min_trials: 7, ..Params::default() },
    };
    decide::init(home, SLUG, &spec)?;
    Ok(())
}

fn ensure_arm(home: &Path, arm: &str, description: &str, tags: Vec<String>) -> Result<()> {
    if decide::candidates(home, SLUG)?.iter().any(|c| c.arm == arm) {
        return Ok(());
    }
    let c = Candidate { arm: arm.into(), description: description.into(), origin: Origin::Throng, tags, added_at: now_ms() };
    decide::add_arm(home, SLUG, &c)
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// Append one row per completed day since the strategy started (its net, and
/// `hold` = 0 for the same day), run decide, and check `scale:<id>`.
pub fn decide_gate(home: &Path, s: &Strategy) -> Result<bool> {
    let Some(start) = s.started_at else { return Ok(false) };
    ensure_spec(home)?;
    ensure_arm(home, HOLD, "do nothing: realized net 0", vec![])?;
    ensure_arm(home, &s.id, &s.title, vec![format!("scale:{}", s.id)])?;
    let ledger = Ledger::open(&home.join("ledger.jsonl"))?;
    let daily = ledger.daily_net(Some(&s.tag));
    let have: BTreeSet<(String, String)> = evidence::read(home, SLUG)?.rows.into_iter().map(|r| (r.arm, r.task)).collect();
    let today = day(throng_economy::util::now());
    let mut rows = Vec::new();
    let mut d = start - start % 86_400;
    while day(d) < today {
        let task = day(d);
        for (arm, v) in [(s.id.as_str(), usd(*daily.get(&task).unwrap_or(&0))), (HOLD, 0.0)] {
            if have.contains(&(arm.to_string(), task.clone())) {
                continue;
            }
            rows.push(evidence::NewRow {
                arm: arm.into(),
                task: task.clone(),
                kind: evidence::Kind::Measurement,
                metrics: BTreeMap::from([("net_usd".to_string(), v)]),
                producer: "throng-economy ledger".into(),
                file: "ledger.jsonl".into(),
                command: format!("throng economy ledger --since {task} --json"),
                commit: ledger.head().to_string(),
                rescore_command: None,
                ts: None,
            });
        }
        d += 86_400;
    }
    if !rows.is_empty() {
        evidence::append_all(home, SLUG, rows)?;
    }
    let rec = decide::run(home, SLUG)?;
    Ok(decide::gate::check(home, SLUG, &rec.id, &format!("scale:{}", s.id)).is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use throng_economy::ledger::{Kind, NewEntry};
    use throng_economy::strategy::Phase;

    fn strategy(id: &str, started: u64) -> Strategy {
        Strategy {
            id: id.into(),
            opportunity: format!("op-{id}"),
            title: id.into(),
            tag: id.into(),
            phase: Phase::Trial,
            budget_usd: 1.0,
            budget_days: 30,
            created_at: started,
            started_at: Some(started),
            deadline: Some(started + 30 * 86_400),
            realized_net: 0,
            spent: 0,
            plan: vec![],
            history: vec![],
        }
    }

    #[test]
    fn decide_gate_scales_only_on_realized_daily_net() {
        let d = tempfile::tempdir().unwrap();
        let home = d.path();
        let now = throng_economy::util::now();
        let start = now - 10 * 86_400;
        {
            let mut l = Ledger::open(&home.join("ledger.jsonl")).unwrap();
            for k in 0..10 {
                let ts = start + k * 86_400 + 60;
                l.append(NewEntry::usd(ts, "stripe:t", &format!("ch{k}"), Kind::Income, 1_000_000, true, "test").tagged(Some("st-earns".into()))).unwrap();
            }
        }
        assert!(decide_gate(home, &strategy("st-earns", start)).unwrap(), "ten days of positive net should be adopted");
        assert!(!decide_gate(home, &strategy("st-idle", start)).unwrap(), "zero net must not scale");
        assert!(!decide_gate(home, &Strategy { started_at: None, ..strategy("st-new", start) }).unwrap());
        // the record replays and the gate CLI agrees
        let rec = decide::records(home, SLUG).unwrap().pop().unwrap();
        assert!(decide::gate::check(home, SLUG, &rec.id, "scale:st-idle").is_err());
    }
}
