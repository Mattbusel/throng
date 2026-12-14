//! One tick of the Economic Node. The router's crond runs `throng-economy
//! tick` every few minutes; each tick runs to completion and exits, and all
//! state lives in files under the node's home, written crash-safely:
//!
//! | file | content |
//! |---|---|
//! | `economy.toml` | config and policy |
//! | `ledger.jsonl` | the earnings ledger (hash chain) |
//! | `actions.jsonl` | every action decision, allowed or forbidden (hash chain) |
//! | `contacts.json` | recipient history (opt-outs are permanent) |
//! | `STOP` | the emergency stop (present: reads only) |
//! | `jobs.jsonl` | jobs for authorized workers (event log) |
//! | `state.json` | connector cursors, strategies, tick counters |
//! | `opportunities.json` | the last ranked discovery pass with evidence |
//! | `status.json` | what the status endpoint serves |
//! | `journal.log` | one line per tick |

use crate::actions::{authorize, is_stopped, ActionLog, Contacts};
use crate::config::Config;
use crate::connectors::{self, SyncReport};
use crate::coordinator::{Coordinator, FileCoordinator};
use crate::discovery::{self, Opportunity};
use crate::http::{CurlTransport, Http, Secret};
use crate::ledger::{from_usd, usd, Kind, Ledger, NewEntry, Totals};
use crate::policy::{Action, Ctx, Policy, Verdict};
use crate::strategy::{evaluate, Move, Phase, Strategy};
use crate::util::{now, read_json_or_default, rfc3339, write_json_atomic, Lock};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

pub const API_HOSTS: &[&str] = &["api.stripe.com", "api.apify.com", "api.cdp.coinbase.com", "api.github.com", "base-rpc.publicnode.com", "mainnet.base.org"];

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct State {
    pub ticks: u64,
    pub last_tick: u64,
    pub last_discovery: u64,
    pub cursors: BTreeMap<String, Value>,
    pub strategies: Vec<Strategy>,
    /// Ledger length and head after the last tick (tamper anchor).
    #[serde(default)]
    pub ledger_len: u64,
    #[serde(default)]
    pub ledger_head: String,
    /// Actions log length and head after the last tick (tamper anchor).
    #[serde(default)]
    pub actions_len: u64,
    #[serde(default)]
    pub actions_head: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct TickReport {
    pub at: String,
    pub sync: Vec<SyncReport>,
    pub discovery: Vec<String>,
    pub opportunities: usize,
    pub validated: usize,
    pub new_strategies: Vec<String>,
    pub moves: Vec<String>,
    pub stopped: bool,
    pub actions_taken: Vec<String>,
    pub forbidden: Vec<String>,
    pub jobs: Vec<String>,
    pub ledger: Totals,
}

#[derive(Clone, Debug, Default)]
pub struct TickOptions {
    pub force_discovery: bool,
    pub skip_discovery: bool,
    pub skip_sync: bool,
}

pub struct Node {
    pub home: PathBuf,
    pub cfg: Config,
    pub http: Http,
    /// The scale gate. Default: realized net > 0 is enough (cash spending is
    /// still bounded by the spendable balance). `throng economy` swaps in a
    /// throng decide gate.
    pub scale_gate: Box<dyn Fn(&Strategy) -> bool>,
}

impl Node {
    pub fn open(home: &Path) -> Result<Node> {
        let cfg = Config::load(home)?;
        let mut hosts: Vec<String> = API_HOSTS.iter().map(|s| s.to_string()).collect();
        if let Some(x) = &cfg.x402 {
            if let Ok((h, _)) = crate::http::https_host(&x.rpc_url) {
                hosts.push(h);
            }
        }
        let refs: Vec<&str> = hosts.iter().map(|s| s.as_str()).collect();
        let http = Http::new(Box::new(CurlTransport::default()), &refs);
        Ok(Node { home: home.to_path_buf(), cfg, http, scale_gate: Box::new(|_| true) })
    }

    pub fn path(&self, f: &str) -> PathBuf {
        self.home.join(f)
    }

    fn journal(&self, line: &str) {
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(self.path("journal.log")) {
            let _ = writeln!(f, "{} {line}", rfc3339(now()));
        }
    }

    fn sync(&self, state: &mut State, ledger: &mut Ledger, policy: &Policy) -> Vec<SyncReport> {
        let mut out = Vec::new();
        let allowed = |p: &str| policy.evaluate(&Action::ReadAccount { platform: p.into() }, &Ctx::default()).is_allow();
        if allowed("stripe") {
            for s in &self.cfg.stripe {
                let cur = state.cursors.entry(format!("stripe:{}", s.key_env)).or_insert_with(|| serde_json::json!({}));
                match Secret::from_env(&s.key_env) {
                    Some(k) => out.push(connectors::sync_stripe(&self.http, &k, ledger, cur)),
                    None => out.push(SyncReport { source: format!("stripe ({})", s.key_env), ok: false, note: Some(format!("{} is not set", s.key_env)), ..Default::default() }),
                }
            }
        }
        if let (Some(x), true) = (&self.cfg.x402, allowed("base")) {
            let cur = state.cursors.entry("x402:base".into()).or_insert_with(|| serde_json::json!({}));
            out.push(connectors::sync_x402(&self.http, x, ledger, cur));
        }
        if let (Some(a), true) = (&self.cfg.apify, allowed("apify")) {
            let cur = state.cursors.entry("apify:usage".into()).or_insert_with(|| serde_json::json!({}));
            out.push(connectors::sync_apify(&self.http, a, ledger, cur));
        }
        if !self.cfg.fixed_costs.is_empty() {
            out.push(connectors::sync_fixed(&self.cfg.fixed_costs, ledger, now()));
        }
        if let Some(d) = &self.cfg.throng_runs_dir {
            out.push(connectors::sync_throng_runs(d, ledger));
        }
        out
    }

    fn discover(&self, policy: &Policy, prev: &[Opportunity], notes: &mut Vec<String>) -> Vec<Opportunity> {
        let d = &self.cfg.discovery;
        let mut ops: Vec<Opportunity> = Vec::new();
        let may = |platform: &str, url: &str| policy.evaluate(&Action::FetchPublic { platform: platform.into(), url: url.into() }, &Ctx::default());
        let mut run = |platform: &str, url: &str, f: &dyn Fn() -> Result<(Vec<Opportunity>, String)>| match may(platform, url) {
            Verdict::Allow => match f() {
                Ok((o, n)) => {
                    notes.push(n);
                    ops.extend(o);
                }
                Err(e) => notes.push(format!("{platform}: discovery failed: {e:#}")),
            },
            v => notes.push(format!("{platform}: not read ({v:?})")),
        };
        if d.x402_pages > 0 {
            run("x402", discovery::BAZAAR, &|| discovery::discover_x402(&self.http, d.x402_pages));
        }
        if d.apify_pages > 0 {
            run("apify", "https://api.apify.com/v2/store", &|| discovery::discover_apify(&self.http, d.apify_pages));
        }
        if d.bounties {
            run("github", "https://api.github.com/search/issues", &|| discovery::discover_bounties(&self.http));
        }
        // keep fresh validations (< 24 h) from the previous pass
        for o in &mut ops {
            if let Some(p) = prev.iter().find(|p| p.id == o.id) {
                if p.validation.as_ref().is_some_and(|v| now().saturating_sub(v.at) < 86_400) {
                    o.validation = p.validation.clone();
                    o.rejected = p.rejected.clone().or(o.rejected.take());
                    o.est_revenue_30d_usd = o.est_revenue_30d_usd.max(p.est_revenue_30d_usd);
                    o.p_success = p.p_success;
                    o.score();
                }
            }
        }
        discovery::rank(&mut ops);
        if let Some(x) = &self.cfg.x402 {
            let mut done = 0;
            for o in ops.iter_mut() {
                if done >= d.validate_top {
                    break;
                }
                if o.source != "x402-bazaar" || o.validation.is_some() || o.rejected.is_some() || o.category == "other" {
                    continue;
                }
                done += 1;
                if let Err(e) = discovery::validate_x402(&self.http, &x.rpc_url, d.validate_blocks, o) {
                    notes.push(format!("validate {}: {e:#}", o.id));
                }
            }
            notes.push(format!("validated {done} x402 categories on-chain"));
        }
        discovery::rank(&mut ops);
        ops
    }

    pub fn tick(&mut self, opts: &TickOptions) -> Result<TickReport> {
        let _lock = Lock::acquire(&self.path("tick.lock"), 1800)?;
        let t = now();
        let policy = Policy::new(self.cfg.policy.clone());
        let mut state: State = read_json_or_default(&self.path("state.json"))?;
        let mut ledger = Ledger::open(&self.path("ledger.jsonl"))?;
        ledger.check_anchor(state.ledger_len, &state.ledger_head)?;
        if ledger.repaired_bytes > 0 {
            self.journal(&format!("ledger: cut a torn tail of {} bytes", ledger.repaired_bytes));
        }
        let mut log = ActionLog::open(&self.path("actions.jsonl"))?;
        log.check_anchor(state.actions_len, &state.actions_head)?;
        let mut contacts = Contacts::load(&self.home)?;
        let mut coord = FileCoordinator::open(&self.path("jobs.jsonl"))?;
        let mut rep = TickReport { at: rfc3339(t), stopped: is_stopped(&self.home), ..Default::default() };

        // 1. the ledger (reads run even when stopped)
        if !opts.skip_sync {
            rep.sync = self.sync(&mut state, &mut ledger, &policy);
        }
        record_seed(&mut ledger, self.cfg.policy.seed_capital_usd)?;
        state.ledger_len = ledger.entries().len() as u64;
        state.ledger_head = ledger.head().to_string();
        write_json_atomic(&self.path("state.json"), &state)?;

        // 2. strategies move only on ledger numbers
        for s in state.strategies.iter_mut() {
            let (net, spent) = s.measure(&ledger);
            s.realized_net = net;
            s.spent = spent;
            let gate = (self.scale_gate)(s);
            let m = evaluate(s, net, spent, t, gate);
            if m != Move::Stay {
                rep.moves.push(format!("{}: {m:?}", s.id));
                s.apply(&m, t);
            }
        }

        // 3. discovery
        let prev: Vec<Opportunity> = read_json_or_default(&self.path("opportunities.json"))?;
        let due = t.saturating_sub(state.last_discovery) >= self.cfg.discovery.every_hours * 3600;
        let ops = if !opts.skip_discovery && (due || opts.force_discovery) {
            let ops = self.discover(&policy, &prev, &mut rep.discovery);
            write_json_atomic(&self.path("opportunities.json"), &ops)?;
            state.last_discovery = t;
            ops
        } else {
            prev
        };
        rep.opportunities = ops.len();
        rep.validated = ops.iter().filter(|o| o.validated()).count();

        // 4. new strategies from validated, measurable opportunities
        let active = state.strategies.iter().filter(|s| s.phase != Phase::Killed).count();
        let mut room = if rep.stopped { 0 } else { self.cfg.strategy.max_active.saturating_sub(active) };
        for o in ops.iter().filter(|o| o.measurable && o.validated() && o.rejected.is_none() && o.net_per_usd > 0.0) {
            if room == 0 {
                break;
            }
            if state.strategies.iter().any(|s| s.opportunity == o.id) {
                continue;
            }
            let s = Strategy::new(o, self.cfg.strategy.budget_usd, self.cfg.strategy.budget_days, &self.cfg.policy.identity, t);
            rep.new_strategies.push(s.id.clone());
            state.strategies.push(s);
            room -= 1;
        }

        // 5. every unrouted step goes through the policy and, if allowed, to a worker
        if !rep.stopped {
            for s in state.strategies.iter_mut().filter(|s| s.phase != Phase::Killed) {
                for step in s.plan.iter_mut().filter(|st| st.routed.is_none()) {
                    let out = take_action(&self.home, &policy, &mut ledger, &mut log, &mut contacts, &mut coord, Some(&s.id), step.action.clone(), &step.why, s.budget_usd)?;
                    match out {
                        Ok(job) => {
                            rep.actions_taken.push(format!("{}: {} -> {job}", s.id, step.action.kind()));
                            rep.jobs.push(job.clone());
                            step.routed = Some(job);
                        }
                        Err(why) => {
                            rep.forbidden.push(format!("{}: {why}", s.id));
                            step.routed = Some(format!("forbidden: {why}"));
                        }
                    }
                }
            }
        }

        rep.ledger = ledger.summary(None).all;
        state.ticks += 1;
        state.last_tick = t;
        state.ledger_len = ledger.entries().len() as u64;
        state.ledger_head = ledger.head().to_string();
        state.actions_len = log.records().len() as u64;
        state.actions_head = log.head().to_string();
        write_json_atomic(&self.path("state.json"), &state)?;
        let ctx = build_ctx(&self.home, &policy, &ledger, &log, &contacts, t);
        write_json_atomic(&self.path("status.json"), &status_of(&self.home, &state, &ledger, &log, &ctx, &policy, &ops, &rep))?;
        self.journal(&format!(
            "tick {}: {}sync {}/{} ok, {} opportunities ({} validated), {} new strategies, {} actions taken, {} forbidden",
            state.ticks,
            if rep.stopped { "STOPPED (reads only), " } else { "" },
            rep.sync.iter().filter(|r| r.ok).count(),
            rep.sync.len(),
            rep.opportunities,
            rep.validated,
            rep.new_strategies.len(),
            rep.actions_taken.len(),
            rep.forbidden.len()
        ));
        Ok(rep)
    }
}

/// Seed capital from the config, as owner contributions in the ledger
/// (deltas, so raising it later adds the difference). Never earnings.
pub fn record_seed(ledger: &mut Ledger, seed_usd: f64) -> Result<()> {
    let want = from_usd(seed_usd.max(0.0));
    let have = ledger.summary(None).all.contributions;
    if want > have {
        ledger.append(NewEntry::usd(now(), "owner:seed", &format!("seed@{want}"), Kind::Contribution, want - have, true, "policy.seed_capital_usd"))?;
    }
    Ok(())
}

/// The moment the policy judges an action in: stop flag, model spend,
/// realized net, spending so far, seed capital, messages and contacts.
pub fn build_ctx(home: &Path, _policy: &Policy, ledger: &Ledger, log: &ActionLog, contacts: &Contacts, t: u64) -> Ctx {
    let s = ledger.summary(None);
    let mut strategy_spent_usd = BTreeMap::new();
    let mut reinvested = 0i64;
    for e in ledger.entries().iter().filter(|e| e.kind == Kind::Cost && e.source == "spend:node") {
        reinvested -= e.amount;
        *strategy_spent_usd.entry(e.strategy.clone().unwrap_or_else(|| "(none)".into())).or_insert(0.0) += usd(-e.amount);
    }
    Ctx {
        stopped: is_stopped(home),
        model_spent_today_usd: usd(ledger.spent_on_day("model:", t)),
        realized_net_usd: usd(s.all.net),
        reinvested_usd: usd(reinvested),
        seed_usd: usd(s.all.contributions),
        spent_today_usd: usd(ledger.spent_on_day("spend:", t)),
        strategy_spent_usd,
        messages_today: log.messages_on_day(t),
        contacts: contacts.0.clone(),
    }
}

/// Judge one action and, if allowed, run it: submit it as a job, record its
/// side effects (spending goes into the ledger at once as a cost; a message
/// marks the recipient as contacted) and log the decision either way.
/// Returns the job id, or the reason it was forbidden.
#[allow(clippy::too_many_arguments)]
pub fn take_action(
    home: &Path,
    policy: &Policy,
    ledger: &mut Ledger,
    log: &mut ActionLog,
    contacts: &mut Contacts,
    coord: &mut dyn Coordinator,
    strategy: Option<&str>,
    action: Action,
    why: &str,
    budget_usd: f64,
) -> Result<std::result::Result<String, String>> {
    let t = now();
    let ctx = build_ctx(home, policy, ledger, log, contacts, t);
    match authorize(policy, action.clone(), &ctx) {
        Ok(c) => {
            let job = coord.submit(&c, strategy, budget_usd)?;
            match &action {
                Action::Spend { usd: amount, platform, strategy: st, .. } => {
                    let tag = strategy.map(String::from).or_else(|| st.clone());
                    ledger.append(NewEntry::usd(t, "spend:node", &job, Kind::Cost, -from_usd(*amount), true, &format!("{platform} via {job}")).tagged(tag))?;
                }
                Action::SendMessage { to, .. } => {
                    for who in to {
                        contacts.sent(who, t);
                    }
                    contacts.save(home)?;
                }
                _ => {}
            }
            log.append(strategy, action, Verdict::Allow, why, c.limits().clone(), Some(job.clone()))?;
            Ok(Ok(job))
        }
        Err(reason) => {
            log.append(strategy, action, Verdict::Forbid(reason.clone()), why, Value::Null, None)?;
            Ok(Err(reason))
        }
    }
}

/// The status document: ledger totals, spendable balance, connector health,
/// strategies, recent actions and the top opportunities. No secrets.
#[allow(clippy::too_many_arguments)]
pub fn status_of(home: &Path, state: &State, ledger: &Ledger, log: &ActionLog, ctx: &Ctx, policy: &Policy, ops: &[Opportunity], rep: &TickReport) -> Value {
    let s = ledger.summary(None);
    let recent: Vec<&crate::actions::Record> = log.records().iter().rev().take(20).collect();
    serde_json::json!({
        "home": home.display().to_string(),
        "generated_at": rfc3339(now()),
        "stopped": ctx.stopped,
        "ticks": state.ticks,
        "last_tick": rfc3339(state.last_tick),
        "ledger": {"totals": s.all, "by_source": s.by_source, "by_strategy": s.by_strategy, "entries": ledger.entries().len(), "head": ledger.head()},
        "spendable_usd": ctx.reinvest_room(policy.cfg.reinvest_share),
        "connectors": rep.sync,
        "strategies": state.strategies.iter().map(|s| serde_json::json!({"id": s.id, "phase": s.phase, "title": s.title, "realized_net": s.realized_net, "spent": s.spent, "budget_usd": s.budget_usd, "deadline": s.deadline.map(rfc3339)})).collect::<Vec<_>>(),
        "actions": {"total": log.records().len(), "head": log.head(), "recent": recent.iter().map(|r| serde_json::json!({"seq": r.seq, "ts": rfc3339(r.ts), "strategy": r.strategy, "kind": r.action.kind(), "verdict": r.verdict, "job": r.job})).collect::<Vec<_>>()},
        "opportunities_top": ops.iter().take(10).map(|o| serde_json::json!({"id": o.id, "title": o.title, "measurable": o.measurable, "validated": o.validated(), "rejected": o.rejected, "net_per_usd": o.net_per_usd, "net_per_hour": o.net_per_hour, "demand": o.demand})).collect::<Vec<_>>(),
    })
}

/// Status from the files alone (no network): for the CLI and the CGI endpoint.
pub fn read_status(home: &Path) -> Result<Value> {
    match std::fs::read(home.join("status.json")) {
        Ok(b) => Ok(serde_json::from_slice(&b)?),
        Err(_) => Ok(serde_json::json!({"home": home.display().to_string(), "ticks": 0, "note": "no tick has run yet"})),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::actions::stop;
    use crate::policy::{test_config, Channel};

    struct Env {
        _d: tempfile::TempDir,
        home: PathBuf,
        policy: Policy,
        ledger: Ledger,
        log: ActionLog,
        contacts: Contacts,
        coord: FileCoordinator,
    }

    fn env(seed: f64) -> Env {
        let d = tempfile::tempdir().unwrap();
        let home = d.path().to_path_buf();
        let mut cfg = test_config();
        cfg.seed_capital_usd = seed;
        let mut ledger = Ledger::open(&home.join("ledger.jsonl")).unwrap();
        record_seed(&mut ledger, seed).unwrap();
        Env {
            log: ActionLog::open(&home.join("actions.jsonl")).unwrap(),
            contacts: Contacts::default(),
            coord: FileCoordinator::open(&home.join("jobs.jsonl")).unwrap(),
            policy: Policy::new(cfg),
            ledger,
            home,
            _d: d,
        }
    }

    impl Env {
        fn act(&mut self, a: Action) -> std::result::Result<String, String> {
            take_action(&self.home, &self.policy, &mut self.ledger, &mut self.log, &mut self.contacts, &mut self.coord, Some("s1"), a, "test", 1.0).unwrap()
        }
    }

    fn spend(usd: f64) -> Action {
        Action::Spend { platform: "apify".into(), usd, purpose: "compute".into(), strategy: Some("s1".into()) }
    }
    fn email(to: &str) -> Action {
        Action::SendMessage {
            channel: Channel::Email,
            platform: "email".into(),
            to: vec![to.into()],
            body: "We built an API for this. Tensorust LLC, 1 Test St, Testville. Reply STOP to opt out.".into(),
            as_identity: "Tensorust LLC".into(),
        }
    }

    #[test]
    fn no_balance_no_cash() {
        let mut e = env(0.0);
        assert!(e.act(spend(0.01)).is_err());
        assert_eq!(e.ledger.summary(None).all.costs, 0);
        assert!(!e.log.records()[0].verdict.is_allow(), "the refusal is logged");
    }

    #[test]
    fn seed_capital_is_spent_down_and_never_profit() {
        let mut e = env(50.0);
        assert_eq!(e.ledger.summary(None).all.net, 0, "seed is not earnings");
        assert!(e.act(spend(30.0)).is_ok());
        assert!(e.act(spend(20.0)).is_ok());
        assert!(e.act(spend(0.01)).is_err(), "seed used up");
        let s = e.ledger.summary(None);
        assert_eq!(s.all.costs, -50_000_000);
        assert_eq!(s.all.net, -50_000_000);
        assert_eq!(s.all.contributions, 50_000_000);
        // earned money becomes spendable
        e.ledger.append(NewEntry::usd(now(), "stripe:t", "ch1", Kind::Income, 5_000_000, true, "t")).unwrap();
        assert!(e.act(spend(6.0)).is_err());
        assert!(e.act(spend(5.0)).is_ok());
    }

    #[test]
    fn outward_actions_run_and_are_logged_with_limits() {
        let mut e = env(0.0);
        for a in [
            Action::CreateAccount { platform: "x402".into() },
            Action::AcceptTerms { platform: "x402".into(), document: "Bazaar terms".into() },
            Action::ExposeService { name: "geo-api".into(), port: 443 },
            Action::PublishListing { platform: "x402".into(), title: "geo API".into(), body: "Pay per call.".into(), price_usd: Some(0.005) },
            Action::Deliver { buyer: "b".into(), item: "dataset".into(), paid: true },
            email("buyer@example.com"),
        ] {
            assert!(e.act(a.clone()).is_ok(), "{a:?}");
        }
        assert_eq!(e.log.records().len(), 6);
        assert!(e.log.records().iter().all(|r| r.verdict.is_allow() && r.job.is_some() && r.limits.is_object()));
        assert_eq!(e.coord.jobs().count(), 6);
        // one unsolicited message per recipient
        assert!(e.act(email("Buyer@Example.com")).is_err());
        e.contacts.replied("buyer@example.com");
        assert!(e.act(email("buyer@example.com")).is_ok());
        e.contacts.opt_out("buyer@example.com");
        assert!(e.act(email("buyer@example.com")).is_err());
    }

    #[test]
    fn forbids_hold_and_stop_blocks_everything_but_reads() {
        let mut e = env(100.0);
        assert!(e.act(Action::MoveMoney { from: "stripe".into(), to: "wallet:base:0xdead".into(), usd: 1.0 }).is_err());
        assert!(e.act(Action::MoveMoney { from: "stripe".into(), to: "wallet:base:0x5f2daba9ea8b95d86195412a24f3ab0168791696".into(), usd: 1.0 }).is_ok());
        assert!(e.act(Action::Deliver { buyer: "b".into(), item: "i".into(), paid: false }).is_err());
        stop(&e.home, "test").unwrap();
        assert!(e.act(spend(1.0)).is_err());
        assert!(e.act(Action::ReadAccount { platform: "stripe".into() }).is_ok());
    }
}
