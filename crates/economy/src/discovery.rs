//! Opportunity discovery: existing demand with a payment path, read from open
//! marketplaces through their published APIs, then validated before any work.
//!
//! Sources:
//! * **x402 Bazaar** (Coinbase CDP discovery API): paid HTTP resources, each
//!   with its price, payee and the facilitator's 30-day paid-call and
//!   unique-payer counts. Grouped by category, this is observed demand with
//!   a settled payment mechanism. Income from an x402 endpoint lands in the
//!   wallet the ledger reads, so these are **measurable**.
//! * **Apify Store**: paid Actors with 30-day user counts. Real demand, but
//!   Apify has no earnings API, so income would land outside the ledger.
//! * **GitHub bounties**: open issues with a funded bounty label. Real payers,
//!   paid through the bounty platform, outside the ledger; and claiming one is
//!   a PR to someone else's repo.
//!
//! Validation (x402) checks the chain itself: USDC transfers to the incumbent
//! payee over the last day, a receipt sample for EIP-3009 settlement, distinct
//! payers, and a live 402 answer from the resource. Evidence (URL, time,
//! blake3 of the bytes, excerpt) is stored with each opportunity.
//!
//! Ranking (`[discovery.ranking]`): by default market heat first, a score
//! from measured demand only (distinct paying buyers, spend volume, momentum,
//! recency; more sellers never lowers it), then expected net per dollar and
//! per hour. Heat and estimates only order the work and size rewards; no
//! strategy is ever scored by them, only by the ledger.

use crate::connectors::{address_topic, classify_x402, topic_address, usdc_micros, TRANSFER_TOPIC};
use crate::http::Http;
use crate::ledger::{usd, Kind};
use crate::policy::speculation_terms;
use crate::util::{blake3_hex, now, parse_rfc3339};
use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

pub const BAZAAR: &str = "https://api.cdp.coinbase.com/platform/v2/x402/discovery/resources";
pub const BASE_USDC: &str = "0x833589fcd6edb6e08f4c7c32d4f71b54bda02913";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Evidence {
    pub url: String,
    pub fetched_at: u64,
    pub blake3: String,
    pub excerpt: String,
}

impl Evidence {
    pub fn of(url: &str, bytes: &[u8]) -> Evidence {
        Evidence { url: url.into(), fetched_at: now(), blake3: blake3_hex(bytes), excerpt: String::from_utf8_lossy(bytes).chars().take(300).collect() }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Validation {
    pub at: u64,
    pub ok: bool,
    /// USDC transfers to the payee in the window.
    pub payments_observed: u64,
    /// Of a receipt sample, how many settled through EIP-3009 (x402).
    pub x402_confirmed: u64,
    pub sampled: u64,
    pub distinct_payers: u64,
    pub volume_usd: f64,
    pub window_blocks: u64,
    /// The resource answered 402 with payment requirements.
    pub resource_402: bool,
    pub details: String,
    pub evidence: Vec<Evidence>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Opportunity {
    pub id: String,
    pub source: String,
    pub title: String,
    pub category: String,
    pub url: String,
    pub demand: String,
    pub payment: String,
    /// Income would land in a source the ledger reads.
    pub measurable: bool,
    pub price_usd: f64,
    /// Observed 30-day paid volume of the incumbents, USD.
    pub market_30d_usd: f64,
    pub sellers: u64,
    pub est_revenue_30d_usd: f64,
    pub est_cost_usd: f64,
    pub est_hours: f64,
    pub p_success: f64,
    pub net_per_usd: f64,
    pub net_per_hour: f64,
    /// The incumbent to validate against (payee, resource).
    #[serde(default)]
    pub incumbent: Option<(String, String)>,
    #[serde(default)]
    pub validation: Option<Validation>,
    #[serde(default)]
    pub rejected: Option<String>,
    pub discovered_at: u64,
    pub evidence: Vec<Evidence>,
    /// Measured demand in the market (never earnings).
    #[serde(default)]
    pub heat: Heat,
    /// The market's top payees by paid volume (on-chain demand is read from them).
    #[serde(default)]
    pub payees: Vec<String>,
}

/// Priors used only for ordering. Documented in docs/economy.md.
pub const CAPTURE_SHARE: f64 = 0.05;
pub const BUILD_HOURS: f64 = 6.0;
pub const BUILD_COST_USD: f64 = 1.0;

impl Opportunity {
    pub fn score(&mut self) {
        let ev = self.p_success * self.est_revenue_30d_usd - self.est_cost_usd;
        self.net_per_usd = ev / self.est_cost_usd.max(0.01);
        self.net_per_hour = ev / self.est_hours.max(0.1);
    }
    pub fn validated(&self) -> bool {
        self.validation.as_ref().is_some_and(|v| v.ok)
    }
}

/// Base produces a block every 2 seconds.
pub const BASE_BLOCKS_PER_DAY: u64 = 43_200;
/// A resource paid within this many days counts as live.
pub const RECENT_DAYS: u64 = 7;
/// Momentum is clamped to [1/MOMENTUM_MAX, MOMENTUM_MAX].
pub const MOMENTUM_MAX: f64 = 4.0;

/// Market heat: how many buyers are paying in a market right now, and how
/// much. Measured only (the Bazaar's facilitator counts and USDC transfers
/// on Base); never earnings and never an estimate. More sellers with paying
/// buyers is proof of a hot market, so competition never lowers it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Heat {
    /// Unique payers over the market's resources, last 30 days (Bazaar),
    /// weighted by repeat buying (one call per payer counts at 5%).
    pub buyers_30d: f64,
    /// Paid calls x price over the market's resources, last 30 days, same weighting.
    pub volume_30d_usd: f64,
    /// Of those, at resources paid within the last 7 days.
    pub buyers_30d_live: f64,
    pub volume_30d_live_usd: f64,
    pub sellers: u64,
    /// Sellers with a resource paid within the last 7 days.
    pub sellers_live: u64,
    /// USDC transfers to the market's top payees on Base, last `days` days.
    pub onchain: Option<Onchain>,
    /// The score, from the weights in `[discovery.ranking]`.
    pub score: f64,
}

/// Payments to a market's top payees, read from the chain.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Onchain {
    pub at: u64,
    pub payees: Vec<String>,
    /// Window asked for.
    pub days: f64,
    /// Share of the payee-blocks of the window actually read (1.0: all).
    pub coverage: f64,
    /// Distinct paying addresses.
    pub buyers: u64,
    pub payments: u64,
    pub volume_usd: f64,
    /// Volume in the newer and the older half of the window, over the payees
    /// read completely (momentum compares them).
    pub recent_usd: f64,
    pub older_usd: f64,
    pub calls: u64,
    pub note: String,
}

impl Onchain {
    /// Newer half over older half of the window; None with no payments.
    pub fn momentum(&self) -> Option<f64> {
        if self.older_usd > 0.0 {
            Some((self.recent_usd / self.older_usd).clamp(1.0 / MOMENTUM_MAX, MOMENTUM_MAX))
        } else if self.recent_usd > 0.0 {
            Some(MOMENTUM_MAX)
        } else {
            None
        }
    }
}

/// `[discovery.ranking]`: how opportunities are ordered, set by the owner.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RankingCfg {
    /// `demand` (default): market heat first, expected net second.
    /// `expected_net`: measurable and validated first, then expected net (0.5.9).
    pub mode: String,
    /// ln(1 + distinct on-chain buyers in the window).
    pub w_buyers_7d: f64,
    /// ln(1 + on-chain USD volume in the window).
    pub w_volume_7d: f64,
    /// ln(momentum): newer half of the window over the older half.
    pub w_momentum: f64,
    /// ln(1 + Bazaar 30-day buyers), recency weighted.
    pub w_buyers_30d: f64,
    /// ln(1 + Bazaar 30-day USD volume), recency weighted.
    pub w_volume_30d: f64,
    /// ln(1 + sellers paid in the last 7 days). Never negative: competition
    /// never lowers heat.
    pub w_sellers: f64,
    /// Weight of 30-day figures from resources not paid in the last 7 days.
    pub stale_weight: f64,
    /// On-chain window, days.
    pub onchain_days: f64,
    /// Top payees per market read on-chain.
    pub onchain_payees: usize,
    /// eth_getLogs calls per market per measurement (public RPC load).
    pub onchain_max_calls: u64,
    /// Scaling a strategy multiplies its budget by 2 x (1 + scale_bonus x
    /// its heat percentile among open strategies): hotter markets get more.
    pub scale_bonus: f64,
}

impl Default for RankingCfg {
    fn default() -> Self {
        RankingCfg {
            mode: "demand".into(),
            w_buyers_7d: 2.0,
            w_volume_7d: 1.0,
            w_momentum: 1.0,
            w_buyers_30d: 1.0,
            w_volume_30d: 0.5,
            w_sellers: 0.25,
            stale_weight: 0.25,
            onchain_days: 7.0,
            onchain_payees: 5,
            onchain_max_calls: 200,
            scale_bonus: 1.0,
        }
    }
}

impl RankingCfg {
    pub fn demand(&self) -> bool {
        !self.mode.eq_ignore_ascii_case("expected_net")
    }
}

/// The heat score of measured demand.
pub fn heat_score(h: &Heat, c: &RankingCfg) -> f64 {
    let ln1p = |x: f64| x.max(0.0).ln_1p();
    let stale = c.stale_weight.clamp(0.0, 1.0);
    let buyers = h.buyers_30d_live + stale * (h.buyers_30d - h.buyers_30d_live).max(0.0);
    let volume = h.volume_30d_live_usd + stale * (h.volume_30d_usd - h.volume_30d_live_usd).max(0.0);
    let mut s = c.w_buyers_30d * ln1p(buyers) + c.w_volume_30d * ln1p(volume) + c.w_sellers.max(0.0) * ln1p(h.sellers_live as f64);
    if let Some(o) = &h.onchain {
        s += c.w_buyers_7d * ln1p(o.buyers as f64) + c.w_volume_7d * ln1p(o.volume_usd);
        if let Some(m) = o.momentum() {
            s += c.w_momentum * m.ln();
        }
    }
    s.max(0.0)
}

/// The demand metrics of a heat, for status and the CLI.
pub fn heat_json(h: &Heat) -> Value {
    let oc = h.onchain.as_ref();
    json!({
        "score": (h.score * 1000.0).round() / 1000.0,
        "buyers_7d": oc.map(|o| o.buyers),
        "volume_7d_usd": oc.map(|o| (o.volume_usd * 100.0).round() / 100.0),
        "momentum": oc.and_then(|o| o.momentum()).map(|m| (m * 100.0).round() / 100.0),
        "onchain_days": oc.map(|o| o.days),
        "onchain_coverage": oc.map(|o| (o.coverage * 100.0).round() / 100.0),
        "buyers_30d": h.buyers_30d.round(),
        "buyers_30d_live": h.buyers_30d_live.round(),
        "volume_30d_usd": (h.volume_30d_usd * 100.0).round() / 100.0,
        "volume_30d_live_usd": (h.volume_30d_live_usd * 100.0).round() / 100.0,
        "sellers": h.sellers,
        "sellers_live": h.sellers_live,
    })
}

/// Heat of a set of Bazaar resources (one market), as of `at`.
pub fn market_heat(rs: &[&Resource], at: u64) -> Heat {
    let mut h = Heat::default();
    let mut sellers = BTreeSet::new();
    let mut live = BTreeSet::new();
    for r in rs {
        let w = repeat_factor(r.calls_30d, r.payers_30d);
        let (b, v) = (r.payers_30d * w, r.calls_30d * r.price_usd * w);
        h.buyers_30d += b;
        h.volume_30d_usd += v;
        sellers.insert(r.pay_to.as_str());
        if r.last_called.is_some_and(|t| at.saturating_sub(t) <= RECENT_DAYS * 86_400) {
            h.buyers_30d_live += b;
            h.volume_30d_live_usd += v;
            live.insert(r.pay_to.as_str());
        }
    }
    h.sellers = sellers.len() as u64;
    h.sellers_live = live.len() as u64;
    h
}

/// The payees with the most paid volume in a market, highest first.
pub fn top_payees(rs: &[&Resource], n: usize) -> Vec<String> {
    let mut by: BTreeMap<&str, f64> = BTreeMap::new();
    for r in rs.iter().filter(|r| !r.pay_to.is_empty()) {
        *by.entry(r.pay_to.as_str()).or_insert(0.0) += r.calls_30d * r.price_usd;
    }
    let mut v: Vec<(&str, f64)> = by.into_iter().collect();
    v.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal).then(a.0.cmp(b.0)));
    v.into_iter().take(n).map(|(p, _)| p.to_string()).collect()
}

/// Is this RPC error "too many results / range too large" (worth a smaller range)?
fn overflow_error(msg: &str) -> bool {
    let m = msg.to_ascii_lowercase();
    ["range", "limit", "exceed", "too many", "too large", "more than", "10000 results"].iter().any(|k| m.contains(k))
}

/// USDC transfers to `payees` over the last `days` days on Base, read
/// backwards from the head (newest first) with `eth_getLogs`. A range the
/// RPC refuses as too large is halved. At most `max_calls` calls; what was
/// not read lowers `coverage`, and momentum uses only payees read completely.
pub fn measure_onchain(http: &Http, rpc_url: &str, payees: &[String], days: f64, chunk: u64, max_calls: u64) -> Result<Onchain> {
    let head = u64::from_str_radix(http.rpc(rpc_url, "eth_blockNumber", json!([]))?.as_str().unwrap_or("0x0").trim_start_matches("0x"), 16)?;
    let want = ((days.max(0.01) * BASE_BLOCKS_PER_DAY as f64) as u64).max(1);
    let lo = head.saturating_sub(want - 1);
    let mid = head.saturating_sub(want / 2);
    let mut o = Onchain { at: now(), payees: payees.to_vec(), days, calls: 1, ..Default::default() };
    let mut senders = BTreeSet::new();
    let mut covered = 0u64;
    let chunk = chunk.clamp(1, 49_000);
    for p in payees {
        let mut hi = head;
        let mut span = chunk;
        let (mut rec, mut old) = (0i64, 0i64);
        let mut complete = false;
        loop {
            if o.calls >= max_calls.max(2) {
                o.note.push_str(&format!("call cap reached at {p}; "));
                break;
            }
            let a = hi.saturating_sub(span - 1).max(lo);
            o.calls += 1;
            let r =
                http.rpc(rpc_url, "eth_getLogs", json!([{"address": BASE_USDC, "topics": [TRANSFER_TOPIC, null, address_topic(p)], "fromBlock": format!("0x{a:x}"), "toBlock": format!("0x{hi:x}")}]));
            match r {
                Ok(logs) => {
                    for l in logs.as_array().cloned().unwrap_or_default() {
                        let amt = usdc_micros(l.get("data").and_then(|d| d.as_str()).unwrap_or("0x0")).unwrap_or(0);
                        let block = l.get("blockNumber").and_then(|b| b.as_str()).and_then(|b| u64::from_str_radix(b.trim_start_matches("0x"), 16).ok()).unwrap_or(head);
                        if let Some(s) = l.get("topics").and_then(|t| t.get(1)).and_then(|t| t.as_str()) {
                            senders.insert(topic_address(s));
                        }
                        o.payments += 1;
                        o.volume_usd += usd(amt);
                        if block >= mid {
                            rec += amt;
                        } else {
                            old += amt;
                        }
                    }
                    covered += hi - a + 1;
                    if a <= lo {
                        complete = true;
                        break;
                    }
                    hi = a - 1;
                    span = (span * 2).min(chunk);
                }
                Err(e) => {
                    let msg = format!("{e:#}");
                    if span > 1 && overflow_error(&msg) {
                        span /= 2;
                        continue;
                    }
                    o.note.push_str(&format!("{p}: {}; ", msg.chars().take(160).collect::<String>()));
                    break;
                }
            }
        }
        if complete {
            o.recent_usd += usd(rec);
            o.older_usd += usd(old);
        }
    }
    if covered == 0 && !payees.is_empty() {
        return Err(anyhow!("no block range could be read: {}", o.note));
    }
    o.buyers = senders.len() as u64;
    o.coverage = if payees.is_empty() { 0.0 } else { covered as f64 / (want * payees.len() as u64) as f64 };
    Ok(o)
}

/// Words that say what a proposal sells (for matching it to a market).
fn keywords(text: &str) -> BTreeSet<String> {
    const STOP: &[&str] = &[
        "with",
        "that",
        "this",
        "from",
        "your",
        "their",
        "agent",
        "agents",
        "call",
        "calls",
        "per",
        "paid",
        "pay",
        "payment",
        "x402",
        "usdc",
        "base",
        "service",
        "services",
        "endpoint",
        "endpoints",
        "sell",
        "sold",
        "throng",
        "https",
        "http",
        "www",
        "api",
        "apis",
        "and",
        "the",
        "for",
        "over",
        "into",
        "data",
    ];
    text.to_ascii_lowercase().split(|c: char| !c.is_ascii_alphanumeric()).filter(|w| w.len() >= 4 && !STOP.contains(w)).map(String::from).collect()
}

fn host_of(url: &str) -> Option<String> {
    let rest = url.trim().strip_prefix("https://").or_else(|| url.trim().strip_prefix("http://"))?;
    let h = rest.split(['/', '?', '#', ':']).next()?.to_ascii_lowercase();
    (h.contains('.') && !h.contains(' ')).then_some(h)
}

/// The market a proposal names, from the Bazaar resources the node read:
/// resources on the proposal's own host when there are any, else its
/// category's resources ordered by how many of its words they share.
/// Returns the market and how it was matched.
pub fn proposal_market<'a>(o: &Opportunity, market: &'a [Resource]) -> (Vec<&'a Resource>, &'static str) {
    let paid = |r: &&Resource| r.calls_30d > 0.0 && r.price_usd > 0.0 && !r.pay_to.is_empty();
    if let Some(h) = host_of(&o.url) {
        let on_host: Vec<&Resource> = market.iter().filter(paid).filter(|r| host_of(&r.url).is_some_and(|x| x == h || x.ends_with(&format!(".{h}")) || h.ends_with(&format!(".{x}")))).collect();
        if !on_host.is_empty() {
            return (on_host, "host");
        }
    }
    let words = keywords(&format!("{} {}", o.title, o.demand.split(" | ").next().unwrap_or("")));
    let overlap = |r: &Resource| {
        let t = format!("{} {}", r.description, r.url).to_ascii_lowercase();
        words.iter().filter(|w| t.contains(w.as_str())).count()
    };
    let mut rs: Vec<&Resource> = if o.category != "other" {
        market.iter().filter(paid).filter(|r| categorize(&format!("{} {}", r.description, r.url)) == o.category).collect()
    } else {
        // no category: only resources sharing at least two of its words
        market.iter().filter(paid).filter(|r| overlap(r) >= 2).collect()
    };
    rs.sort_by(|a, b| overlap(b).cmp(&overlap(a)).then((b.calls_30d * b.price_usd).partial_cmp(&(a.calls_30d * a.price_usd)).unwrap_or(std::cmp::Ordering::Equal)));
    (rs, if o.category != "other" { "category" } else { "keywords" })
}

/// A proposal that names no checkable incumbent gets one from the market
/// data (the top resource of its market, paid within the last 7 days when
/// possible), so it can be validated on-chain like a connector-found
/// opportunity. Only x402 proposals; any other rejection stays. Returns a
/// note when an incumbent was adopted.
pub fn adopt_incumbent(o: &mut Opportunity, market: &[Resource], at: u64, payees_n: usize) -> Option<String> {
    if o.source != "proposal" || !o.payment.starts_with("x402") {
        return None;
    }
    let (rs, how) = proposal_market(o, market);
    if rs.is_empty() {
        return None;
    }
    o.heat = Heat { onchain: o.heat.onchain.take(), ..market_heat(&rs, at) };
    o.sellers = o.heat.sellers.max(1);
    o.market_30d_usd = o.heat.volume_30d_usd;
    o.payees = top_payees(&rs, payees_n.max(1));
    if o.incumbent.is_some() || !o.rejected.as_deref().is_some_and(|r| r.starts_with("no validator")) {
        return None;
    }
    let live = |r: &&&Resource| r.last_called.is_some_and(|t| at.saturating_sub(t) <= RECENT_DAYS * 86_400);
    let top = rs.iter().find(live).or_else(|| rs.first())?;
    o.incumbent = Some((top.pay_to.clone(), top.url.clone()));
    o.rejected = None;
    o.measurable = true;
    if o.price_usd <= 0.0 {
        o.price_usd = top.price_usd;
    }
    Some(format!("incumbent {} at {} from the market data (matched by {how}, {} resources, {} sellers)", top.pay_to, top.url, rs.len(), o.heat.sellers))
}

const CATEGORIES: &[(&str, &[&str])] = &[
    ("web-search", &["search", "serp", "google results"]),
    ("web-scrape", &["scrape", "scraping", "crawl", "extract from url", "fetch page", "html to"]),
    ("llm-inference", &["llm", "chat completion", "gpt", "claude", "inference", "prompt", "summar"]),
    ("image-gen", &["image generation", "generate image", "text-to-image", "stable diffusion", "flux"]),
    ("weather", &["weather", "forecast"]),
    ("finance-data", &["stock", "sec filing", "edgar", "earnings", "financial", "company data", "fundamentals"]),
    ("crypto-data", &["token price", "onchain", "on-chain", "wallet", "token verdict", "dex", "holder"]),
    ("geo", &["geocod", "address", "maps", "ip lookup", "geolocation"]),
    ("documents", &["pdf", "ocr", "document", "convert"]),
    ("people-company", &["enrich", "lead", "contact", "linkedin", "email finder", "company lookup"]),
    ("news", &["news", "headline", "article"]),
    ("audio-video", &["transcri", "speech", "tts", "video", "audio"]),
    ("compliance", &["sanction", "ofac", "kyc", "aml", "restricted part", "compliance"]),
    ("dev-tools", &["code", "github", "repo", "npm", "package", "lint"]),
];

pub fn categorize(text: &str) -> String {
    let t = text.to_ascii_lowercase();
    CATEGORIES.iter().find(|(_, kws)| kws.iter().any(|k| t.contains(k))).map(|(c, _)| c.to_string()).unwrap_or_else(|| "other".into())
}

/// One Bazaar resource reduced to what ranking needs. Discovery keeps the
/// paid ones in `market.json`: proposals find their incumbents there.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Resource {
    pub url: String,
    pub description: String,
    pub price_usd: f64,
    pub pay_to: String,
    pub calls_30d: f64,
    pub payers_30d: f64,
    pub last_called: Option<u64>,
}

/// Base-USDC resources of a Bazaar page; speculation is dropped here.
pub fn parse_bazaar(page: &Value) -> (Vec<Resource>, u64) {
    let mut out = Vec::new();
    let mut dropped = 0;
    for it in page.get("items").and_then(|v| v.as_array()).cloned().unwrap_or_default() {
        let url = it.get("resource").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let description = it.get("description").and_then(|v| v.as_str()).unwrap_or("").to_string();
        if speculation_terms(&format!("{url} {description}")).is_some() {
            dropped += 1;
            continue;
        }
        let acc = it.get("accepts").and_then(|v| v.as_array()).cloned().unwrap_or_default();
        let Some(a) = acc.iter().find(|a| {
            let net = a.get("network").and_then(|v| v.as_str()).unwrap_or("");
            (net == "eip155:8453" || net == "base") && a.get("asset").and_then(|v| v.as_str()).is_some_and(|s| s.eq_ignore_ascii_case(BASE_USDC))
        }) else {
            continue;
        };
        let amt = a.get("amount").or_else(|| a.get("maxAmountRequired")).and_then(|v| v.as_str()).and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0) / 1e6;
        let q = it.get("quality").cloned().unwrap_or(Value::Null);
        out.push(Resource {
            url,
            description,
            price_usd: amt,
            pay_to: a.get("payTo").and_then(|v| v.as_str()).unwrap_or("").to_ascii_lowercase(),
            calls_30d: q.get("l30DaysTotalCalls").and_then(|v| v.as_f64()).unwrap_or(0.0),
            payers_30d: q.get("l30DaysUniquePayers").and_then(|v| v.as_f64()).unwrap_or(0.0),
            last_called: q.get("lastCalledAt").and_then(|v| v.as_str()).and_then(parse_rfc3339),
        });
    }
    (out, dropped)
}

/// Repeat buying is the recurring-demand signal: calls per payer. One call
/// per payer looks like a test or farmed traffic and is weighted down.
pub fn repeat_factor(calls: f64, payers: f64) -> f64 {
    if payers <= 0.0 {
        return 0.0;
    }
    ((calls / payers) - 1.0).clamp(0.05, 1.0)
}

/// Group resources into one opportunity per category.
pub fn x402_opportunities(resources: &[Resource], at: u64) -> Vec<Opportunity> {
    let mut by: BTreeMap<String, Vec<&Resource>> = BTreeMap::new();
    for r in resources.iter().filter(|r| r.price_usd > 0.0 && r.calls_30d > 0.0) {
        by.entry(categorize(&format!("{} {}", r.description, r.url))).or_default().push(r);
    }
    let mut out = Vec::new();
    for (cat, rs) in by {
        let market: f64 = rs.iter().map(|r| r.calls_30d * r.price_usd * repeat_factor(r.calls_30d, r.payers_30d)).sum();
        let raw: f64 = rs.iter().map(|r| r.calls_30d * r.price_usd).sum();
        let sellers: BTreeSet<&str> = rs.iter().map(|r| r.pay_to.as_str()).collect();
        let mut prices: Vec<f64> = rs.iter().map(|r| r.price_usd).collect();
        prices.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let median = prices[prices.len() / 2];
        let top = rs.iter().max_by(|a, b| (a.calls_30d * a.price_usd).partial_cmp(&(b.calls_30d * b.price_usd)).unwrap()).unwrap();
        let calls: f64 = rs.iter().map(|r| r.calls_30d).sum();
        let payers: f64 = rs.iter().map(|r| r.payers_30d).sum();
        let share = CAPTURE_SHARE / (sellers.len() as f64).sqrt().max(1.0);
        let mut o = Opportunity {
            id: format!("op-x402-{cat}"),
            source: "x402-bazaar".into(),
            title: format!("x402 endpoint in {cat}"),
            category: cat.clone(),
            url: top.url.clone(),
            demand: format!("{} resources from {} sellers: {:.0} paid calls / {:.0} payers in 30 days, ${raw:.2} gross, ${market:.2} repeat-weighted", rs.len(), sellers.len(), calls, payers),
            payment: format!("x402 exact scheme, USDC on Base, median price ${median:.4}"),
            measurable: true,
            price_usd: median,
            market_30d_usd: market,
            sellers: sellers.len() as u64,
            est_revenue_30d_usd: market * share,
            est_cost_usd: BUILD_COST_USD,
            est_hours: BUILD_HOURS,
            p_success: 0.3,
            net_per_usd: 0.0,
            net_per_hour: 0.0,
            incumbent: Some((top.pay_to.clone(), top.url.clone())),
            validation: None,
            rejected: None,
            discovered_at: at,
            evidence: vec![],
            heat: market_heat(&rs, at),
            payees: top_payees(&rs, 10),
        };
        if cat == "other" {
            o.p_success = 0.1;
        }
        if cat == "crypto-data" {
            // token prices, wallet and DEX data are sold to traders: speculative crypto is banned
            o.rejected = Some("serves speculative crypto trading (banned for good)".into());
        }
        o.score();
        out.push(o);
    }
    out
}

/// x402 opportunities, the Base-USDC resources read (the market data) and a note.
pub fn discover_x402(http: &Http, pages: u64) -> Result<(Vec<Opportunity>, Vec<Resource>, String)> {
    let mut all = Vec::new();
    let mut dropped = 0;
    let mut ev = Vec::new();
    let mut total = 0;
    for p in 0..pages {
        let url = format!("{BAZAAR}?limit=100&offset={}", p * 100);
        let v = http.get_api(&url, &[])?;
        total = v.get("pagination").and_then(|p| p.get("total")).and_then(|t| t.as_u64()).unwrap_or(0);
        let bytes = serde_json::to_vec(&v)?;
        ev.push(Evidence::of(&url, &bytes));
        let (rs, d) = parse_bazaar(&v);
        dropped += d;
        if rs.is_empty() && d == 0 {
            break;
        }
        all.extend(rs);
    }
    let mut ops = x402_opportunities(&all, now());
    for o in &mut ops {
        o.evidence = ev.clone();
    }
    let note = format!("x402 Bazaar: {} Base-USDC resources read of {total} listed; {dropped} speculative resources dropped", all.len());
    Ok((ops, all, note))
}

/// Apify Store: paid Actors with recent users. Not measurable (no earnings API).
pub fn discover_apify(http: &Http, pages: u64) -> Result<(Vec<Opportunity>, String)> {
    let mut by: BTreeMap<String, (f64, u64, f64, String)> = BTreeMap::new();
    let mut ev = Vec::new();
    let mut n = 0;
    for p in 0..pages {
        let url = format!("https://api.apify.com/v2/store?limit=100&offset={}&sortBy=popularity", p * 100);
        let v = http.get_api(&url, &[])?;
        ev.push(Evidence::of(&url, &serde_json::to_vec(&v)?));
        let items = v.get("data").and_then(|d| d.get("items")).and_then(|i| i.as_array()).cloned().unwrap_or_default();
        if items.is_empty() {
            break;
        }
        for it in items {
            let model = it.get("currentPricingInfo").and_then(|p| p.get("pricingModel")).and_then(|v| v.as_str()).unwrap_or("FREE");
            if model == "FREE" {
                continue;
            }
            let text = format!("{} {}", it.get("title").and_then(|v| v.as_str()).unwrap_or(""), it.get("description").and_then(|v| v.as_str()).unwrap_or(""));
            if speculation_terms(&text).is_some() {
                continue;
            }
            n += 1;
            let users = it.get("stats").and_then(|s| s.get("totalUsers30Days")).and_then(|v| v.as_f64()).unwrap_or(0.0);
            let rating = it.get("stats").and_then(|s| s.get("actorReviewRating")).and_then(|v| v.as_f64()).unwrap_or(0.0);
            let cat = it.get("categories").and_then(|c| c.get(0)).and_then(|v| v.as_str()).unwrap_or("OTHER").to_ascii_lowercase();
            let e = by.entry(cat).or_insert((0.0, 0, 5.0, String::new()));
            e.0 += users;
            e.1 += 1;
            e.2 = e.2.min(if rating > 0.0 { rating } else { 5.0 });
            if e.3.is_empty() {
                e.3 = format!("https://apify.com/{}/{}", it.get("username").and_then(|v| v.as_str()).unwrap_or(""), it.get("name").and_then(|v| v.as_str()).unwrap_or(""));
            }
        }
    }
    let at = now();
    let ops = by
        .into_iter()
        .map(|(cat, (users, actors, min_rating, url))| {
            let mut o = Opportunity {
                id: format!("op-apify-{cat}"),
                source: "apify-store".into(),
                title: format!("paid Apify Actor in {cat}"),
                category: cat,
                url,
                demand: format!("{actors} paid Actors with {users:.0} users in 30 days (lowest rating {min_rating:.1})"),
                payment: "Apify Store monetization (pay-per-event / per-result / rental), paid out by Apify".into(),
                measurable: false,
                price_usd: 0.0,
                market_30d_usd: 0.0,
                sellers: actors,
                est_revenue_30d_usd: 0.0,
                est_cost_usd: BUILD_COST_USD,
                est_hours: BUILD_HOURS * 2.0,
                p_success: 0.2,
                net_per_usd: 0.0,
                net_per_hour: 0.0,
                incumbent: None,
                validation: None,
                rejected: Some("income lands outside the ledger: Apify publishes no earnings or payout API".into()),
                discovered_at: at,
                evidence: ev.clone(),
                heat: Heat { sellers: actors, ..Default::default() },
                payees: vec![],
            };
            o.score();
            o
        })
        .collect();
    Ok((ops, format!("Apify Store: {n} paid Actors read")))
}

/// Dollar amount in a bounty label or title ("$250", "💎 $1,000 bounty").
pub fn bounty_amount(text: &str) -> Option<f64> {
    let re = regex::Regex::new(r"\$\s?([0-9][0-9,]*(?:\.[0-9]{1,2})?)").unwrap();
    re.captures_iter(text).filter_map(|c| c[1].replace(',', "").parse::<f64>().ok()).fold(None, |m, x| Some(m.map_or(x, |m: f64| m.max(x))))
}

pub fn discover_bounties(http: &Http) -> Result<(Vec<Opportunity>, String)> {
    let url = "https://api.github.com/search/issues?q=label:%22%F0%9F%92%8E+Bounty%22+state:open+is:issue+no:assignee&sort=updated&order=desc&per_page=50";
    let v = http.get_api(url, &[])?;
    let ev = Evidence::of(url, &serde_json::to_vec(&v)?);
    let total = v.get("total_count").and_then(|t| t.as_u64()).unwrap_or(0);
    let at = now();
    let mut ops = Vec::new();
    for it in v.get("items").and_then(|i| i.as_array()).cloned().unwrap_or_default() {
        let title = it.get("title").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let labels: Vec<String> = it.get("labels").and_then(|l| l.as_array()).map(|a| a.iter().filter_map(|l| l.get("name").and_then(|n| n.as_str()).map(String::from)).collect()).unwrap_or_default();
        let amount = bounty_amount(&format!("{title} {}", labels.join(" "))).unwrap_or(0.0);
        if amount <= 0.0 || speculation_terms(&title).is_some() {
            continue;
        }
        let html = it.get("html_url").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let comments = it.get("comments").and_then(|v| v.as_u64()).unwrap_or(0);
        let mut o = Opportunity {
            id: format!("op-bounty-{}", &blake3_hex(html.as_bytes())[..10]),
            source: "github-bounty".into(),
            title: format!("bounty: {}", title.chars().take(80).collect::<String>()),
            category: "bounty".into(),
            url: html,
            demand: format!("funded bounty ${amount:.0}, {comments} comments (competing claims)"),
            payment: "paid by the bounty platform on merge".into(),
            measurable: false,
            price_usd: amount,
            market_30d_usd: amount,
            sellers: comments,
            est_revenue_30d_usd: amount,
            est_cost_usd: 2.0,
            est_hours: 8.0,
            p_success: (0.5 / (1.0 + comments as f64 / 3.0)).max(0.02),
            net_per_usd: 0.0,
            net_per_hour: 0.0,
            incumbent: None,
            validation: None,
            rejected: Some("payout lands outside the ledger, and the payout is not readable".into()),
            discovered_at: at,
            evidence: vec![ev.clone()],
            heat: Heat::default(),
            payees: vec![],
        };
        o.score();
        ops.push(o);
    }
    let n = ops.len();
    Ok((ops, format!("GitHub bounties: {total} open unassigned issues with a funded bounty label; {n} with an amount")))
}

/// Validate an x402 opportunity against the chain and the live resource.
pub fn validate_x402(http: &Http, rpc_url: &str, window_blocks: u64, o: &mut Opportunity) -> Result<()> {
    let (payee, resource) = o.incumbent.clone().ok_or_else(|| anyhow!("no incumbent to validate"))?;
    let mut v = Validation { at: now(), ..Default::default() };
    let head = u64::from_str_radix(http.rpc(rpc_url, "eth_blockNumber", json!([]))?.as_str().unwrap_or("0x0").trim_start_matches("0x"), 16)?;
    let from = head.saturating_sub(window_blocks.min(49_000));
    let query = |a: u64, b: u64| {
        http.rpc(rpc_url, "eth_getLogs", json!([{"address": BASE_USDC, "topics": [TRANSFER_TOPIC, null, address_topic(&payee)], "fromBlock": format!("0x{a:x}"), "toBlock": format!("0x{b:x}")}]))
    };
    v.window_blocks = head - from;
    let logs = match query(from, head) {
        Ok(l) => l,
        // A busy payee overflows the RPC's result cap; the error names a range that fits.
        Err(e) => {
            let msg = format!("{e:#}");
            let re = regex::Regex::new(r"retry with the range (\d+)-(\d+)").unwrap();
            let c = re.captures(&msg).ok_or(e)?;
            let (a, b): (u64, u64) = (c[1].parse()?, c[2].parse()?);
            v.window_blocks = b.saturating_sub(a).max(1);
            v.details.push_str(&format!("payee too busy for one query; window cut to {} blocks; ", v.window_blocks));
            query(a, b)?
        }
    };
    let logs = logs.as_array().cloned().unwrap_or_default();
    v.payments_observed = logs.len() as u64;
    let mut payers = BTreeSet::new();
    let mut vol = 0i64;
    for l in &logs {
        if let Some(s) = l.get("topics").and_then(|t| t.get(1)).and_then(|t| t.as_str()) {
            payers.insert(topic_address(s));
        }
        vol += usdc_micros(l.get("data").and_then(|d| d.as_str()).unwrap_or("0x0")).unwrap_or(0);
    }
    v.distinct_payers = payers.len() as u64;
    v.volume_usd = usd(vol);
    for l in logs.iter().rev().take(3) {
        let tx = l.get("transactionHash").and_then(|t| t.as_str()).unwrap_or("");
        let sender = l.get("topics").and_then(|t| t.get(1)).and_then(|t| t.as_str()).map(topic_address).unwrap_or_default();
        let rc = http.rpc(rpc_url, "eth_getTransactionReceipt", json!([tx]))?;
        v.sampled += 1;
        if classify_x402(&rc, BASE_USDC, &sender, &[]) == Kind::Income {
            v.x402_confirmed += 1;
        }
    }
    v.evidence.push(Evidence::of(&format!("{rpc_url}#eth_getLogs:{payee}:{from}-{head}"), serde_json::to_string(&logs)?.as_bytes()));
    match http.get_public(&resource) {
        Ok(r) => {
            v.resource_402 = r.status == 402;
            v.evidence.push(Evidence::of(&resource, &r.body));
            if !v.resource_402 {
                v.details.push_str(&format!("resource answered HTTP {}; ", r.status));
            }
        }
        Err(e) => v.details.push_str(&format!("resource not checked: {e}; ")),
    }
    v.ok = v.payments_observed > 0 && v.x402_confirmed > 0 && v.distinct_payers > 0;
    v.details.push_str(&format!(
        "{} USDC payments from {} payers (${:.2}) to the incumbent in the last {} blocks; {}/{} sampled settled via EIP-3009",
        v.payments_observed, v.distinct_payers, v.volume_usd, v.window_blocks, v.x402_confirmed, v.sampled
    ));
    if v.ok {
        // Daily on-chain volume replaces the Bazaar estimate for the incumbent.
        let daily = v.volume_usd * (43_200.0 / v.window_blocks.max(1) as f64);
        o.est_revenue_30d_usd = o.est_revenue_30d_usd.max(daily * 30.0 * CAPTURE_SHARE / (o.sellers as f64).sqrt().max(1.0));
        o.p_success = (o.p_success + 0.1).min(0.6);
    } else {
        o.rejected = Some(format!("validation failed: {}", v.details));
    }
    o.validation = Some(v);
    o.score();
    Ok(())
}

/// A proposed opportunity from outside the node's connectors (the router's
/// objective job, an operator): kept in `inbox.jsonl` and judged by the
/// node's own rules. It can become a strategy only when the node validates
/// real payments on its payment path, exactly like a connector-found one.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Proposal {
    pub title: String,
    pub description: String,
    pub payment: ProposalPayment,
    /// URLs showing real buyers or payments.
    pub buyer_evidence: Vec<String>,
    pub expected_margin: String,
    pub capabilities_needed: Vec<String>,
    /// Who proposed it (router job id, `cli`).
    pub source: String,
    pub received_at: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProposalPayment {
    /// `x402`, `stripe` or anything else.
    pub rail: String,
    /// x402: an incumbent seller's payout address (validated on-chain).
    pub payee: String,
    /// x402: the incumbent's paid resource (checked for a 402 answer).
    pub resource: String,
    pub price_usd: f64,
}

/// The ```opportunity blocks of a report, as proposals.
pub fn parse_proposals(report: &str, source: &str) -> (Vec<Proposal>, Vec<String>) {
    let (mut out, mut errs) = (vec![], vec![]);
    let mut rest = report;
    while let Some(i) = rest.find("```opportunity") {
        let after = &rest[i + "```opportunity".len()..];
        let Some(end) = after.find("```") else { break };
        match serde_json::from_str::<Proposal>(after[..end].trim()) {
            Ok(mut p) if !p.title.trim().is_empty() => {
                p.source = source.into();
                out.push(p);
            }
            Ok(_) => errs.push("an opportunity block without a title".into()),
            Err(e) => errs.push(format!("an opportunity block is not JSON of the expected shape: {e}")),
        }
        rest = &after[end + 3..];
    }
    (out, errs)
}

/// A proposal as an opportunity. Only x402 proposals that name an incumbent
/// payee can be validated (on-chain payments to it); every other rail stays
/// unvalidated, so it can never become a strategy here.
pub fn proposal_opportunity(p: &Proposal, at: u64) -> Opportunity {
    let rail = p.payment.rail.trim().to_ascii_lowercase();
    let text = format!("{} {} {}", p.title, p.description, p.payment.resource);
    let category = categorize(&text);
    let id = format!("op-prop-{}", &blake3_hex(format!("{}|{}|{}", p.title.trim().to_ascii_lowercase(), p.payment.payee.to_ascii_lowercase(), p.payment.resource).as_bytes())[..10]);
    let payee_ok = p.payment.payee.len() == 42 && p.payment.payee.starts_with("0x") && p.payment.payee[2..].chars().all(|c| c.is_ascii_hexdigit());
    let incumbent = (rail == "x402" && payee_ok && p.payment.resource.starts_with("https://")).then(|| (p.payment.payee.to_ascii_lowercase(), p.payment.resource.clone()));
    let mut o = Opportunity {
        id,
        source: "proposal".into(),
        title: p.title.chars().take(160).collect(),
        category: category.clone(),
        url: p.payment.resource.clone(),
        demand: format!(
            "proposed by {}: {} | expected margin: {} | needs: {} | buyer evidence: {}",
            if p.source.is_empty() { "?" } else { &p.source },
            p.description.chars().take(600).collect::<String>(),
            p.expected_margin.chars().take(200).collect::<String>(),
            if p.capabilities_needed.is_empty() { "-".to_string() } else { p.capabilities_needed.join(", ") },
            p.buyer_evidence.iter().take(5).cloned().collect::<Vec<_>>().join(" ")
        ),
        payment: format!("{} (proposed{})", if rail.is_empty() { "unknown rail" } else { &rail }, if p.payment.price_usd > 0.0 { format!(", ${:.4}", p.payment.price_usd) } else { String::new() }),
        measurable: rail == "x402" || rail == "stripe",
        price_usd: p.payment.price_usd.max(0.0),
        market_30d_usd: 0.0,
        sellers: 1,
        est_revenue_30d_usd: 0.0,
        est_cost_usd: BUILD_COST_USD,
        est_hours: BUILD_HOURS,
        p_success: 0.3,
        net_per_usd: 0.0,
        net_per_hour: 0.0,
        incumbent,
        validation: None,
        rejected: None,
        discovered_at: at,
        evidence: p.buyer_evidence.iter().take(5).map(|u| Evidence { url: u.clone(), fetched_at: 0, blake3: String::new(), excerpt: "cited by the proposer, not fetched".into() }).collect(),
        heat: Heat::default(),
        payees: vec![],
    };
    if let Some((payee, _)) = &o.incumbent {
        o.payees = vec![payee.clone()];
    }
    if let Some(t) = speculation_terms(&text) {
        o.rejected = Some(format!("speculation is banned (matched {t})"));
    } else if category == "crypto-data" {
        o.rejected = Some("crypto-data is sold to traders (speculative crypto is banned)".into());
    } else if o.incumbent.is_none() {
        o.rejected = Some(format!(
            "no validator for this proposal (rail {:?}; x402 needs an incumbent payee 0x... and its https resource): it cannot be validated against real payments",
            if rail.is_empty() { "?" } else { &rail }
        ));
    }
    o.score();
    o
}

/// Order opportunities (and refresh each one's heat score).
///
/// * `demand` (default): not rejected and measurable first, then market heat,
///   then expected net per dollar and per hour. Validation is not a sort
///   key: it is the gate a strategy must pass before it opens, and the node
///   validates in this order, hottest first.
/// * `expected_net`: measurable and validated first, then expected net per
///   dollar, per hour (the 0.5.9 order).
pub fn rank(ops: &mut [Opportunity], cfg: &RankingCfg) {
    for o in ops.iter_mut() {
        o.heat.score = heat_score(&o.heat, cfg);
    }
    let desc = |a: f64, b: f64| b.partial_cmp(&a).unwrap_or(std::cmp::Ordering::Equal);
    let net = |a: &Opportunity, b: &Opportunity| desc(a.net_per_usd, b.net_per_usd).then(desc(a.net_per_hour, b.net_per_hour));
    if cfg.demand() {
        ops.sort_by(|a, b| {
            let k = |o: &Opportunity| (o.rejected.is_none(), o.measurable);
            k(b).cmp(&k(a)).then(desc(a.heat.score, b.heat.score)).then(net(a, b)).then(a.id.cmp(&b.id))
        });
    } else {
        ops.sort_by(|a, b| {
            let k = |o: &Opportunity| (o.rejected.is_none(), o.measurable, o.validated());
            k(b).cmp(&k(a)).then(net(a, b))
        });
    }
}

/// May a strategy open on this opportunity? Always: measurable, validated
/// against real payments, not rejected. Then `demand` needs measured heat,
/// `expected_net` a positive expected net.
pub fn may_open(o: &Opportunity, cfg: &RankingCfg) -> bool {
    o.measurable && o.validated() && o.rejected.is_none() && if cfg.demand() { o.heat.score > 0.0 } else { o.net_per_usd > 0.0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page() -> Value {
        json!({"items":[
            {"resource":"https://a.example/api/weather","description":"Weather forecast by city","accepts":[{"network":"eip155:8453","asset":"0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913","amount":"10000","payTo":"0xAAA"}],"quality":{"l30DaysTotalCalls":3000,"l30DaysUniquePayers":300}},
            {"resource":"https://b.example/api/send-native","description":"Pay the swap execution fee","accepts":[{"network":"eip155:8453","asset":"0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913","amount":"50000","payTo":"0xBBB"}],"quality":{"l30DaysTotalCalls":10000,"l30DaysUniquePayers":10000}},
            {"resource":"https://c.example/sol","description":"Weather on solana","accepts":[{"network":"solana:x","asset":"So1","amount":"1","payTo":"x"}]},
            {"resource":"https://d.example/w2","description":"weather history","accepts":[{"network":"eip155:8453","asset":"0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913","amount":"20000","payTo":"0xDDD"}],"quality":{"l30DaysTotalCalls":100,"l30DaysUniquePayers":100}}
        ]})
    }

    #[test]
    fn bazaar_parsing_drops_speculation_and_other_chains() {
        let (rs, dropped) = parse_bazaar(&page());
        assert_eq!(dropped, 1);
        assert_eq!(rs.len(), 2);
        assert_eq!(rs[0].price_usd, 0.01);
        let ops = x402_opportunities(&rs, 0);
        assert_eq!(ops.len(), 1);
        let o = &ops[0];
        assert_eq!(o.category, "weather");
        assert_eq!(o.sellers, 2);
        assert!(o.measurable);
        // 3000 calls * $0.01 * repeat(10x -> 1.0) + 100 * $0.02 * 0.05
        assert!((o.market_30d_usd - (30.0 + 0.1)).abs() < 1e-9, "{}", o.market_30d_usd);
        assert_eq!(o.incumbent.as_ref().unwrap().0, "0xaaa");
    }

    #[test]
    fn proposals_parse_and_only_validatable_ones_can_qualify() {
        let r = "Report.\n```opportunity\n{\"title\":\"PDF to text API\",\"description\":\"convert pdf documents\",\"payment\":{\"rail\":\"x402\",\"payee\":\"0x1111111111111111111111111111111111111111\",\"resource\":\"https://pdf.example.com/convert\",\"price_usd\":0.01},\"buyer_evidence\":[\"https://x402scan.example/pdf\"],\"expected_margin\":\"80%\",\"capabilities_needed\":[\"public_inbound_endpoint\"]}\n```\nand\n```opportunity\n{\"title\":\"consulting\",\"payment\":{\"rail\":\"invoice\"}}\n```\n```opportunity\nnot json\n```\n```opportunity\n{\"title\":\"memecoin sniper bot\",\"payment\":{\"rail\":\"x402\",\"payee\":\"0x1111111111111111111111111111111111111111\",\"resource\":\"https://a.example/x\"}}\n```";
        let (ps, errs) = parse_proposals(r, "router:j1");
        assert_eq!(ps.len(), 3);
        assert_eq!(errs.len(), 1);
        assert_eq!(ps[0].source, "router:j1");
        let a = proposal_opportunity(&ps[0], 1);
        assert_eq!(a.source, "proposal");
        assert_eq!(a.category, "documents");
        assert!(a.measurable && a.rejected.is_none() && !a.validated(), "{a:?}");
        assert_eq!(a.incumbent.as_ref().unwrap().0, "0x1111111111111111111111111111111111111111");
        assert!(a.demand.contains("public_inbound_endpoint"));
        assert_eq!(proposal_opportunity(&ps[0], 2).id, a.id, "stable id: the same proposal twice is one opportunity");
        let b = proposal_opportunity(&ps[1], 1);
        assert!(b.rejected.as_deref().unwrap().contains("no validator"));
        let c = proposal_opportunity(&ps[2], 1);
        assert!(c.rejected.as_deref().unwrap().contains("speculation"));
    }

    #[test]
    fn ranking_puts_measurable_validated_first() {
        let (rs, _) = parse_bazaar(&page());
        let mut ops = x402_opportunities(&rs, 0);
        let mut apify = ops[0].clone();
        apify.id = "a".into();
        apify.measurable = false;
        apify.net_per_usd = 1e9;
        ops.push(apify);
        rank(&mut ops, &RankingCfg { mode: "expected_net".into(), ..Default::default() });
        assert!(ops[0].measurable);
        rank(&mut ops, &RankingCfg::default());
        assert!(ops[0].measurable);
    }

    #[test]
    fn crypto_data_is_rejected() {
        let r = Resource {
            url: "https://t.example/token-price".into(),
            description: "Token price and holder data".into(),
            price_usd: 0.01,
            pay_to: "0x1".into(),
            calls_30d: 10.0,
            payers_30d: 2.0,
            last_called: None,
        };
        let ops = x402_opportunities(&[r], 0);
        assert_eq!(ops[0].category, "crypto-data");
        assert!(ops[0].rejected.is_some());
    }

    fn res(url: &str, desc: &str, pay_to: &str, calls: f64, payers: f64, price: f64, last: Option<u64>) -> Resource {
        Resource { url: url.into(), description: desc.into(), price_usd: price, pay_to: pay_to.into(), calls_30d: calls, payers_30d: payers, last_called: last }
    }

    #[test]
    fn heat_counts_buyers_volume_recency_and_never_penalizes_sellers() {
        let at = 100 * 86_400;
        let fresh = Some(at - 86_400);
        let stale = Some(at - 20 * 86_400);
        let a = res("https://a.example/w", "weather", "0xa", 300.0, 100.0, 0.01, fresh);
        let b = res("https://b.example/w", "weather", "0xb", 300.0, 100.0, 0.01, stale);
        let h = market_heat(&[&a, &b], at);
        assert_eq!((h.sellers, h.sellers_live), (2, 1));
        assert_eq!((h.buyers_30d, h.buyers_30d_live), (200.0, 100.0));
        let c = RankingCfg::default();
        // recency: the same market paid this week is hotter than one paid weeks ago
        let all_fresh = market_heat(&[&a, &res("https://b.example/w", "weather", "0xb", 300.0, 100.0, 0.01, fresh)], at);
        assert!(heat_score(&all_fresh, &c) > heat_score(&h, &c));
        // more sellers with paying buyers: never lower (here: higher)
        let one = market_heat(&[&a], at);
        let mut two = one.clone();
        two.sellers_live = 2;
        two.sellers = 2;
        assert!(heat_score(&two, &c) > heat_score(&one, &c));
        let mut neg = c.clone();
        neg.w_sellers = -5.0;
        assert!(heat_score(&two, &neg) >= heat_score(&one, &neg), "a negative seller weight is ignored");
        // more distinct buyers and more volume: hotter
        let mut more = one.clone();
        more.buyers_30d_live *= 10.0;
        more.buyers_30d *= 10.0;
        assert!(heat_score(&more, &c) > heat_score(&one, &c));
        // on-chain: buyers, volume and momentum
        let oc = |buyers, vol, rec, old| Onchain { buyers, volume_usd: vol, recent_usd: rec, older_usd: old, days: 7.0, coverage: 1.0, ..Default::default() };
        let mut x = one.clone();
        x.onchain = Some(oc(50, 10.0, 5.0, 5.0));
        let mut y = one.clone();
        y.onchain = Some(oc(500, 10.0, 5.0, 5.0));
        assert!(heat_score(&y, &c) > heat_score(&x, &c));
        let mut rising = one.clone();
        rising.onchain = Some(oc(50, 10.0, 8.0, 2.0));
        let mut falling = one.clone();
        falling.onchain = Some(oc(50, 10.0, 2.0, 8.0));
        assert!(heat_score(&rising, &c) > heat_score(&x, &c) && heat_score(&x, &c) > heat_score(&falling, &c));
        assert_eq!(oc(1, 1.0, 1.0, 0.0).momentum(), Some(MOMENTUM_MAX));
        assert_eq!(oc(0, 0.0, 0.0, 0.0).momentum(), None);
        assert_eq!(heat_score(&Heat::default(), &c), 0.0);
    }

    #[test]
    fn demand_ranking_puts_the_hottest_measurable_market_first() {
        let at = 100 * 86_400;
        let t = Some(at - 3600);
        let mut rs = vec![];
        // weather: few sellers, few buyers, but a big expected net per seller
        rs.push(res("https://w.example/a", "weather forecast", "0xw", 3000.0, 30.0, 0.05, t));
        // search: crowded and hot (many sellers, many buyers)
        for i in 0..20 {
            rs.push(res(&format!("https://s{i}.example/q"), "web search api", &format!("0xs{i}"), 2000.0, 400.0, 0.01, t));
        }
        let mut ops = x402_opportunities(&rs, at);
        for o in &mut ops {
            o.validation = Some(Validation { ok: true, ..Default::default() });
        }
        let net = RankingCfg { mode: "expected_net".into(), ..Default::default() };
        rank(&mut ops, &net);
        let by_net: Vec<String> = ops.iter().map(|o| o.category.clone()).collect();
        let dem = RankingCfg::default();
        rank(&mut ops, &dem);
        assert_eq!(ops[0].category, "web-search", "demand: the crowded market with the most buyers first (net order was {by_net:?})");
        assert!(ops[0].heat.score > ops[1].heat.score);
        assert_eq!(ops[0].heat.sellers, 20);
        assert_eq!(ops[0].payees.len(), 10);
        assert!(may_open(&ops[0], &dem));
        let mut unvalidated = ops[0].clone();
        unvalidated.validation = None;
        assert!(!may_open(&unvalidated, &dem), "validation is still required");
        let mut cold = ops[0].clone();
        cold.heat = Heat::default();
        rank(&mut [cold.clone()], &dem);
        assert!(!may_open(&cold, &dem), "no measured demand, no strategy");
        let mut negative_net = ops[0].clone();
        negative_net.net_per_usd = -1.0;
        assert!(may_open(&negative_net, &dem) && !may_open(&negative_net, &net));
        // the setting round-trips through economy.toml
        let cfg: crate::config::Config = toml::from_str("[discovery.ranking]\nmode = \"expected_net\"\nw_buyers_7d = 3.0\n").unwrap();
        assert!(!cfg.discovery.ranking.demand());
        assert_eq!(cfg.discovery.ranking.w_buyers_7d, 3.0);
        assert_eq!(cfg.discovery.ranking.w_sellers, 0.25);
        assert!(crate::config::Config::default().discovery.ranking.demand());
    }

    #[test]
    fn proposals_without_a_payee_get_an_incumbent_from_the_market() {
        let at = 100 * 86_400;
        let market = vec![
            res("https://inference.taifoon.dev/v1/chat/completions", "LLM chat completions", "0x00000000000000000000000000000000000000aa", 5000.0, 400.0, 0.01, Some(at - 60)),
            res("https://other.example/llm", "llm inference gpt", "0x00000000000000000000000000000000000000bb", 9000.0, 300.0, 0.02, Some(at - 60)),
            res("https://pdf.example/convert", "pdf to text convert", "0x00000000000000000000000000000000000000cc", 100.0, 20.0, 0.01, Some(at - 60)),
        ];
        let block = |payee: &str, resource: &str, title: &str| {
            format!("```opportunity\n{{\"title\":\"{title}\",\"description\":\"sell it\",\"payment\":{{\"rail\":\"x402\",\"payee\":\"{payee}\",\"resource\":\"{resource}\",\"price_usd\":0.01}}}}\n```")
        };
        // named by host: that seller is the incumbent
        let (ps, _) = parse_proposals(&block("0x... (confirm from x402scan)", "https://inference.taifoon.dev/v1/chat/completions", "Pay-per-call LLM inference"), "router:j1");
        let mut a = proposal_opportunity(&ps[0], at);
        assert!(a.rejected.as_deref().unwrap().starts_with("no validator"));
        let n = adopt_incumbent(&mut a, &market, at, 5).expect("adopted");
        assert!(n.contains("host"), "{n}");
        assert!(a.rejected.is_none() && a.measurable);
        assert_eq!(a.incumbent.as_ref().unwrap().0, "0x00000000000000000000000000000000000000aa");
        assert!(a.heat.buyers_30d > 0.0 && !a.payees.is_empty());
        // named by category only: the category's top resource sharing its words
        let (ps, _) = parse_proposals(&block("", "unverified", "LLM inference for agents"), "router:j1");
        let mut b = proposal_opportunity(&ps[0], at);
        assert_eq!(b.category, "llm-inference");
        assert!(adopt_incumbent(&mut b, &market, at, 5).unwrap().contains("category"));
        assert!(b.incumbent.is_some());
        // no market for it: stays unvalidatable
        let (ps, _) = parse_proposals(&block("", "unverified", "Underwater basket weaving lessons"), "router:j1");
        let mut c = proposal_opportunity(&ps[0], at);
        assert!(adopt_incumbent(&mut c, &market, at, 5).is_none());
        assert!(c.rejected.is_some());
        // other rails and other rejections are left alone
        let (ps, _) = parse_proposals("```opportunity\n{\"title\":\"LLM inference invoices\",\"payment\":{\"rail\":\"invoice\"}}\n```", "cli");
        let mut d = proposal_opportunity(&ps[0], at);
        assert!(adopt_incumbent(&mut d, &market, at, 5).is_none() && d.incumbent.is_none());
        let (ps, _) = parse_proposals(&block("", "https://inference.taifoon.dev/v1/chat/completions", "LLM arbitrage bot"), "cli");
        let mut e = proposal_opportunity(&ps[0], at);
        adopt_incumbent(&mut e, &market, at, 5);
        assert!(e.rejected.as_deref().unwrap().contains("speculation") && e.incumbent.is_none());
    }

    #[test]
    fn onchain_demand_reads_the_window_and_halves_refused_ranges() {
        use crate::http::mock::Mock;
        let payer = "0x000000000000000000000000000000000000000000000000000000000000dead";
        let log = |block: u64, amt: u64| json!({"blockNumber": format!("0x{block:x}"), "data": format!("0x{amt:064x}"), "topics": [TRANSFER_TOPIC, payer, "0x0"]});
        let head = 1_000_000u64;
        let logs = json!([log(head - 10, 3_000_000), log(head - 40_000, 1_000_000)]);
        let m = Mock::default().route("https://rpc.example.com/#eth_blockNumber", 200, &json!({"result": format!("0x{head:x}")}).to_string()).route(
            "https://rpc.example.com/#eth_getLogs",
            200,
            &json!({"result": logs}).to_string(),
        );
        let mut h = Http::new(Box::new(m), &["rpc.example.com"]);
        h.skip_dns = true;
        h.min_interval = std::time::Duration::ZERO;
        let o = measure_onchain(&h, "https://rpc.example.com/", &["0x00000000000000000000000000000000000000aa".into()], 1.0, 49_000, 100).unwrap();
        // one day = 43,200 blocks: one 49k chunk covers it
        assert_eq!(o.calls, 2);
        assert_eq!(o.coverage, 1.0);
        assert_eq!((o.buyers, o.payments), (1, 2));
        assert!((o.volume_usd - 4.0).abs() < 1e-9);
        assert_eq!((o.recent_usd, o.older_usd), (3.0, 1.0));
        assert_eq!(o.momentum(), Some(3.0));
        // a call cap stops early: coverage drops and momentum stays out of it
        let o = measure_onchain(&h, "https://rpc.example.com/", &["0x00000000000000000000000000000000000000aa".into()], 7.0, 49_000, 3).unwrap();
        assert!(o.coverage < 1.0 && o.note.contains("cap"));
        assert_eq!((o.recent_usd, o.older_usd), (0.0, 0.0));
        // a range the RPC refuses as too large is halved until it fits, then gives up
        let m = Mock::default().route("https://rpc.example.com/#eth_blockNumber", 200, &json!({"result": format!("0x{head:x}")}).to_string()).route(
            "https://rpc.example.com/#eth_getLogs",
            200,
            &json!({"error": {"code": -32005, "message": "query returned more than 10000 results"}}).to_string(),
        );
        let mut h = Http::new(Box::new(m), &["rpc.example.com"]);
        h.skip_dns = true;
        h.min_interval = std::time::Duration::ZERO;
        let e = measure_onchain(&h, "https://rpc.example.com/", &["0x00000000000000000000000000000000000000aa".into()], 1.0, 16, 100).unwrap_err();
        assert!(e.to_string().contains("no block range"), "{e}");
    }

    #[test]
    fn bounty_amounts() {
        assert_eq!(bounty_amount("💎 Bounty $1,500"), Some(1500.0));
        assert_eq!(bounty_amount("$50 and $200"), Some(200.0));
        assert_eq!(bounty_amount("no money"), None);
    }

    #[test]
    fn repeat_buyers_weigh_more() {
        assert_eq!(repeat_factor(100.0, 100.0), 0.05);
        assert_eq!(repeat_factor(1000.0, 10.0), 1.0);
        assert_eq!(repeat_factor(10.0, 0.0), 0.0);
    }
}
