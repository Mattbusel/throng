//! `economy.toml`: connectors, discovery, strategy defaults and the policy.

use crate::policy::PolicyConfig;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub policy: PolicyConfig,
    /// One entry per Stripe account: the env var holding its key. A
    /// restricted key with read access to balance transactions and charges
    /// is enough; the node only issues GETs.
    pub stripe: Vec<StripeCfg>,
    pub apify: Option<ApifyCfg>,
    pub x402: Option<X402Cfg>,
    /// Known recurring costs (hosting, subscriptions), accrued per month.
    pub fixed_costs: Vec<FixedCost>,
    pub discovery: DiscoveryCfg,
    pub strategy: StrategyDefaults,
    /// Optional: `cost_usd` of each `throng run` result.json under this
    /// directory is recorded as model spend (off unless set).
    pub throng_runs_dir: Option<PathBuf>,
    /// Experiment start (RFC 3339, e.g. `2026-12-15T11:35:40Z`). Realized net
    /// for scoring and the spendable balance count only entries at or after
    /// it that the node's own strategies earned or spent (plus its own model
    /// calls and spending). Everything older, and all company income the node
    /// did not attribute to itself, is shown for context only and is never
    /// spendable. Unset: the node's first 0.5.5 tick (kept in `state.json`).
    pub epoch: Option<String>,
    /// The executor: how cleared jobs reach throng's router and come back
    /// with outcomes. Unset `router_url`: jobs are only written to `jobs.jsonl`.
    pub executor: crate::executor::ExecutorCfg,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StripeCfg {
    pub key_env: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ApifyCfg {
    pub token_env: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct X402Cfg {
    /// The payout wallet (`throng economy init --wallet`). Empty: not read.
    pub wallet: String,
    /// USDC on Base.
    pub usdc: String,
    pub rpc_url: String,
    /// First block to scan; default: `lookback_days` before the head.
    pub start_block: Option<u64>,
    pub lookback_days: u64,
    /// Max block span per eth_getLogs call.
    pub chunk: u64,
    /// Blocks behind the head before a receipt counts as settled.
    pub confirmations: u64,
    /// Senders whose transfers are our own money moving (never income).
    pub own_wallets: Vec<String>,
    /// Max eth_getLogs calls per tick (the rest resumes next tick).
    pub max_calls_per_tick: u64,
    /// The router gateway's x402 settlements (`/etc/throng/settlements.jsonl`):
    /// an income transfer whose tx hash and amount match a settlement is
    /// attributed to the strategy whose route was paid.
    pub settlements_file: Option<std::path::PathBuf>,
}

impl Default for X402Cfg {
    fn default() -> Self {
        X402Cfg {
            wallet: String::new(),
            usdc: "0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913".into(),
            rpc_url: "https://base-rpc.publicnode.com".into(),
            start_block: None,
            lookback_days: 300,
            chunk: 49_000,
            confirmations: 64,
            own_wallets: vec![],
            max_calls_per_tick: 400,
            settlements_file: None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FixedCost {
    pub name: String,
    pub usd_per_month: f64,
    /// `YYYY-MM-DD`: first month charged.
    pub since: String,
    #[serde(default)]
    pub strategy: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct DiscoveryCfg {
    /// Hours between discovery passes (the ledger syncs every tick).
    pub every_hours: u64,
    /// Pages of 100 x402 Bazaar resources to read per pass.
    pub x402_pages: u64,
    /// Pages of 100 Apify Store Actors to read per pass.
    pub apify_pages: u64,
    /// Read open GitHub issues carrying a funded bounty label.
    pub bounties: bool,
    /// How many top candidates to validate per pass.
    pub validate_top: usize,
    /// Base blocks of payment history checked per validated x402 payee.
    pub validate_blocks: u64,
    /// `[discovery.ranking]`: demand-first ranking and its weights.
    pub ranking: crate::discovery::RankingCfg,
}

impl Default for DiscoveryCfg {
    fn default() -> Self {
        DiscoveryCfg { every_hours: 6, x402_pages: 5, apify_pages: 3, bounties: true, validate_top: 6, validate_blocks: 43_200, ranking: Default::default() }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct StrategyDefaults {
    /// Model budget of a new strategy, USD (from the daily model cap).
    pub budget_usd: f64,
    /// Days a strategy has to show realized net > 0.
    pub budget_days: u64,
    pub max_active: usize,
}

impl Default for StrategyDefaults {
    fn default() -> Self {
        StrategyDefaults { budget_usd: 1.0, budget_days: 30, max_active: 3 }
    }
}

impl Default for Config {
    fn default() -> Self {
        Config {
            policy: PolicyConfig::default(),
            stripe: vec![StripeCfg { key_env: "STRIPE_SECRET_KEY".into() }],
            apify: Some(ApifyCfg { token_env: "APIFY_TOKEN".into() }),
            x402: Some(X402Cfg::default()),
            fixed_costs: vec![],
            discovery: DiscoveryCfg::default(),
            strategy: StrategyDefaults::default(),
            throng_runs_dir: None,
            epoch: None,
            executor: crate::executor::ExecutorCfg::default(),
        }
    }
}

impl Config {
    pub fn path(home: &Path) -> PathBuf {
        home.join("economy.toml")
    }

    pub fn load(home: &Path) -> Result<Config> {
        let p = Config::path(home);
        match std::fs::read_to_string(&p) {
            Ok(t) => toml::from_str(&t).with_context(|| format!("parse {}", p.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
            Err(e) => Err(e).with_context(|| format!("read {}", p.display())),
        }
    }

    pub fn save(&self, home: &Path) -> Result<()> {
        crate::util::write_atomic(&Config::path(home), toml::to_string_pretty(self)?.as_bytes())
    }
}
