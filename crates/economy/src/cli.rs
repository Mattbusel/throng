//! `throng economy ...` and the standalone `throng-economy` binary.

use crate::actions::{self, ActionLog, Contacts};
use crate::config::Config;
use crate::coordinator::FileCoordinator;
use crate::discovery::Opportunity;
use crate::ledger::{fmt_usd, Ledger};
use crate::node::{read_status, Node, TickOptions};
use crate::policy::{Action, Policy};
use crate::util::{parse_rfc3339, read_json_or_default};
use anyhow::{bail, Context, Result};
use clap::{Args, Subcommand};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

#[derive(Args, Debug, Clone)]
pub struct Common {
    /// Node home (default $THRONG_ECONOMY_HOME, else ~/.throng/economy).
    #[arg(long, global = true)]
    pub home: Option<PathBuf>,
    /// KEY=VALUE file loaded into the environment first (secrets; mode 600).
    #[arg(long, global = true)]
    pub env_file: Option<PathBuf>,
}

#[derive(Subcommand, Debug, Clone)]
pub enum EconomyCmd {
    /// Write a default economy.toml (policy, connectors, discovery).
    Init {
        #[arg(long)]
        force: bool,
        /// The payout wallet on Base: read by the ledger and the only on-chain
        /// payout destination.
        #[arg(long)]
        wallet: Option<String>,
        /// The one identity the node acts and speaks as (none: no accounts,
        /// terms or messages).
        #[arg(long)]
        identity: Option<String>,
        /// Postal address for commercial email (CAN-SPAM).
        #[arg(long)]
        postal_address: Option<String>,
    },
    /// One cycle: sync the ledger, move strategies, discover, validate, route
    /// actions (allowed -> jobs, forbidden -> refused; both logged). Exits.
    Tick {
        /// Run discovery now even if it is not due.
        #[arg(long)]
        discover: bool,
        #[arg(long)]
        no_discover: bool,
        #[arg(long)]
        no_sync: bool,
        #[arg(long)]
        json: bool,
    },
    /// Status from the node's files (no network).
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Verify the ledger chain and print realized totals.
    Ledger {
        /// Only entries on or after this UTC day (YYYY-MM-DD).
        #[arg(long)]
        since: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// The last ranked discovery pass.
    Opportunities {
        #[arg(long, default_value_t = 20)]
        top: usize,
        #[arg(long)]
        json: bool,
    },
    /// The actions log: every action the node took or refused (hash chain).
    Actions {
        /// Only the last N.
        #[arg(long, default_value_t = 50)]
        tail: usize,
        #[arg(long)]
        json: bool,
    },
    /// Jobs and their outcomes (queued, running on the router, done, failed
    /// with a reason code).
    Jobs {
        /// Only the last N (by last update).
        #[arg(long, default_value_t = 50)]
        tail: usize,
        #[arg(long)]
        json: bool,
    },
    /// Add a proposed opportunity (JSON: title, description, payment {rail,
    /// payee, resource, price_usd}, buyer_evidence, expected_margin,
    /// capabilities_needed) to the inbox. The next tick judges it by the
    /// node's own rules; nothing else happens.
    Propose {
        proposal_json: String,
        #[arg(long, default_value = "cli")]
        source: String,
    },
    /// Run one action (JSON) through the policy now: allowed actions become a
    /// job and are logged; forbidden ones are logged and refused (exit 3).
    Act {
        action_json: String,
        #[arg(long)]
        strategy: Option<String>,
        #[arg(long, default_value = "requested on the command line")]
        why: String,
    },
    /// Emergency stop: from now on the node only reads (anyone may stop).
    Stop {
        #[arg(long, default_value = "stopped from the command line")]
        reason: String,
    },
    /// Clear the emergency stop (interactive terminal, typed confirmation).
    Resume,
    /// Record a permanent opt-out for a recipient.
    OptOut { recipient: String },
    /// Record that a recipient replied (allows one more message).
    Replied { recipient: String },
    /// Evaluate one action (JSON) against the policy, print the verdict
    /// (exit 0 allow, 3 forbid). Nothing runs.
    Policy { action_json: String },
    /// Print status.json as a CGI response (uhttpd /cgi-bin/economy).
    Cgi,
    /// The services the runner keeps behind the gateway.
    Services,
    /// The owner-actions queue: steps only a person can take (CAPTCHA, phone
    /// or ID verification, signatures, payment cards, authorizations).
    OwnerActions {
        /// Closed requests too.
        #[arg(long)]
        all: bool,
        #[arg(long)]
        json: bool,
    },
    /// The owner marks a request done.
    OwnerDone {
        id: String,
        #[arg(long, default_value = "")]
        note: String,
    },
    /// The owner declines a request.
    OwnerDecline {
        id: String,
        #[arg(long, default_value = "")]
        note: String,
    },
    /// The capability library: versions, uses, failure rates, and the net of
    /// the strategies that used each version.
    Capabilities {
        #[arg(long)]
        json: bool,
    },
    /// Re-point a capability to an earlier version.
    CapabilityRollback {
        name: String,
        /// Version (default: the one before the active one).
        #[arg(long)]
        to: Option<u32>,
    },
    /// The node's operations wallet: address, USDC balance, and its journal
    /// (transfers, sweeps to the owner, x402 payments). `--verify-signing`
    /// asks the facilitator to verify a $0.01 authorization to the sweep
    /// address without settling it (proves the signing, spends nothing).
    OpsWallet {
        #[arg(long)]
        json: bool,
        #[arg(long)]
        verify_signing: bool,
    },
    /// The credential broker (root service).
    Broker {
        #[command(subcommand)]
        cmd: BrokerCmd,
    },
    /// The address of the dedicated listing key (created when missing) that
    /// signs x402 directory registrations. It holds no funds.
    ListingKey,
    /// (procd) Run one service: join its cgroup with the limits, then exec
    /// the entry file as the service user. Used by `throng-svc-*` scripts.
    #[command(hide = true)]
    ServiceExec {
        #[arg(long)]
        name: String,
        #[arg(long)]
        dir: PathBuf,
        #[arg(long)]
        data: PathBuf,
        #[arg(long)]
        uid: u32,
        #[arg(long)]
        gid: u32,
        #[arg(long)]
        port: u16,
        #[arg(long, default_value_t = 128)]
        memory_mb: u64,
        #[arg(long, default_value_t = 50)]
        cpu_percent: u32,
        #[arg(long, default_value_t = 64)]
        pids: u32,
        #[arg(long, default_value = "serve.sh")]
        entry: String,
    },
}

#[derive(Subcommand, Debug, Clone)]
pub enum BrokerCmd {
    /// Serve (procd runs this as root).
    Serve {
        #[arg(long, default_value = "/etc/throng-broker")]
        dir: PathBuf,
    },
    /// Add or replace a client; writes its token to --out (mode 0400).
    AddClient {
        name: String,
        /// Comma-separated scopes: github, git, vercel, gmail.read, gmail.send, vault.
        #[arg(long)]
        scopes: String,
        #[arg(long)]
        out: PathBuf,
        #[arg(long, default_value = "/etc/throng-broker")]
        dir: PathBuf,
    },
    /// Check the call log's hash chain and print the last calls.
    Log {
        #[arg(long, default_value = "/etc/throng-broker")]
        dir: PathBuf,
        #[arg(long, default_value_t = 20)]
        tail: usize,
    },
}

pub fn home_of(c: &Common) -> PathBuf {
    if let Some(h) = &c.home {
        return h.clone();
    }
    if let Ok(h) = std::env::var("THRONG_ECONOMY_HOME") {
        return PathBuf::from(h);
    }
    let base = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")).unwrap_or_else(|_| ".".into());
    Path::new(&base).join(".throng").join("economy")
}

/// Load KEY=VALUE lines into the environment. Values are never printed.
pub fn load_env_file(p: &Path) -> Result<usize> {
    let text = std::fs::read_to_string(p).with_context(|| format!("read {}", p.display()))?;
    let mut n = 0;
    for line in text.lines() {
        let line = line.trim().trim_start_matches("export ").trim();
        if line.starts_with('#') || line.is_empty() {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            let k = k.trim();
            if k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') && !k.is_empty() {
                // single-threaded at this point (before any tick work)
                std::env::set_var(k, v.trim().trim_matches('"').trim_matches('\''));
                n += 1;
            }
        }
    }
    Ok(n)
}

/// Run a command; returns the process exit code.
pub fn run(common: &Common, cmd: EconomyCmd) -> Result<i32> {
    run_with(common, cmd, |n| n)
}

/// Like [`run`], with a hook to adjust the node (the app crate installs the
/// throng decide scale gate here).
pub fn run_with(common: &Common, cmd: EconomyCmd, prep: impl FnOnce(Node) -> Node) -> Result<i32> {
    if let Some(f) = &common.env_file {
        load_env_file(f)?;
    }
    let home = home_of(common);
    match cmd {
        EconomyCmd::Init { force, wallet, identity, postal_address } => {
            let p = Config::path(&home);
            if p.exists() && !force {
                bail!("{} exists (use --force to overwrite)", p.display());
            }
            let mut cfg = Config::default();
            if let Some(w) = wallet.filter(|w| !w.trim().is_empty()) {
                let w = w.trim().to_string();
                if !(w.len() == 42 && w.starts_with("0x") && w[2..].chars().all(|c| c.is_ascii_hexdigit())) {
                    bail!("--wallet must be a 0x address (40 hex digits)");
                }
                cfg.policy.payout_destinations.push(format!("wallet:base:{}", w.to_ascii_lowercase()));
                if let Some(x) = cfg.x402.as_mut() {
                    x.wallet = w;
                }
            }
            if let Some(i) = identity {
                cfg.policy.identity = i;
            }
            if let Some(a) = postal_address {
                cfg.policy.postal_address = a;
            }
            cfg.save(&home)?;
            println!("wrote {}", p.display());
            Ok(0)
        }
        EconomyCmd::Tick { discover, no_discover, no_sync, json } => {
            let mut node = prep(Node::open(&home)?);
            let rep = node.tick(&TickOptions { force_discovery: discover, skip_discovery: no_discover, skip_sync: no_sync })?;
            if json {
                println!("{}", serde_json::to_string_pretty(&rep)?);
            } else {
                for s in &rep.sync {
                    println!("sync {:<28} {} new={} seen={}{}", s.source, if s.ok { "ok  " } else { "FAIL" }, s.new_entries, s.seen, s.note.as_ref().map(|n| format!("  ({n})")).unwrap_or_default());
                }
                for d in &rep.discovery {
                    println!("discover {d}");
                }
                println!("opportunities {} (validated {}), new strategies {:?}", rep.opportunities, rep.validated, rep.new_strategies);
                for m in &rep.moves {
                    println!("move {m}");
                }
                if rep.stopped {
                    println!("EMERGENCY STOP is set: reads only");
                }
                println!("actions taken {:?}\nforbidden {:?}", rep.actions_taken, rep.forbidden);
                println!("ledger net {} (pending {})", fmt_usd(rep.ledger.net), fmt_usd(rep.ledger.pending_income));
            }
            Ok(if rep.sync.iter().all(|s| s.ok) { 0 } else { 1 })
        }
        EconomyCmd::Status { json } => {
            let s = read_status(&home)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&s)?);
            } else {
                println!("home {}\nticks {} (last {})", home.display(), s["ticks"], s["last_tick"]);
                if let Some(t) = s.get("earned_by_throng").and_then(|l| l.get("totals")) {
                    println!(
                        "earned by throng since {}: net {} (income {}, refunds {}, fees {}, costs {}, pending {})",
                        s["epoch"].as_str().unwrap_or("?"),
                        fmt_usd(t["net"].as_i64().unwrap_or(0)),
                        fmt_usd(t["income"].as_i64().unwrap_or(0)),
                        fmt_usd(t["refunds"].as_i64().unwrap_or(0)),
                        fmt_usd(t["fees"].as_i64().unwrap_or(0)),
                        fmt_usd(t["costs"].as_i64().unwrap_or(0)),
                        fmt_usd(t["pending_income"].as_i64().unwrap_or(0))
                    );
                }
                if let Some(t) = s.get("ledger").and_then(|l| l.get("totals")) {
                    println!(
                        "company totals, all time (context only, never spendable): net {} (income {}, refunds {}, fees {}, costs {}, pending {})",
                        fmt_usd(t["net"].as_i64().unwrap_or(0)),
                        fmt_usd(t["income"].as_i64().unwrap_or(0)),
                        fmt_usd(t["refunds"].as_i64().unwrap_or(0)),
                        fmt_usd(t["fees"].as_i64().unwrap_or(0)),
                        fmt_usd(t["costs"].as_i64().unwrap_or(0)),
                        fmt_usd(t["pending_income"].as_i64().unwrap_or(0))
                    );
                }
                for st in s["strategies"].as_array().cloned().unwrap_or_default() {
                    println!("strategy {} {} {}", st["id"], st["phase"], st["title"]);
                }
                println!("stopped {}  spendable ${:.2}  actions logged {}", s["stopped"], s["spendable_usd"].as_f64().unwrap_or(0.0), s["actions"]["total"]);
                if let Some(x) = s.get("executor") {
                    println!("executor {}  jobs {}", x["router"].as_str().unwrap_or(""), x["jobs"]);
                }
            }
            Ok(0)
        }
        EconomyCmd::Ledger { since, json } => {
            let l = Ledger::open(&home.join("ledger.jsonl"))?;
            let st: crate::node::State = read_json_or_default(&home.join("state.json"))?;
            l.check_anchor(st.ledger_len, &st.ledger_head)?;
            let since = match since {
                Some(d) => Some(parse_rfc3339(&format!("{d}T00:00:00Z")).context("--since must be YYYY-MM-DD")?),
                None => None,
            };
            let s = l.summary(since);
            if json {
                println!("{}", serde_json::to_string_pretty(&s)?);
            } else {
                println!("ledger {} entries, chain verified, head {}", l.entries().len(), l.head());
                println!("{:<32} {:>16} {:>16} {:>16}", "source", "income", "net", "pending");
                for (k, t) in &s.by_source {
                    println!("{:<32} {:>16} {:>16} {:>16}", k, fmt_usd(t.income), fmt_usd(t.net), fmt_usd(t.pending_income));
                }
                println!("{:<32} {:>16} {:>16} {:>16}", "ALL", fmt_usd(s.all.income), fmt_usd(s.all.net), fmt_usd(s.all.pending_income));
            }
            Ok(0)
        }
        EconomyCmd::Opportunities { top, json } => {
            let ops: Vec<Opportunity> = read_json_or_default(&home.join("opportunities.json"))?;
            if json {
                println!("{}", serde_json::to_string_pretty(&ops.iter().take(top).collect::<Vec<_>>())?);
            } else {
                let f = |x: Option<f64>, d: usize| x.map(|v| format!("{v:.d$}")).unwrap_or_else(|| "-".into());
                println!("{:<26} {:>7} {:>8} {:>10} {:>5} {:>9} {:>11} {:>9} {:>3} {:>9}", "opportunity", "heat", "buyers7d", "vol7d$", "mom", "buyers30d", "vol30d$", "sellers", "val", "net/$");
                for o in ops.iter().take(top) {
                    let h = &o.heat;
                    let oc = h.onchain.as_ref();
                    println!(
                        "{:<26} {:>7.2} {:>8} {:>10} {:>5} {:>9.0} {:>11.2} {:>9} {:>3} {:>9.2}  {}{}",
                        o.id.chars().take(26).collect::<String>(),
                        h.score,
                        oc.map(|c| c.buyers.to_string()).unwrap_or_else(|| "-".into()),
                        f(oc.map(|c| c.volume_usd), 2),
                        f(oc.and_then(|c| c.momentum()), 2),
                        h.buyers_30d,
                        h.volume_30d_usd,
                        format!("{}/{}", h.sellers_live, h.sellers),
                        if o.validated() { "yes" } else { "no" },
                        o.net_per_usd,
                        o.title.chars().take(60).collect::<String>(),
                        o.rejected.as_ref().map(|r| format!("  [rejected: {}]", r.chars().take(120).collect::<String>())).unwrap_or_default()
                    );
                }
                println!("heat: measured demand only (buyers7d, vol7d$ and mom = on-chain USDC payments to the market's top payees, newer vs older half of the window; buyers30d and vol30d$ = Bazaar 30-day counts, repeat-weighted; sellers = paid in 7 days / all). Never earnings.");
            }
            Ok(0)
        }
        EconomyCmd::Actions { tail, json } => {
            let log = ActionLog::open(&home.join("actions.jsonl"))?;
            let recs = log.records();
            let recs = &recs[recs.len().saturating_sub(tail)..];
            if json {
                println!("{}", serde_json::to_string_pretty(recs)?);
            } else {
                println!("actions log {} entries, chain verified, head {}", log.records().len(), log.head());
                for r in recs {
                    let v = match &r.verdict {
                        crate::policy::Verdict::Allow => "ALLOW ".to_string(),
                        crate::policy::Verdict::Forbid(w) => format!("FORBID ({w}) "),
                    };
                    println!("#{} {} [{}] {v}{} {}", r.seq, crate::util::rfc3339(r.ts), r.strategy.clone().unwrap_or_default(), serde_json::to_string(&r.action)?, r.job.clone().unwrap_or_default());
                }
            }
            Ok(0)
        }
        EconomyCmd::Propose { proposal_json, source } => {
            let mut p: crate::discovery::Proposal = serde_json::from_str(&proposal_json).context("proposal JSON")?;
            if p.title.trim().is_empty() {
                bail!("a proposal needs a title");
            }
            p.source = source;
            crate::node::inbox_append(&home, &[p])?;
            println!("added to {}", home.join("inbox.jsonl").display());
            Ok(0)
        }
        EconomyCmd::Jobs { tail, json } => {
            let c = FileCoordinator::open(&home.join("jobs.jsonl"))?;
            let mut recs: Vec<_> = c.jobs().collect();
            recs.sort_by_key(|r| r.updated);
            let recs = &recs[recs.len().saturating_sub(tail)..];
            if json {
                let v: Vec<_> = recs
                    .iter()
                    .map(|r| {
                        let mut o = r.outcome();
                        o["kind"] = serde_json::json!(r.job.action.kind());
                        o["strategy"] = serde_json::json!(r.job.strategy);
                        o["action"] = serde_json::to_value(&r.job.action).unwrap_or_default();
                        o
                    })
                    .collect();
                println!("{}", serde_json::to_string_pretty(&v)?);
            } else {
                for r in recs {
                    let o = r.outcome();
                    println!(
                        "{} {:<8} {:<16} [{}] {}{} {}",
                        o["updated"].as_str().unwrap_or(""),
                        o["state"].as_str().unwrap_or(""),
                        r.job.action.kind(),
                        r.job.strategy.clone().unwrap_or_default(),
                        r.job.id,
                        r.code.as_ref().map(|c| format!(" ({c})")).unwrap_or_default(),
                        o["detail"].as_str().unwrap_or("").chars().take(200).collect::<String>()
                    );
                }
            }
            Ok(0)
        }
        EconomyCmd::Act { action_json, strategy, why } => {
            let cfg = Config::load(&home)?;
            let a: Action = serde_json::from_str(&action_json).context("action JSON")?;
            let policy = Policy::new(cfg.policy);
            let mut ledger = Ledger::open(&home.join("ledger.jsonl"))?;
            crate::node::record_seed(&mut ledger, policy.cfg.seed_capital_usd)?;
            let mut log = ActionLog::open(&home.join("actions.jsonl"))?;
            let mut contacts = Contacts::load(&home)?;
            let mut coord = FileCoordinator::open(&home.join("jobs.jsonl"))?;
            let out = crate::node::take_action(&home, &policy, &mut ledger, &mut log, &mut contacts, &mut coord, strategy.as_deref(), a, &why, 0.0)?;
            sync_anchors(&home, &ledger, &log)?;
            match out {
                Ok(job) => {
                    println!("{}", serde_json::json!({"verdict": "allow", "job": job}));
                    Ok(0)
                }
                Err(why) => {
                    println!("{}", serde_json::json!({"verdict": "forbid", "reason": why}));
                    Ok(3)
                }
            }
        }
        EconomyCmd::Stop { reason } => {
            actions::stop(&home, &reason)?;
            println!("stopped: the node only reads until `throng economy resume`");
            Ok(0)
        }
        EconomyCmd::Resume => {
            actions::resume(&home)?;
            println!("resumed");
            Ok(0)
        }
        EconomyCmd::OptOut { recipient } => {
            let mut c = Contacts::load(&home)?;
            c.opt_out(&recipient);
            c.save(&home)?;
            println!("{recipient} opted out (permanent)");
            Ok(0)
        }
        EconomyCmd::Replied { recipient } => {
            let mut c = Contacts::load(&home)?;
            c.replied(&recipient);
            c.save(&home)?;
            println!("{recipient} marked as replied");
            Ok(0)
        }
        EconomyCmd::Policy { action_json } => {
            let cfg = Config::load(&home)?;
            let a: Action = serde_json::from_str(&action_json).context("action JSON")?;
            let l = Ledger::open(&home.join("ledger.jsonl"))?;
            let log = ActionLog::open(&home.join("actions.jsonl"))?;
            let policy = Policy::new(cfg.policy);
            let ctx = crate::node::build_ctx(&home, &policy, &l, &log, &Contacts::load(&home)?, crate::util::now());
            let v = policy.evaluate(&a, &ctx);
            println!("{}", serde_json::to_string(&v)?);
            Ok(if v.is_allow() { 0 } else { 3 })
        }
        EconomyCmd::Services => {
            let lines = crate::runner::status(&home);
            if lines.is_empty() {
                println!("no services");
            }
            for l in lines {
                println!("{l}");
            }
            Ok(0)
        }
        EconomyCmd::OwnerActions { all, json } => {
            let v: Vec<_> = crate::owner::list(&home).into_iter().filter(|r| all || r.state == "open").collect();
            if json {
                println!("{}", serde_json::to_string_pretty(&v)?);
            } else if v.is_empty() {
                println!("no {}owner requests", if all { "" } else { "open " });
            } else {
                for r in &v {
                    println!("{}", crate::owner::render(r));
                }
            }
            Ok(0)
        }
        EconomyCmd::OwnerDone { id, note } => {
            println!("{}", crate::owner::render(&crate::owner::resolve(&home, &id, true, &note)?));
            Ok(0)
        }
        EconomyCmd::OwnerDecline { id, note } => {
            println!("{}", crate::owner::render(&crate::owner::resolve(&home, &id, false, &note)?));
            Ok(0)
        }
        EconomyCmd::Capabilities { json } => {
            let cfg = Config::load(&home)?;
            let lib = crate::capabilities::Library { cfg: &cfg.executor.library, home: &home };
            let l = Ledger::open(&home.join("ledger.jsonl")).ok();
            let rows = lib.report(l.as_ref());
            if json {
                println!("{}", serde_json::to_string_pretty(&json!({"active": lib.active(), "versions": rows}))?);
                return Ok(0);
            }
            let act = lib.active();
            if act.is_empty() {
                println!("capability library: empty ({})", cfg.executor.library.library_dir.display());
            }
            for (n, a) in &act {
                println!(
                    "{n} v{} ({}){}: {} [{}]",
                    a.version,
                    a.tag,
                    a.rolled_back_from.map(|f| format!(", rolled back from v{f}")).unwrap_or_default(),
                    a.purpose.chars().take(120).collect::<String>(),
                    a.provides.join(", ")
                );
            }
            for r in rows {
                println!(
                    "  {} v{}{}: {} uses, {} failures ({:.0}%), strategies net ${:.2}",
                    r["cap"].as_str().unwrap_or(""),
                    r["version"],
                    if r["active"] == true { " (active)" } else { "" },
                    r["uses"],
                    r["failures"],
                    r["failure_rate"].as_f64().unwrap_or(0.0) * 100.0,
                    r["strategies_net_usd"].as_f64().unwrap_or(0.0)
                );
            }
            Ok(0)
        }
        EconomyCmd::CapabilityRollback { name, to } => {
            let cfg = Config::load(&home)?;
            let lib = crate::capabilities::Library { cfg: &cfg.executor.library, home: &home };
            let v = lib.rollback(&name, to, "by hand")?;
            println!("{name}: active version is now v{v}");
            Ok(0)
        }
        EconomyCmd::OpsWallet { json, verify_signing } => {
            let cfg = Config::load(&home)?;
            let sp = &cfg.executor.spend;
            let net = crate::effectors::CurlNet;
            let i = crate::spend::Instrument { cfg: sp, net: &net };
            let key = crate::spend::load_key(&sp.key_file)?;
            let addr = crate::spend::address_of(&key);
            let bal = i.balance().map(|b| format!("${b:.2}")).unwrap_or_else(|e| format!("unknown ({e})"));
            let ev = i.events();
            let sum = |k: &str| ev.iter().filter(|e| e["event"] == k).map(|e| e["usd"].as_f64().unwrap_or(0.0)).sum::<f64>();
            if verify_signing {
                println!("{}", i.verify_signing()?);
                return Ok(0);
            }
            if json {
                println!("{}", serde_json::to_string_pretty(&json!({"address": addr, "enabled": sp.enabled, "balance": bal, "events": ev}))?);
                return Ok(0);
            }
            println!(
                "ops wallet {addr} on Base: USDC {bal}; spending {} (caps ${}/tx, ${}/day; buffer ${}, sweeps to {})",
                if sp.enabled { "on" } else { "off" },
                sp.max_tx_usd,
                sp.max_day_usd,
                sp.buffer_usd,
                sp.sweep_to
            );
            println!("totals: swept ${:.2}, transfers ${:.2}, x402 payments ${:.2}", sum("sweep"), sum("transfer"), sum("x402_pay"));
            for e in ev.iter().rev().take(15) {
                println!(
                    "  {} {:9} ${:.4} {} {}",
                    crate::util::rfc3339(e["ts"].as_u64().unwrap_or(0)),
                    e["event"].as_str().unwrap_or(""),
                    e["usd"].as_f64().unwrap_or(0.0),
                    e["to"].as_str().or(e["url_host"].as_str()).unwrap_or(""),
                    e["tx"].as_str().unwrap_or("")
                );
            }
            Ok(0)
        }
        EconomyCmd::Broker { cmd } => match cmd {
            BrokerCmd::Serve { dir } => {
                crate::broker::serve(&dir)?;
                Ok(0)
            }
            BrokerCmd::AddClient { name, scopes, out, dir } => {
                let sc: Vec<String> = scopes.split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect();
                let t = crate::broker::add_client(&dir, &name, &sc)?;
                std::fs::write(&out, &t)?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    std::fs::set_permissions(&out, std::fs::Permissions::from_mode(0o400))?;
                }
                println!("client {name} ({}) token written to {}", sc.join(","), out.display());
                Ok(0)
            }
            BrokerCmd::Log { dir, tail } => {
                let b = crate::broker::Broker::open(&dir)?;
                let n = crate::broker::verify_log(&b.cfg.log_file)?;
                println!("call log {}: {n} records, hash chain intact", b.cfg.log_file.display());
                let text = std::fs::read_to_string(&b.cfg.log_file).unwrap_or_default();
                let lines: Vec<&str> = text.lines().collect();
                for l in &lines[lines.len().saturating_sub(tail)..] {
                    let v: Value = serde_json::from_str(l).unwrap_or(Value::Null);
                    println!(
                        "{} {:10} {:16} {:6} {} {} -> {} {}",
                        v["ts"].as_str().unwrap_or(""),
                        v["client"].as_str().unwrap_or("-"),
                        v["service"].as_str().unwrap_or("-"),
                        v["method"].as_str().unwrap_or(""),
                        v["path"].as_str().unwrap_or(""),
                        v["job"].as_str().unwrap_or(""),
                        v["decision"].as_str().unwrap_or(""),
                        v["status"].as_u64().map(|c| c.to_string()).unwrap_or_else(|| v["reason"].as_str().unwrap_or("").chars().take(120).collect())
                    );
                }
                Ok(0)
            }
        },
        EconomyCmd::ListingKey => {
            let cfg = Config::load(&home)?;
            let p = cfg.executor.listing.key_file.clone().unwrap_or_else(|| home.join("listing.key"));
            println!("{}", crate::effectors::ListingKey::load_or_create(&p)?.address());
            Ok(0)
        }
        #[allow(unused_variables)]
        EconomyCmd::ServiceExec { name, dir, data, uid, gid, port, memory_mb, cpu_percent, pids, entry } => {
            #[cfg(unix)]
            {
                crate::runner::service_exec(&name, &dir, &data, uid, gid, port, memory_mb, cpu_percent, pids, &entry)?;
                Ok(0)
            }
            #[cfg(not(unix))]
            bail!("service-exec runs on Linux (OpenWrt) only")
        }
        EconomyCmd::Cgi => {
            let s = read_status(&home)?;
            print!("Content-Type: application/json\r\nCache-Control: no-store\r\n\r\n{}", serde_json::to_string(&s)?);
            Ok(0)
        }
    }
}

/// Keep the tamper anchors in state.json in step after a CLI action.
fn sync_anchors(home: &Path, ledger: &Ledger, log: &ActionLog) -> Result<()> {
    let p = home.join("state.json");
    let mut st: crate::node::State = read_json_or_default(&p)?;
    st.ledger_len = ledger.entries().len() as u64;
    st.ledger_head = ledger.head().to_string();
    st.actions_len = log.records().len() as u64;
    st.actions_head = log.head().to_string();
    crate::util::write_json_atomic(&p, &st)
}
