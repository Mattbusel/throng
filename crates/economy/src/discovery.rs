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
//! Ranking is by expected net per dollar and per hour. These estimates only
//! order the work; no strategy is ever scored by them, only by the ledger.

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

/// One Bazaar resource reduced to what ranking needs.
#[derive(Clone, Debug)]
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

pub fn discover_x402(http: &Http, pages: u64) -> Result<(Vec<Opportunity>, String)> {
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
    Ok((ops, format!("x402 Bazaar: {} Base-USDC resources read of {total} listed; {dropped} speculative resources dropped", all.len())))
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
    };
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

/// Measurable and validated first, then expected net per dollar, per hour.
pub fn rank(ops: &mut [Opportunity]) {
    ops.sort_by(|a, b| {
        let k = |o: &Opportunity| (o.rejected.is_none(), o.measurable, o.validated());
        k(b).cmp(&k(a)).then(b.net_per_usd.partial_cmp(&a.net_per_usd).unwrap_or(std::cmp::Ordering::Equal)).then(b.net_per_hour.partial_cmp(&a.net_per_hour).unwrap_or(std::cmp::Ordering::Equal))
    });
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
        rank(&mut ops);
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
