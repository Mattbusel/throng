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
pub use crate::discovery::Proposal;
use crate::discovery::{self, Opportunity};
use crate::executor::Executor;
use crate::http::{CurlTransport, Http, Secret};
use crate::ledger::{from_usd, usd, Entry, Kind, Ledger, NewEntry, Totals};
use crate::policy::{Action, Ctx, Policy, Verdict};
use crate::strategy::{evaluate, Move, Phase, Strategy};
use crate::util::{now, parse_rfc3339, read_json_or_default, rfc3339, write_json_atomic, Lock};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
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
    /// Experiment start when `economy.toml` sets none: the first tick that
    /// knew about epochs (unix seconds).
    #[serde(default)]
    pub epoch: u64,
    /// Lines of `inbox.jsonl` already taken in.
    #[serde(default)]
    pub inbox_read: u64,
    /// Lines of the gateway's opt-out file already applied.
    #[serde(default)]
    pub optouts_read: u64,
}

/// Append proposals to the node's opportunity inbox (`inbox.jsonl`). The
/// next tick takes them in and judges them by the node's own rules.
pub fn inbox_append(home: &Path, proposals: &[discovery::Proposal]) -> Result<usize> {
    if proposals.is_empty() {
        return Ok(0);
    }
    std::fs::create_dir_all(home)?;
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(home.join("inbox.jsonl"))?;
    for p in proposals {
        let mut p = p.clone();
        if p.received_at == 0 {
            p.received_at = now();
        }
        writeln!(f, "{}", serde_json::to_string(&p)?)?;
    }
    f.sync_data()?;
    Ok(proposals.len())
}

/// What counts as the node's own: entries at or after the epoch that its
/// strategies earned or spent, its own model calls and its own spending.
/// Owner seed capital is spendable (never net). Everything else in the
/// ledger is company money shown for context only.
#[derive(Clone, Debug, Default)]
pub struct Attribution {
    pub epoch: u64,
    pub tags: BTreeSet<String>,
}

impl Attribution {
    pub fn of(cfg: &Config, state: &State, fallback: u64) -> Attribution {
        let epoch = cfg.epoch.as_deref().and_then(parse_rfc3339).or((state.epoch > 0).then_some(state.epoch)).unwrap_or(fallback);
        Attribution { epoch, tags: state.strategies.iter().map(|s| s.tag.clone()).collect() }
    }

    /// From the files in the home (for the CLI).
    pub fn load(home: &Path) -> Attribution {
        let cfg = Config::load(home).unwrap_or_default();
        let st: State = read_json_or_default(&home.join("state.json")).unwrap_or_default();
        // before the first tick that sets the epoch: the last tick (a node
        // upgraded from an earlier version), or 0 for a fresh home
        let fallback = st.last_tick;
        Attribution::of(&cfg, &st, fallback)
    }

    pub fn owns(&self, e: &Entry) -> bool {
        if e.kind == Kind::Contribution {
            return e.source == "owner:seed";
        }
        if e.ts < self.epoch {
            return false;
        }
        e.source == "spend:node" || e.source.starts_with("model:") || e.strategy.as_deref().is_some_and(|t| self.tags.contains(t))
    }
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
    /// Executor notes: dispatches, outcomes, failures with reasons.
    #[serde(default)]
    pub executor: Vec<String>,
    /// Company ledger totals, all time (context only).
    pub ledger: Totals,
    /// Earned and spent by the node itself since the epoch (the score).
    #[serde(default)]
    pub earned: Totals,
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
            // the node's operations wallet (when its spending instrument is on) is
            // one of our wallets: transfers between it and the owner's are not income,
            // and the share of x402 income routed to it is read from it
            let ops = self.cfg.executor.spend.enabled.then(|| crate::spend::load_key(&self.cfg.executor.spend.key_file).ok().map(|k| crate::spend::address_of(&k))).flatten();
            let mut x = x.clone();
            if let Some(o) = &ops {
                x.own_wallets.push(o.clone());
            }
            let cur = state.cursors.entry("x402:base".into()).or_insert_with(|| serde_json::json!({}));
            out.push(connectors::sync_x402(&self.http, &x, ledger, cur));
            if let Some(o) = ops {
                let mut y = x.clone();
                y.own_wallets.retain(|w| !w.eq_ignore_ascii_case(&o));
                y.own_wallets.push(x.wallet.clone());
                y.wallet = o;
                y.lookback_days = 1;
                let cur = state.cursors.entry("x402:ops".into()).or_insert_with(|| serde_json::json!({}));
                let mut r = connectors::sync_x402(&self.http, &y, ledger, cur);
                r.source = "x402:base (ops wallet)".into();
                out.push(r);
            }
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
        let rk = &d.ranking;
        let mut ops: Vec<Opportunity> = Vec::new();
        let may = |platform: &str, url: &str| policy.evaluate(&Action::FetchPublic { platform: platform.into(), url: url.into() }, &Ctx::default());
        let mut market: Vec<discovery::Resource> = read_json_or_default(&self.path("market.json")).unwrap_or_default();
        if d.x402_pages > 0 {
            match may("x402", discovery::BAZAAR) {
                Verdict::Allow => match discovery::discover_x402(&self.http, d.x402_pages) {
                    Ok((o, rs, n)) => {
                        notes.push(n);
                        ops.extend(o);
                        // the market data proposals find their incumbents in (paid resources only)
                        market = rs
                            .into_iter()
                            .filter(|r| r.calls_30d > 0.0 && r.price_usd > 0.0)
                            .map(|mut r| {
                                r.description = r.description.chars().take(200).collect();
                                r
                            })
                            .collect();
                        if let Err(e) = write_json_atomic(&self.path("market.json"), &market) {
                            notes.push(format!("market.json: {e:#}"));
                        }
                    }
                    Err(e) => notes.push(format!("x402: discovery failed: {e:#}")),
                },
                v => notes.push(format!("x402: not read ({v:?})")),
            }
        }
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
        if d.apify_pages > 0 {
            run("apify", "https://api.apify.com/v2/store", &|| discovery::discover_apify(&self.http, d.apify_pages));
        }
        if d.bounties {
            run("github", "https://api.github.com/search/issues", &|| discovery::discover_bounties(&self.http));
        }
        // keep fresh validations and on-chain demand (< 24 h) from the previous pass
        for o in &mut ops {
            if let Some(p) = prev.iter().find(|p| p.id == o.id) {
                if p.validation.as_ref().is_some_and(|v| now().saturating_sub(v.at) < 86_400) {
                    o.validation = p.validation.clone();
                    o.rejected = p.rejected.clone().or(o.rejected.take());
                    o.est_revenue_30d_usd = o.est_revenue_30d_usd.max(p.est_revenue_30d_usd);
                    o.p_success = p.p_success;
                    o.score();
                }
                if p.heat.onchain.as_ref().is_some_and(|c| now().saturating_sub(c.at) < 86_400) {
                    o.heat.onchain = p.heat.onchain.clone();
                }
            }
        }
        // proposals stay until they are judged; the connectors do not re-find them.
        // One that named no checkable incumbent gets one from the market data.
        for p in prev.iter().filter(|p| p.source == "proposal") {
            if !ops.iter().any(|o| o.id == p.id) {
                let mut p = p.clone();
                if let Some(n) = discovery::adopt_incumbent(&mut p, &market, now(), rk.onchain_payees) {
                    notes.push(format!("{}: {n}", p.id));
                }
                ops.push(p);
            }
        }
        discovery::rank(&mut ops, rk);
        if let Some(x) = &self.cfg.x402 {
            let base_ok = may("base", &x.rpc_url).is_allow();
            let (mut done, mut measured) = (0, 0);
            for o in ops.iter_mut() {
                if done >= d.validate_top || !base_ok {
                    break;
                }
                let proposal = o.source == "proposal" && o.incumbent.is_some();
                if !(o.source == "x402-bazaar" || proposal) || o.rejected.is_some() || (o.category == "other" && !proposal) {
                    continue;
                }
                if o.validation.is_none() {
                    done += 1;
                    if let Err(e) = discovery::validate_x402(&self.http, &x.rpc_url, d.validate_blocks, o) {
                        notes.push(format!("validate {}: {e:#}", o.id));
                    }
                }
                // demand now: payments to the market's top payees over the window
                if o.validated() && o.heat.onchain.is_none() && rk.demand() {
                    let payees: Vec<String> = o.payees.iter().filter(|p| !p.eq_ignore_ascii_case(&x.wallet)).take(rk.onchain_payees.max(1)).cloned().collect();
                    match discovery::measure_onchain(&self.http, &x.rpc_url, &payees, rk.onchain_days, x.chunk, rk.onchain_max_calls) {
                        Ok(m) => {
                            measured += 1;
                            o.heat.onchain = Some(m);
                        }
                        Err(e) => notes.push(format!("on-chain demand {}: {e:#}", o.id)),
                    }
                }
            }
            notes.push(format!("validated {done} x402 markets on-chain; measured on-chain demand in {measured}"));
        }
        discovery::rank(&mut ops, rk);
        ops
    }

    /// New proposals from `inbox.jsonl` become opportunities, judged by the
    /// node's own rules: an x402 proposal naming an incumbent payee is
    /// validated on-chain like a connector-found one; anything it cannot
    /// validate stays listed and never becomes a strategy.
    fn take_inbox(&self, policy: &Policy, state: &mut State, mut ops: Vec<Opportunity>, notes: &mut Vec<String>) -> Result<Vec<Opportunity>> {
        let text = std::fs::read_to_string(self.path("inbox.jsonl")).unwrap_or_default();
        let lines: Vec<&str> = text.lines().collect();
        if (lines.len() as u64) <= state.inbox_read {
            return Ok(ops);
        }
        let mut added = 0;
        let mut checked = 0;
        let mut market: Option<Vec<discovery::Resource>> = None;
        for l in &lines[state.inbox_read as usize..] {
            let Ok(p) = serde_json::from_str::<discovery::Proposal>(l) else {
                notes.push("inbox: skipped a line that is not a proposal".into());
                continue;
            };
            let mut o = discovery::proposal_opportunity(&p, now());
            if ops.iter().any(|x| x.id == o.id) {
                continue;
            }
            if market.is_none() {
                market = Some(read_json_or_default(&self.path("market.json")).unwrap_or_default());
            }
            if let Some(n) = discovery::adopt_incumbent(&mut o, market.as_deref().unwrap_or(&[]), now(), self.cfg.discovery.ranking.onchain_payees) {
                notes.push(format!("inbox: {}: {n}", o.id));
            }
            if let (Some(x), true) = (&self.cfg.x402, o.rejected.is_none() && o.incumbent.is_some() && checked < self.cfg.discovery.validate_top) {
                if policy.evaluate(&Action::FetchPublic { platform: "base".into(), url: x.rpc_url.clone() }, &Ctx::default()).is_allow() {
                    checked += 1;
                    if let Err(e) = discovery::validate_x402(&self.http, &x.rpc_url, self.cfg.discovery.validate_blocks, &mut o) {
                        notes.push(format!("validate {}: {e:#}", o.id));
                    }
                }
            }
            notes.push(format!(
                "inbox: {} \"{}\" from {}: {}",
                o.id,
                o.title,
                p.source,
                if o.validated() { "validated".to_string() } else { o.rejected.clone().unwrap_or_else(|| "not validated yet".into()) }
            ));
            ops.push(o);
            added += 1;
        }
        state.inbox_read = lines.len() as u64;
        if added > 0 {
            discovery::rank(&mut ops, &self.cfg.discovery.ranking);
            write_json_atomic(&self.path("opportunities.json"), &ops)?;
        }
        Ok(ops)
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
        if state.epoch == 0 {
            state.epoch = self.cfg.epoch.as_deref().and_then(parse_rfc3339).unwrap_or(t);
        }
        let epoch = Attribution::of(&self.cfg, &state, t).epoch;

        // 1. the ledger (reads run even when stopped)
        if !opts.skip_sync {
            rep.sync = self.sync(&mut state, &mut ledger, &policy);
        }
        record_seed(&mut ledger, self.cfg.policy.seed_capital_usd)?;
        state.ledger_len = ledger.entries().len() as u64;
        state.ledger_head = ledger.head().to_string();
        write_json_atomic(&self.path("state.json"), &state)?;

        // 2. strategies move only on ledger numbers; a scale-up's size favours
        // hotter markets (measured demand), never its trigger
        let prev: Vec<Opportunity> = read_json_or_default(&self.path("opportunities.json"))?;
        let rk = self.cfg.discovery.ranking.clone();
        let heat_of = |id: &str| prev.iter().find(|o| o.id == id).map(|o| discovery::heat_score(&o.heat, &rk)).unwrap_or(0.0);
        let open_heats: Vec<f64> = state.strategies.iter().filter(|s| s.phase != Phase::Killed).map(|s| heat_of(&s.opportunity)).collect();
        for s in state.strategies.iter_mut() {
            let (net, spent) = s.measure_since(&ledger, epoch);
            s.realized_net = net;
            s.spent = spent;
            let gate = (self.scale_gate)(s);
            let m = evaluate(s, net, spent, t, gate);
            if m != Move::Stay {
                let factor = if rk.demand() { crate::strategy::scale_factor(heat_of(&s.opportunity), &open_heats, rk.scale_bonus) } else { 2.0 };
                rep.moves.push(format!("{}: {m:?}{}", s.id, if matches!(m, Move::Scale(_)) { format!(" (budget x{factor:.2})") } else { String::new() }));
                s.apply_scaled(&m, t, factor);
            }
        }

        // 3. discovery
        let due = t.saturating_sub(state.last_discovery) >= self.cfg.discovery.every_hours * 3600;
        let ops = if !opts.skip_discovery && (due || opts.force_discovery) {
            let ops = self.discover(&policy, &prev, &mut rep.discovery);
            write_json_atomic(&self.path("opportunities.json"), &ops)?;
            state.last_discovery = t;
            ops
        } else {
            prev
        };
        let mut ops = self.take_inbox(&policy, &mut state, ops, &mut rep.discovery)?;
        // the owner's ranking as configured now (a changed mode applies at once)
        discovery::rank(&mut ops, &rk);
        rep.opportunities = ops.len();
        rep.validated = ops.iter().filter(|o| o.validated()).count();

        // 4. new strategies from validated, measurable opportunities, in ranking order
        // (by default the hottest validated markets first)
        let active = state.strategies.iter().filter(|s| s.phase != Phase::Killed).count();
        let mut room = if rep.stopped { 0 } else { self.cfg.strategy.max_active.saturating_sub(active) };
        for o in ops.iter().filter(|o| discovery::may_open(o, &rk)) {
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

        // opt-outs from the gateway's one-click link (permanent, applied before any message)
        if self.cfg.executor.enabled() {
            if let Some(n) = apply_optouts(&self.cfg.executor.optouts_file, &mut state, &mut contacts) {
                contacts.save(&self.home)?;
                self.journal(&format!("opt-outs: {n} recorded from one-click links"));
            }
        }

        // the executor's order: strategies with better realized results first,
        // hotter markets first among comparable results
        let order = crate::strategy::priority_order(&state.strategies, |id| ops.iter().find(|o| o.id == id).map(|o| o.heat.score).unwrap_or(0.0));
        let priority: BTreeMap<String, usize> = order.iter().enumerate().map(|(i, s)| (s.clone(), i)).collect();
        state.strategies.sort_by_key(|s| priority.get(&s.id).copied().unwrap_or(usize::MAX));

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

        // 6. the executor: queued jobs go to the router, outcomes come back
        write_json_atomic(&self.path("state.json"), &state)?;
        if self.cfg.executor.enabled() {
            let mut ex = Executor::new(&self.home, &self.cfg.executor, &policy);
            ex.priority = priority.clone();
            rep.executor = ex.run(&mut ledger, &mut log, &mut contacts, &mut coord)?;
            // the service runner: verified services behind their routes
            let mut sys = crate::runner::Procd { cfg: self.cfg.executor.runner.clone(), toolbox: Some(self.cfg.executor.toolbox.clone()) };
            match crate::runner::reconcile(&self.home, &self.cfg.executor, &policy, &ledger, &mut log, &contacts, &mut sys) {
                Ok(n) => rep.executor.extend(n),
                Err(e) => rep.executor.push(format!("service runner: {e:#}")),
            }
            // the operations wallet: everything above its buffer goes to the owner's payout wallet
            let sp = &self.cfg.executor.spend;
            if sp.enabled && !is_stopped(&self.home) {
                let dest = format!("wallet:base:{}", sp.sweep_to.to_ascii_lowercase());
                if policy.cfg.payout_destinations.iter().any(|d| d.eq_ignore_ascii_case(&dest)) {
                    let net = crate::effectors::CurlNet;
                    match (crate::spend::Instrument { cfg: sp, net: &net }).sweep() {
                        Ok(Some((usd, tx))) => rep.executor.push(format!("ops wallet: swept ${usd:.2} to {} (tx {tx})", sp.sweep_to)),
                        Ok(None) => {}
                        Err(e) => rep.executor.push(format!("ops wallet: sweep failed: {e:#}")),
                    }
                } else {
                    rep.executor.push("ops wallet: sweep_to is not one of policy.payout_destinations; not swept".into());
                }
            }
            // the capability library: automatic rollback of versions that fail clearly more often
            if self.cfg.executor.library.enabled {
                let lib = crate::capabilities::Library { cfg: &self.cfg.executor.library, home: &self.home };
                if let Err(e) = lib.ensure() {
                    rep.executor.push(format!("capability library: {e:#}"));
                }
                rep.executor.extend(lib.evaluate());
            }
        }
        for s in state.strategies.iter_mut() {
            for step in s.plan.iter_mut() {
                if let Some(j) = step.routed.as_deref().and_then(|id| coord.get(id)) {
                    step.outcome = Some(j.outcome());
                }
            }
        }

        rep.ledger = ledger.summary(None).all;
        let attr = Attribution::of(&self.cfg, &state, t);
        rep.earned = ledger.summary_where(|e| attr.owns(e)).all;
        state.ticks += 1;
        state.last_tick = t;
        state.ledger_len = ledger.entries().len() as u64;
        state.ledger_head = ledger.head().to_string();
        state.actions_len = log.records().len() as u64;
        state.actions_head = log.head().to_string();
        write_json_atomic(&self.path("state.json"), &state)?;
        let ctx = build_ctx(&self.home, &policy, &ledger, &log, &contacts, t);
        write_json_atomic(&self.path("status.json"), &status_of(&self.home, &state, &ledger, &log, &ctx, &policy, &ops, &rep, &coord, &attr))?;
        for n in &rep.executor {
            self.journal(&format!("executor: {n}"));
        }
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

/// New lines of the gateway's opt-out file become permanent opt-outs.
/// Some(n) when any were applied.
pub fn apply_optouts(path: &Path, state: &mut State, contacts: &mut Contacts) -> Option<usize> {
    let text = std::fs::read_to_string(path).ok()?;
    let lines: Vec<&str> = text.lines().collect();
    let from = (state.optouts_read as usize).min(lines.len());
    let mut n = 0;
    for l in &lines[from..] {
        if let Some(r) = serde_json::from_str::<Value>(l).ok().and_then(|v| v["recipient"].as_str().map(String::from)) {
            contacts.opt_out(&r);
            n += 1;
        }
    }
    state.optouts_read = lines.len() as u64;
    (n > 0).then_some(n)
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
    build_ctx_with(home, ledger, log, contacts, t, &Attribution::load(home))
}

/// [`build_ctx`] with an explicit attribution: realized net and the
/// spendable balance come only from what the node itself earned and spent
/// since the epoch, plus owner seed capital.
pub fn build_ctx_with(home: &Path, ledger: &Ledger, log: &ActionLog, contacts: &Contacts, t: u64, attr: &Attribution) -> Ctx {
    let s = ledger.summary_where(|e| attr.owns(e));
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
            let reserved = match &action {
                Action::SendMessage { to, .. } => {
                    serde_json::json!({"contacts_before": to.iter().map(|w| (w.trim().to_ascii_lowercase(), contacts.0.get(&w.trim().to_ascii_lowercase()).cloned())).collect::<BTreeMap<_, _>>(), "day": crate::util::day(t)})
                }
                Action::Spend { usd: amount, .. } => serde_json::json!({"spend_usd": amount, "day": crate::util::day(t)}),
                _ => Value::Null,
            };
            let job = coord.submit_reserved(&c, strategy, budget_usd, reserved)?;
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
pub fn status_of(
    home: &Path,
    state: &State,
    ledger: &Ledger,
    log: &ActionLog,
    ctx: &Ctx,
    policy: &Policy,
    ops: &[Opportunity],
    rep: &TickReport,
    coord: &FileCoordinator,
    attr: &Attribution,
) -> Value {
    let s = ledger.summary(None);
    let own = ledger.summary_where(|e| attr.owns(e));
    let mut by_state: BTreeMap<&str, u64> = BTreeMap::new();
    for j in coord.jobs() {
        *by_state.entry(j.state.name()).or_insert(0) += 1;
    }
    let mut jobs_recent: Vec<&crate::coordinator::JobRec> = coord.jobs().collect();
    jobs_recent.sort_by_key(|j| std::cmp::Reverse(j.updated));
    let recent: Vec<&crate::actions::Record> = log.records().iter().rev().take(20).collect();
    serde_json::json!({
        "home": home.display().to_string(),
        "generated_at": rfc3339(now()),
        "stopped": ctx.stopped,
        "ticks": state.ticks,
        "last_tick": rfc3339(state.last_tick),
        "epoch": rfc3339(attr.epoch),
        "earned_by_throng": {"since": rfc3339(attr.epoch), "totals": own.all, "by_source": own.by_source, "by_strategy": own.by_strategy, "note": "the score: what the node's own strategies earned and spent since the epoch, its model calls and spending; the spendable balance is this net plus seed capital"},
        "ledger": {"totals": s.all, "by_source": s.by_source, "by_strategy": s.by_strategy, "entries": ledger.entries().len(), "head": ledger.head(), "note": "company totals, all time: context only, never spendable"},
        "spendable_usd": ctx.reinvest_room(policy.cfg.reinvest_share),
        "executor": {"router": if policy_executor_enabled(home) { "configured" } else { "not configured (jobs.jsonl only)" }, "jobs": by_state, "recent": jobs_recent.iter().take(20).map(|j| { let mut o = j.outcome(); o["kind"] = serde_json::json!(j.job.action.kind()); o["strategy"] = serde_json::json!(j.job.strategy); o }).collect::<Vec<_>>(), "notes": rep.executor},
        "connectors": rep.sync,
        "strategies": state.strategies.iter().map(|s| serde_json::json!({"id": s.id, "phase": s.phase, "title": s.title, "realized_net": s.realized_net, "spent": s.spent, "budget_usd": s.budget_usd, "deadline": s.deadline.map(rfc3339), "steps": s.plan.iter().map(|st| serde_json::json!({"kind": st.action.kind(), "job": st.routed, "outcome": st.outcome})).collect::<Vec<_>>()})).collect::<Vec<_>>(),
        "actions": {"total": log.records().len(), "head": log.head(), "recent": recent.iter().map(|r| serde_json::json!({"seq": r.seq, "ts": rfc3339(r.ts), "strategy": r.strategy, "kind": r.action.kind(), "verdict": r.verdict, "job": r.job})).collect::<Vec<_>>()},
        "opportunities_top": ops.iter().take(10).map(|o| serde_json::json!({"id": o.id, "title": o.title, "measurable": o.measurable, "validated": o.validated(), "rejected": o.rejected, "heat": discovery::heat_json(&o.heat), "net_per_usd": o.net_per_usd, "net_per_hour": o.net_per_hour, "demand": o.demand})).collect::<Vec<_>>(),
    })
}

fn policy_executor_enabled(home: &Path) -> bool {
    Config::load(home).map(|c| c.executor.enabled()).unwrap_or(false)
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
        // money the node's own strategy earned becomes spendable
        own_strategy(&e.home, "s1", 1);
        e.ledger.append(NewEntry::usd(now(), "stripe:t", "ch1", Kind::Income, 5_000_000, true, "t").tagged(Some("s1".into()))).unwrap();
        assert!(e.act(spend(6.0)).is_err());
        assert!(e.act(spend(5.0)).is_ok());
    }

    fn own_strategy(home: &Path, tag: &str, epoch: u64) {
        let mut st: State = read_json_or_default(&home.join("state.json")).unwrap();
        st.strategies.push(Strategy {
            id: tag.into(),
            opportunity: format!("op-{tag}"),
            title: tag.into(),
            tag: tag.into(),
            phase: Phase::Trial,
            budget_usd: 1.0,
            budget_days: 30,
            created_at: epoch,
            started_at: Some(epoch),
            deadline: None,
            realized_net: 0,
            spent: 0,
            plan: vec![],
            history: vec![],
        });
        st.epoch = epoch;
        write_json_atomic(&home.join("state.json"), &st).unwrap();
    }

    #[test]
    fn company_money_is_never_spendable_and_only_own_earnings_after_the_epoch_count() {
        let mut e = env(0.0);
        let epoch = now() - 1000;
        own_strategy(&e.home, "st-x402-geo", epoch);
        // company income from before the experiment, tagged or not
        e.ledger.append(NewEntry::usd(epoch - 86_400, "stripe:t", "old", Kind::Income, 49_000_000, true, "t")).unwrap();
        e.ledger.append(NewEntry::usd(epoch - 86_400, "stripe:t", "old2", Kind::Income, 9_000_000, true, "t").tagged(Some("st-x402-geo".into()))).unwrap();
        // company income after the epoch that the node did not earn
        e.ledger.append(NewEntry::usd(epoch + 10, "stripe:t", "co", Kind::Income, 20_000_000, true, "t").tagged(Some("company-product".into()))).unwrap();
        e.ledger.append(NewEntry::usd(epoch + 10, "x402:base", "tx1", Kind::Income, 30_000, true, "t").tagged(Some("x402".into()))).unwrap();
        e.ledger.append(NewEntry::usd(epoch + 10, "apify:usage", "c1", Kind::Cost, -19_000_000, true, "t")).unwrap();
        assert!(e.act(spend(0.01)).is_err(), "nothing earned by the node: no cash");
        let ctx = build_ctx(&e.home, &e.policy, &e.ledger, &e.log, &e.contacts, now());
        assert_eq!(ctx.reinvest_room(1.0), 0.0);
        assert_eq!(ctx.realized_net_usd, 0.0);
        // the node's own model spend after the epoch counts against it
        crate::connectors::record_model_call(&mut e.ledger, "m1", "anthropic", 0.25, Some("st-x402-geo")).unwrap();
        let ctx = build_ctx(&e.home, &e.policy, &e.ledger, &e.log, &e.contacts, now());
        assert!((ctx.realized_net_usd + 0.25).abs() < 1e-9);
        // its own income after the epoch counts
        e.ledger.append(NewEntry::usd(epoch + 20, "stripe:t", "mine", Kind::Income, 3_000_000, true, "t").tagged(Some("st-x402-geo".into()))).unwrap();
        let ctx = build_ctx(&e.home, &e.policy, &e.ledger, &e.log, &e.contacts, now());
        assert!((ctx.reinvest_room(1.0) - 2.75).abs() < 1e-9, "{}", ctx.reinvest_room(1.0));
        // epoch from economy.toml wins over state.json
        let cfg = Config { epoch: Some(rfc3339(epoch + 15)), ..Config::default() };
        cfg.save(&e.home).unwrap();
        let a = Attribution::load(&e.home);
        assert_eq!(a.epoch, epoch + 15);
        let s = e.ledger.summary_where(|x| a.owns(x));
        assert_eq!(s.all.income, 3_000_000);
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
