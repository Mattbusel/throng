//! Read-only connectors that turn real payment sources into ledger entries.
//!
//! | source | reads | income | costs |
//! |---|---|---|---|
//! | Stripe | `GET /v1/balance_transactions` (+ charge metadata) | charges/payments (gross), refunds, disputes | Stripe fees |
//! | x402 on Base | `eth_getLogs` USDC `Transfer` to the wallet, receipts | transfers settled through EIP-3009 `transferWithAuthorization` (the x402 `exact` scheme) | none |
//! | Apify | `GET /v2/users/me`, `/v2/users/me/usage/monthly` | none: Apify has no earnings/payout API | plan fee + usage above included credits |
//! | fixed costs | `economy.toml` | none | hosting and subscriptions per month |
//! | model calls | the node's own meter | none | every model call it makes |
//!
//! Every connector re-reads an overlapping window and relies on the ledger's
//! (source, external_id, settled) dedupe, so a crash mid-sync loses nothing.

use crate::config::{ApifyCfg, FixedCost, X402Cfg};
use crate::http::{Http, Secret};
use crate::ledger::{from_cents, from_usd, Kind, Ledger, NewEntry};
use crate::util::{civil_from_days, now, parse_rfc3339};
use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// ERC-20 Transfer(address,address,uint256)
pub const TRANSFER_TOPIC: &str = "0xddf252ad1be2c89b69c2b068fc378daa952ba7f163c4a11628f55a4df523b3ef";
/// EIP-3009 AuthorizationUsed(address,bytes32): emitted by transferWithAuthorization.
pub const AUTH_USED_TOPIC: &str = "0x98de503528ee59b575ef0c0a2576a82497bfc029a5685b209e9ec333479b10a5";
/// Base produces a block every 2 s.
pub const BASE_BLOCKS_PER_DAY: u64 = 43_200;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SyncReport {
    pub source: String,
    pub ok: bool,
    pub new_entries: u64,
    pub seen: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

fn report(source: &str, r: Result<(u64, u64, Option<String>)>) -> SyncReport {
    match r {
        Ok((new_entries, seen, note)) => SyncReport { source: source.into(), ok: true, new_entries, seen, note },
        Err(e) => SyncReport { source: source.into(), ok: false, new_entries: 0, seen: 0, note: Some(format!("{e:#}")) },
    }
}

fn add(ledger: &mut Ledger, n: NewEntry, new: &mut u64) -> Result<()> {
    if ledger.append(n)? {
        *new += 1;
    }
    Ok(())
}

// ---------------------------------------------------------------- Stripe

/// The strategy tag of a Stripe object: metadata `strategy`, `throng_strategy`
/// or `channel`.
fn stripe_tag(src: &Value) -> Option<String> {
    let m = src.get("metadata")?;
    ["strategy", "throng_strategy", "channel"].iter().find_map(|k| m.get(*k).and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(String::from))
}

/// Map one balance transaction to ledger entries.
pub fn stripe_entries(source: &str, t: &Value) -> Vec<NewEntry> {
    let s = |k: &str| t.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
    let i = |k: &str| t.get(k).and_then(|v| v.as_i64()).unwrap_or(0);
    let id = s("id");
    let ts = i("created").max(0) as u64;
    let settled = s("status") == "available";
    let cur = s("currency");
    let tag = t.get("source").and_then(stripe_tag);
    let ev = format!("stripe balance_transaction {id}");
    let mk = |ext: String, kind: Kind, amount: i64| NewEntry { ts, source: source.into(), external_id: ext, kind, amount, currency: cur.clone(), settled, strategy: tag.clone(), evidence: ev.clone() };
    match s("type").as_str() {
        "charge" | "payment" => {
            let mut v = vec![mk(id.clone(), Kind::Income, from_cents(i("amount")).max(0))];
            if i("fee") > 0 {
                v.push(mk(format!("{id}:fee"), Kind::Fee, -from_cents(i("fee"))));
            }
            v
        }
        "refund" | "payment_refund" | "payment_failure_refund" | "refund_failure" | "adjustment" | "dispute" | "payment_reversal" | "issuing_dispute" => {
            vec![mk(id, Kind::Refund, from_cents(i("net")))]
        }
        "stripe_fee" | "tax_fee" | "stripe_fx_fee" => {
            let n = from_cents(i("net"));
            if n <= 0 {
                vec![mk(id, Kind::Fee, n)]
            } else {
                vec![mk(id, Kind::Refund, n)]
            }
        }
        // payout, transfer, topup, reserve moves: our own money moving, not earnings
        _ => vec![],
    }
}

pub fn sync_stripe(http: &Http, key: &Secret, ledger: &mut Ledger, cursor: &mut Value) -> SyncReport {
    let auth = vec![("Authorization".to_string(), Secret::new(&format!("Bearer {}", key.expose())))];
    let acct = http.get_api("https://api.stripe.com/v1/account", &auth).ok().and_then(|a| a.get("id").and_then(|v| v.as_str()).map(String::from));
    let source = format!("stripe:{}", acct.clone().unwrap_or_else(|| "unknown".into()));
    let r = (|| -> Result<(u64, u64, Option<String>)> {
        if acct.is_none() {
            bail!("GET /v1/account failed (key missing or not a Stripe key)");
        }
        // re-read 14 days so pending -> available is seen
        let since = cursor.get("since").and_then(|v| v.as_u64()).unwrap_or(0).saturating_sub(14 * 86_400);
        let (mut new, mut seen, mut after, mut newest) = (0u64, 0u64, None::<String>, since);
        let mut skipped = std::collections::BTreeMap::<String, u64>::new();
        loop {
            let mut url = format!("https://api.stripe.com/v1/balance_transactions?limit=100&created%5Bgte%5D={since}&expand%5B%5D=data.source");
            if let Some(a) = &after {
                url.push_str(&format!("&starting_after={a}"));
            }
            let page = http.get_api(&url, &auth)?;
            let data = page.get("data").and_then(|d| d.as_array()).cloned().unwrap_or_default();
            for t in &data {
                seen += 1;
                newest = newest.max(t.get("created").and_then(|v| v.as_u64()).unwrap_or(0));
                let es = stripe_entries(&source, t);
                if es.is_empty() {
                    *skipped.entry(t.get("type").and_then(|v| v.as_str()).unwrap_or("?").to_string()).or_default() += 1;
                }
                for e in es {
                    add(ledger, e, &mut new)?;
                }
            }
            let more = page.get("has_more").and_then(|v| v.as_bool()).unwrap_or(false);
            after = data.last().and_then(|t| t.get("id")).and_then(|v| v.as_str()).map(String::from);
            if !more || after.is_none() {
                break;
            }
        }
        cursor["since"] = json!(newest);
        let note = (!skipped.is_empty()).then(|| format!("not earnings (money movement): {}", skipped.iter().map(|(k, v)| format!("{k} x{v}")).collect::<Vec<_>>().join(", ")));
        Ok((new, seen, note))
    })();
    report(&source, r)
}

// ---------------------------------------------------------------- Apify

/// Costs only: Apify publishes no earnings or payout API (`/v2/users/me/payouts`
/// is a 404), so Store earnings cannot be measured from here.
pub fn sync_apify(http: &Http, cfg: &ApifyCfg, ledger: &mut Ledger, cursor: &mut Value) -> SyncReport {
    let r = (|| -> Result<(u64, u64, Option<String>)> {
        let tok = Secret::from_env(&cfg.token_env).ok_or_else(|| anyhow!("{} is not set", cfg.token_env))?;
        let auth = vec![("Authorization".to_string(), Secret::new(&format!("Bearer {}", tok.expose())))];
        let me = http.get_api("https://api.apify.com/v2/users/me", &auth)?;
        let me = me.get("data").cloned().unwrap_or(me);
        let usage = http.get_api("https://api.apify.com/v2/users/me/usage/monthly", &auth)?;
        let usage = usage.get("data").cloned().unwrap_or(usage);
        let paying = me.get("isPaying").and_then(|v| v.as_bool()).unwrap_or(false);
        let plan = me.get("plan").cloned().unwrap_or(Value::Null);
        let f = |v: &Value, k: &str| v.get(k).and_then(|x| x.as_f64()).unwrap_or(0.0);
        let base = if paying { f(&plan, "monthlyBasePriceUsd") } else { 0.0 };
        let included = f(&plan, "monthlyUsageCreditsUsd");
        let used = f(&usage, "totalUsageCreditsUsdAfterVolumeDiscount");
        let overage = if paying { (used - included).max(0.0) } else { 0.0 };
        let cycle = usage.get("usageCycle").and_then(|c| c.get("startAt")).and_then(|v| v.as_str()).unwrap_or("").to_string();
        let start = parse_rfc3339(&cycle).unwrap_or_else(now);
        let total = from_usd(base + overage);
        let key = format!("cycle:{}", cycle.get(..10).unwrap_or("unknown"));
        let recorded = cursor.get(&key).and_then(|v| v.as_i64()).unwrap_or(0);
        let mut new = 0;
        if total > recorded {
            add(ledger, NewEntry::usd(start, "apify:usage", &format!("{key}@{total}"), Kind::Cost, -(total - recorded), true, "apify users/me/usage/monthly"), &mut new)?;
            cursor[&key] = json!(total);
        }
        Ok((new, 1, Some("costs only: Apify has no earnings/payout API, Store earnings are not measurable here".into())))
    })();
    report("apify:usage", r)
}

// ---------------------------------------------------------------- x402 / Base

fn hex_u64(v: &Value) -> Result<u64> {
    let s = v.as_str().ok_or_else(|| anyhow!("expected hex string"))?;
    u64::from_str_radix(s.trim_start_matches("0x"), 16).context("hex")
}

/// USDC amount (6 decimals) from a 32-byte hex word, as micro-USD.
pub fn usdc_micros(data: &str) -> Result<i64> {
    let h = data.trim_start_matches("0x");
    let h = h.get(h.len().saturating_sub(32)..).unwrap_or(h);
    let v = u128::from_str_radix(h, 16).context("amount")?;
    i64::try_from(v).map_err(|_| anyhow!("amount too large"))
}

pub fn topic_address(t: &str) -> String {
    format!("0x{}", &t.trim_start_matches("0x")[24..]).to_ascii_lowercase()
}

pub fn address_topic(a: &str) -> String {
    format!("0x{:0>64}", a.trim_start_matches("0x").to_ascii_lowercase())
}

/// Classify one inbound USDC transfer from its receipt.
pub fn classify_x402(receipt: &Value, usdc: &str, sender: &str, own: &[String]) -> Kind {
    if own.iter().any(|w| w.eq_ignore_ascii_case(sender)) {
        return Kind::Inbound;
    }
    let logs = receipt.get("logs").and_then(|l| l.as_array()).cloned().unwrap_or_default();
    let auth = logs.iter().any(|l| {
        l.get("address").and_then(|a| a.as_str()).is_some_and(|a| a.eq_ignore_ascii_case(usdc))
            && l.get("topics").and_then(|t| t.get(0)).and_then(|t| t.as_str()).is_some_and(|t| t.eq_ignore_ascii_case(AUTH_USED_TOPIC))
    });
    if auth {
        Kind::Income
    } else {
        Kind::Inbound
    }
}

/// (tx hash, micro-USD) -> strategy, from the gateway's settlements.
pub fn settlements(cfg: &X402Cfg) -> std::collections::HashMap<(String, i64), String> {
    let mut m = std::collections::HashMap::new();
    let Some(p) = &cfg.settlements_file else { return m };
    for l in std::fs::read_to_string(p).unwrap_or_default().lines() {
        let Ok(v) = serde_json::from_str::<Value>(l) else { continue };
        let (Some(tx), Some(s)) = (v["tx"].as_str(), v["strategy"].as_str()) else { continue };
        let pay_to_ok = v["pay_to"].as_str().is_some_and(|p| p.eq_ignore_ascii_case(&cfg.wallet));
        let amt = v["amount_atomic"].as_str().and_then(|a| a.parse::<i64>().ok());
        if let (true, Some(a)) = (pay_to_ok, amt) {
            m.insert((tx.to_ascii_lowercase(), a), s.to_string());
        }
    }
    m
}

pub fn sync_x402(http: &Http, cfg: &X402Cfg, ledger: &mut Ledger, cursor: &mut Value) -> SyncReport {
    let r = (|| -> Result<(u64, u64, Option<String>)> {
        if cfg.wallet.trim().is_empty() {
            bail!("x402.wallet is not set (throng economy init --wallet 0x...)");
        }
        let head = hex_u64(&http.rpc(&cfg.rpc_url, "eth_blockNumber", json!([]))?)?;
        let safe = head.saturating_sub(cfg.confirmations);
        let mut from = cursor.get("next").and_then(|v| v.as_u64()).or(cfg.start_block).unwrap_or_else(|| safe.saturating_sub(cfg.lookback_days * BASE_BLOCKS_PER_DAY));
        let (mut new, mut seen, mut calls, mut archive_skipped) = (0u64, 0u64, 0u64, 0u64);
        let to_topic = address_topic(&cfg.wallet);
        let settled = settlements(cfg);
        let mut block_ts = std::collections::HashMap::<u64, u64>::new();
        while from <= safe && calls < cfg.max_calls_per_tick {
            let to = (from + cfg.chunk - 1).min(safe);
            let logs = match http.rpc(
                &cfg.rpc_url,
                "eth_getLogs",
                json!([{"address": cfg.usdc, "topics": [TRANSFER_TOPIC, null, to_topic], "fromBlock": format!("0x{from:x}"), "toBlock": format!("0x{to:x}")}]),
            ) {
                Ok(v) => v,
                // Public RPCs keep logs for a window only; older blocks need an
                // archive endpoint. Skip them (and say so) rather than stall.
                Err(e) if format!("{e:#}").to_ascii_lowercase().contains("archive") => {
                    archive_skipped += to - from + 1;
                    calls += 1;
                    from = to + 1;
                    cursor["next"] = json!(from);
                    continue;
                }
                Err(e) => return Err(e),
            };
            calls += 1;
            for l in logs.as_array().cloned().unwrap_or_default() {
                seen += 1;
                let tx = l.get("transactionHash").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let idx = hex_u64(l.get("logIndex").unwrap_or(&Value::Null)).unwrap_or(0);
                let ext = format!("{tx}:{idx}");
                if ledger.has("x402:base", &ext, true) {
                    continue;
                }
                let sender = l.get("topics").and_then(|t| t.get(1)).and_then(|t| t.as_str()).map(topic_address).unwrap_or_default();
                let amount = usdc_micros(l.get("data").and_then(|v| v.as_str()).unwrap_or("0x0"))?;
                let bn = hex_u64(l.get("blockNumber").unwrap_or(&Value::Null))?;
                let receipt = http.rpc(&cfg.rpc_url, "eth_getTransactionReceipt", json!([tx]))?;
                let kind = classify_x402(&receipt, &cfg.usdc, &sender, &cfg.own_wallets);
                let ts = match block_ts.get(&bn) {
                    Some(t) => *t,
                    None => {
                        let b = http.rpc(&cfg.rpc_url, "eth_getBlockByNumber", json!([format!("0x{bn:x}"), false]))?;
                        let t = hex_u64(b.get("timestamp").unwrap_or(&Value::Null))?;
                        block_ts.insert(bn, t);
                        t
                    }
                };
                // income paid through our gateway goes to the strategy whose route was paid
                let tag = (kind == Kind::Income).then(|| settled.get(&(tx.to_ascii_lowercase(), amount)).cloned().unwrap_or_else(|| "x402".to_string()));
                add(ledger, NewEntry::usd(ts, "x402:base", &ext, kind, amount, true, &format!("base tx {tx} from {sender}")).tagged(tag), &mut new)?;
            }
            from = to + 1;
            cursor["next"] = json!(from);
        }
        let behind = safe.saturating_sub(from.saturating_sub(1));
        let mut notes = Vec::new();
        if from <= safe {
            notes.push(format!("resumes next tick: {behind} blocks left"));
        }
        if archive_skipped > 0 {
            notes.push(format!("{archive_skipped} old blocks skipped: the RPC serves no logs that old (set x402.rpc_url to an archive endpoint to read them)"));
        }
        let note = (!notes.is_empty()).then(|| notes.join("; "));
        cursor["head"] = json!(head);
        Ok((new, seen, note))
    })();
    report("x402:base", r)
}

// ---------------------------------------------------------------- fixed costs and model meter

pub fn sync_fixed(costs: &[FixedCost], ledger: &mut Ledger, at: u64) -> SyncReport {
    let r = (|| -> Result<(u64, u64, Option<String>)> {
        let (cy, cm, _) = civil_from_days((at / 86_400) as i64);
        let mut new = 0;
        let mut seen = 0;
        for c in costs {
            let t0 = parse_rfc3339(&format!("{}T00:00:00Z", c.since)).ok_or_else(|| anyhow!("fixed cost {}: since must be YYYY-MM-DD", c.name))?;
            let (mut y, mut m, _) = civil_from_days((t0 / 86_400) as i64);
            while (y, m) <= (cy, cm) {
                seen += 1;
                let ts = parse_rfc3339(&format!("{y:04}-{m:02}-01T00:00:00Z")).unwrap_or(t0).max(t0);
                add(
                    ledger,
                    NewEntry::usd(ts, &format!("fixed:{}", c.name), &format!("{y:04}-{m:02}"), Kind::Cost, -from_usd(c.usd_per_month), true, "economy.toml fixed_costs").tagged(c.strategy.clone()),
                    &mut new,
                )?;
                m += 1;
                if m > 12 {
                    m = 1;
                    y += 1;
                }
            }
        }
        Ok((new, seen, None))
    })();
    report("fixed", r)
}

/// `throng run` logs: each result.json with `cost_usd` is model spend.
pub fn sync_throng_runs(dir: &std::path::Path, ledger: &mut Ledger) -> SyncReport {
    let r = (|| -> Result<(u64, u64, Option<String>)> {
        let (mut new, mut seen) = (0, 0);
        for e in std::fs::read_dir(dir).with_context(|| format!("read {}", dir.display()))?.flatten() {
            let p = e.path().join("result.json");
            let Ok(t) = std::fs::read_to_string(&p) else { continue };
            let Ok(v) = serde_json::from_str::<Value>(&t) else { continue };
            let Some(c) = v.get("cost_usd").and_then(|c| c.as_f64()).filter(|c| *c > 0.0) else { continue };
            seen += 1;
            let ts = e.metadata().ok().and_then(|m| m.modified().ok()).and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs()).unwrap_or_else(now);
            let id = e.file_name().to_string_lossy().to_string();
            add(ledger, NewEntry::usd(ts, "model:throng-runs", &id, Kind::Cost, -from_usd(c), true, &p.display().to_string()), &mut new)?;
        }
        Ok((new, seen, None))
    })();
    report("model:throng-runs", r)
}

/// Record a model call the node made (called after every call, with the
/// provider's reported cost).
pub fn record_model_call(ledger: &mut Ledger, call_id: &str, provider: &str, usd: f64, strategy: Option<&str>) -> Result<bool> {
    ledger.append(NewEntry::usd(now(), "model:node", call_id, Kind::Cost, -from_usd(usd.max(0.0)), true, provider).tagged(strategy.map(String::from)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::mock::Mock;

    #[test]
    fn stripe_mapping() {
        let charge =
            json!({"id":"txn_1","type":"charge","status":"available","currency":"usd","amount":2900,"fee":114,"net":2786,"created":1765670400,"source":{"metadata":{"strategy":"x402-filings"}}});
        let es = stripe_entries("stripe:a", &charge);
        assert_eq!(es.len(), 2);
        assert_eq!((es[0].kind, es[0].amount), (Kind::Income, 29_000_000));
        assert_eq!((es[1].kind, es[1].amount), (Kind::Fee, -1_140_000));
        assert_eq!(es[0].strategy.as_deref(), Some("x402-filings"));
        let refund = json!({"id":"txn_2","type":"refund","status":"available","currency":"usd","amount":-500,"fee":0,"net":-500,"created":1});
        assert_eq!(stripe_entries("stripe:a", &refund)[0].amount, -5_000_000);
        let payout = json!({"id":"txn_3","type":"payout","status":"available","currency":"usd","amount":-2786,"net":-2786,"created":1});
        assert!(stripe_entries("stripe:a", &payout).is_empty(), "payouts move our own money");
        let pending = json!({"id":"txn_4","type":"payment","status":"pending","currency":"usd","amount":100,"fee":0,"net":100,"created":1});
        assert!(!stripe_entries("stripe:a", &pending)[0].settled);
    }

    #[test]
    fn x402_classification() {
        let usdc = "0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913";
        let r = json!({"logs":[{"address":usdc,"topics":[AUTH_USED_TOPIC,"0x1"]},{"address":usdc,"topics":[TRANSFER_TOPIC]}]});
        assert_eq!(classify_x402(&r, usdc, "0xbuyer", &[]), Kind::Income);
        assert_eq!(classify_x402(&r, usdc, "0xMine", &["0xmine".into()]), Kind::Inbound);
        let plain = json!({"logs":[{"address":usdc,"topics":[TRANSFER_TOPIC]}]});
        assert_eq!(classify_x402(&plain, usdc, "0xbuyer", &[]), Kind::Inbound);
        assert_eq!(usdc_micros("0x00000000000000000000000000000000000000000000000000000000000f4240").unwrap(), 1_000_000);
        assert_eq!(topic_address("0x0000000000000000000000005f2daba9ea8b95d86195412a24f3ab0168791696"), "0x5f2daba9ea8b95d86195412a24f3ab0168791696");
    }

    #[test]
    fn x402_sync_against_a_mock_chain() {
        let usdc = "0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913";
        let log = json!({"transactionHash":"0xaa","logIndex":"0x3","blockNumber":"0x10","data":"0x4c4b40","topics":[TRANSFER_TOPIC, address_topic("0xb0b"), address_topic("0x5f2d")]});
        let m = Mock::default()
            .route("https://rpc.test/#eth_blockNumber", 200, r#"{"result":"0x100"}"#)
            .route("https://rpc.test/#eth_getLogs", 200, &json!({"result":[log]}).to_string())
            .route("https://rpc.test/#eth_getTransactionReceipt", 200, &json!({"result":{"logs":[{"address":usdc,"topics":[AUTH_USED_TOPIC]}]}}).to_string())
            .route("https://rpc.test/#eth_getBlockByNumber", 200, r#"{"result":{"timestamp":"0x6939f800"}}"#);
        let mut h = Http::new(Box::new(m), &["rpc.test"]);
        h.min_interval = std::time::Duration::ZERO;
        let d = tempfile::tempdir().unwrap();
        let mut l = Ledger::open(&d.path().join("l.jsonl")).unwrap();
        let cfg = X402Cfg { wallet: "0x5f2d".into(), rpc_url: "https://rpc.test/".into(), start_block: Some(0), chunk: 0x100, confirmations: 0, ..X402Cfg::default() };
        let mut cur = json!({});
        let r = sync_x402(&h, &cfg, &mut l, &mut cur);
        assert!(r.ok, "{:?}", r.note);
        assert_eq!(r.new_entries, 1);
        assert_eq!(l.summary(None).all.income, 5_000_000);
        assert_eq!(cur["next"], json!(0x101));
        // a second pass over the same window adds nothing
        let mut cur2 = json!({});
        assert_eq!(sync_x402(&h, &cfg, &mut l, &mut cur2).new_entries, 0);
    }

    #[test]
    fn gateway_settlements_attribute_x402_income_to_the_strategy() {
        let usdc = "0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913";
        let log_a = json!({"transactionHash":"0xAA","logIndex":"0x3","blockNumber":"0x10","data":"0x2710","topics":[TRANSFER_TOPIC, address_topic("0xb0b"), address_topic("0x5f2d")]});
        let log_b = json!({"transactionHash":"0xbb","logIndex":"0x1","blockNumber":"0x10","data":"0x2710","topics":[TRANSFER_TOPIC, address_topic("0xb0b"), address_topic("0x5f2d")]});
        let log_c = json!({"transactionHash":"0xcc","logIndex":"0x1","blockNumber":"0x10","data":"0x2710","topics":[TRANSFER_TOPIC, address_topic("0xb0b"), address_topic("0x5f2d")]});
        let m = Mock::default()
            .route("https://rpc.test/#eth_blockNumber", 200, r#"{"result":"0x100"}"#)
            .route("https://rpc.test/#eth_getLogs", 200, &json!({"result":[log_a, log_b, log_c]}).to_string())
            .route("https://rpc.test/#eth_getTransactionReceipt", 200, &json!({"result":{"logs":[{"address":usdc,"topics":[AUTH_USED_TOPIC]}]}}).to_string())
            .route("https://rpc.test/#eth_getBlockByNumber", 200, r#"{"result":{"timestamp":"0x6939f800"}}"#);
        let mut h = Http::new(Box::new(m), &["rpc.test"]);
        h.min_interval = std::time::Duration::ZERO;
        let d = tempfile::tempdir().unwrap();
        let sf = d.path().join("settlements.jsonl");
        // 0xaa: paid through the gateway for st-geo; 0xbb: a settlement whose amount differs;
        // 0xcc: a settlement to another wallet
        std::fs::write(
            &sf,
            [
                json!({"tx": "0xaa", "pay_to": "0x5F2D", "amount_atomic": "10000", "strategy": "st-geo", "route": "geo-api"}),
                json!({"tx": "0xbb", "pay_to": "0x5f2d", "amount_atomic": "99", "strategy": "st-geo"}),
                json!({"tx": "0xcc", "pay_to": "0xdead", "amount_atomic": "10000", "strategy": "st-geo"}),
            ]
            .iter()
            .map(|v| v.to_string() + "\n")
            .collect::<String>(),
        )
        .unwrap();
        let mut l = Ledger::open(&d.path().join("l.jsonl")).unwrap();
        let cfg = X402Cfg { wallet: "0x5f2d".into(), rpc_url: "https://rpc.test/".into(), start_block: Some(0), chunk: 0x100, confirmations: 0, settlements_file: Some(sf), ..X402Cfg::default() };
        let r = sync_x402(&h, &cfg, &mut l, &mut json!({}));
        assert!(r.ok, "{:?}", r.note);
        let tags: Vec<Option<String>> = l.entries().iter().map(|e| e.strategy.clone()).collect();
        assert_eq!(tags, vec![Some("st-geo".into()), Some("x402".into()), Some("x402".into())]);
    }

    #[test]
    fn fixed_costs_accrue_monthly_once() {
        let d = tempfile::tempdir().unwrap();
        let mut l = Ledger::open(&d.path().join("l.jsonl")).unwrap();
        let c = vec![FixedCost { name: "vps".into(), usd_per_month: 5.0, since: "2026-10-15".into(), strategy: None }];
        let at = parse_rfc3339("2026-12-14T00:00:00Z").unwrap();
        assert_eq!(sync_fixed(&c, &mut l, at).new_entries, 3);
        assert_eq!(sync_fixed(&c, &mut l, at).new_entries, 0);
        assert_eq!(l.summary(None).all.costs, -15_000_000);
    }
}
