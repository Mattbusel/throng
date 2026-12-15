//! The spending instrument (`builtin:usdc-base`, `spend` on `base`): the
//! node's own operations wallet, USDC on Base, within externally enforced
//! limits. **Disabled unless the owner enables it** (`[executor.spend]
//! enabled = true`): it exists so the owner can approve the design, fund it
//! from the node's own earnings, and turn it on.
//!
//! Limits, all outside the node's reach (root-owned config and key, checked
//! here and by the policy gate before this runs):
//!
//! * the policy gate has already judged the `spend` against the spendable
//!   balance (realized attributable net since the epoch, plus seed capital)
//!   and booked it, so the node can only spend what it earned;
//! * per transaction and per UTC day caps (`max_tx_usd`, `max_day_usd`),
//!   counted from this instrument's own journal;
//! * the wallet holds only what the owner routed to it (a capped share of
//!   the node's own income); anything above `buffer_usd` is swept to the
//!   owner's payout wallet by `sweep` (owner-approved deployment only);
//! * the destination comes from the agent's plan (`to`): any address, not an
//!   allowlist, but never the zero address, a contract with no code check
//!   bypass, the instrument itself, or a destination on the denylist;
//! * the key file is root 0600 and is never the payout wallet's key.
//!
//! Transfers are gasless: the wallet signs an EIP-3009
//! `transferWithAuthorization` and the router's x402 facilitator settles it
//! and pays the gas, so the wallet never needs ETH. x402-priced APIs are paid
//! the same way (the seller's facilitator settles). Funding: the gateway
//! names this wallet as `payTo` on a share of its payment requests
//! (`x402_ops_share`), and every tick sweeps the balance above `buffer_usd`
//! to the owner's payout wallet. The journal records every movement; the
//! ledger books spends as costs tagged with the strategy (by the executor).

use crate::effectors::{keccak, Net};
use crate::http::Secret;
use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SpendCfg {
    /// Off until the owner approves and turns it on.
    pub enabled: bool,
    pub key_file: PathBuf,
    pub rpc_url: String,
    pub chain_id: u64,
    pub usdc: String,
    pub max_tx_usd: f64,
    pub max_day_usd: f64,
    /// Kept in the wallet; the rest is swept to `sweep_to`.
    pub buffer_usd: f64,
    /// The owner's payout wallet (sweep destination).
    pub sweep_to: String,
    pub denylist: Vec<String>,
    pub journal: PathBuf,
    /// Gasless transfers: the node signs an EIP-3009 authorization and the
    /// router's x402 facilitator settles it (and pays the gas), so the wallet
    /// needs no ETH. The router control API and its token file.
    pub router_url: String,
    pub router_token_file: PathBuf,
    /// EIP-712 domain of USDC on this chain.
    pub usdc_name: String,
    pub usdc_version: String,
}

impl Default for SpendCfg {
    fn default() -> Self {
        SpendCfg {
            enabled: false,
            key_file: PathBuf::from("/etc/throng-economy/ops-wallet.key"),
            rpc_url: "https://mainnet.base.org".into(),
            chain_id: 8453,
            usdc: "0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913".into(),
            max_tx_usd: 5.0,
            max_day_usd: 20.0,
            buffer_usd: 25.0,
            sweep_to: String::new(),
            denylist: vec![],
            journal: PathBuf::from("/etc/throng-economy/ops-wallet.jsonl"),
            router_url: "http://127.0.0.1:7788".into(),
            router_token_file: PathBuf::from("/etc/throng/api_token"),
            usdc_name: "USD Coin".into(),
            usdc_version: "2".into(),
        }
    }
}

// ------------------------------------------------------------------ RLP + EIP-1559

fn rlp_bytes(b: &[u8]) -> Vec<u8> {
    if b.len() == 1 && b[0] < 0x80 {
        return b.to_vec();
    }
    let mut out = rlp_len(b.len(), 0x80);
    out.extend_from_slice(b);
    out
}

fn rlp_len(n: usize, off: u8) -> Vec<u8> {
    if n < 56 {
        return vec![off + n as u8];
    }
    let be: Vec<u8> = n.to_be_bytes().iter().copied().skip_while(|x| *x == 0).collect();
    let mut v = vec![off + 55 + be.len() as u8];
    v.extend(be);
    v
}

fn rlp_uint(n: u128) -> Vec<u8> {
    let be: Vec<u8> = n.to_be_bytes().iter().copied().skip_while(|x| *x == 0).collect();
    rlp_bytes(&be)
}

fn rlp_list(items: &[Vec<u8>]) -> Vec<u8> {
    let body: Vec<u8> = items.concat();
    let mut out = rlp_len(body.len(), 0xc0);
    out.extend(body);
    out
}

pub fn hex_to_bytes(h: &str) -> Result<Vec<u8>> {
    let h = h.trim_start_matches("0x");
    if h.len() % 2 != 0 {
        bail!("odd hex");
    }
    (0..h.len()).step_by(2).map(|i| u8::from_str_radix(&h[i..i + 2], 16).map_err(|e| anyhow!("hex: {e}"))).collect()
}

fn hx(b: &[u8]) -> String {
    format!("0x{}", b.iter().map(|x| format!("{x:02x}")).collect::<String>())
}

/// ERC-20 `transfer(to, amount)` calldata.
pub fn transfer_data(to: &str, amount: u128) -> Result<Vec<u8>> {
    let a = hex_to_bytes(to)?;
    if a.len() != 20 {
        bail!("{to} is not an address");
    }
    let mut d = vec![0xa9, 0x05, 0x9c, 0xbb];
    d.extend([0u8; 12]);
    d.extend(a);
    d.extend([0u8; 16]);
    d.extend(amount.to_be_bytes());
    Ok(d)
}

#[derive(Clone, Debug)]
pub struct Tx {
    pub chain_id: u64,
    pub nonce: u64,
    pub max_priority: u128,
    pub max_fee: u128,
    pub gas: u64,
    pub to: Vec<u8>,
    pub data: Vec<u8>,
}

impl Tx {
    fn fields(&self) -> Vec<Vec<u8>> {
        vec![
            rlp_uint(self.chain_id.into()),
            rlp_uint(self.nonce.into()),
            rlp_uint(self.max_priority),
            rlp_uint(self.max_fee),
            rlp_uint(self.gas.into()),
            rlp_bytes(&self.to),
            rlp_uint(0),
            rlp_bytes(&self.data),
            rlp_list(&[]),
        ]
    }

    /// The signed type-2 transaction (0x02 || rlp([...fields, y, r, s])).
    pub fn sign(&self, key: &k256::ecdsa::SigningKey) -> Result<Vec<u8>> {
        let mut pre = vec![0x02];
        pre.extend(rlp_list(&self.fields()));
        let h = keccak(&pre);
        let (sig, rec) = key.sign_prehash_recoverable(&h).map_err(|e| anyhow!("sign: {e}"))?;
        let b = sig.to_bytes();
        let strip = |x: &[u8]| x.iter().copied().skip_while(|v| *v == 0).collect::<Vec<u8>>();
        let mut f = self.fields();
        f.push(rlp_uint(rec.to_byte().into()));
        f.push(rlp_bytes(&strip(&b[..32])));
        f.push(rlp_bytes(&strip(&b[32..])));
        let mut out = vec![0x02];
        out.extend(rlp_list(&f));
        Ok(out)
    }
}

pub fn address_of(key: &k256::ecdsa::SigningKey) -> String {
    let p = key.verifying_key().to_encoded_point(false);
    let h = keccak(&p.as_bytes()[1..]);
    crate::effectors::checksum(&h[12..].iter().map(|b| format!("{b:02x}")).collect::<String>())
}

pub fn load_key(p: &Path) -> Result<k256::ecdsa::SigningKey> {
    // created on first use (0600, from the system's random source)
    crate::effectors::ListingKey::load_or_create(p)?;
    let s = std::fs::read_to_string(p)?;
    let b = hex_to_bytes(s.trim())?;
    k256::ecdsa::SigningKey::from_bytes(b.as_slice().into()).map_err(|_| anyhow!("invalid ops wallet key"))
}

// ------------------------------------------------------------------ the instrument

pub struct Instrument<'a> {
    pub cfg: &'a SpendCfg,
    pub net: &'a dyn Net,
}

impl Instrument<'_> {
    fn rpc(&self, method: &str, params: Value) -> Result<Value> {
        let body = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}).to_string();
        let (code, _, out) = self.net.post(&self.cfg.rpc_url, &[] as &[(String, Secret)], &body)?;
        let v: Value = serde_json::from_str(&out).with_context(|| format!("rpc {method} HTTP {code}"))?;
        if let Some(e) = v.get("error") {
            bail!("rpc {method}: {}", e["message"].as_str().unwrap_or("error"));
        }
        Ok(v["result"].clone())
    }

    fn spent_today(&self) -> f64 {
        let today = crate::util::day(crate::util::now());
        std::fs::read_to_string(&self.cfg.journal)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .filter(|v| v["day"].as_str() == Some(today.as_str()) && v["event"] == "transfer")
            .map(|v| v["usd"].as_f64().unwrap_or(0.0))
            .sum()
    }

    /// Checks a transfer against the instrument's own limits.
    pub fn check(&self, to: &str, usd: f64, me: &str) -> Result<()> {
        if !self.cfg.enabled {
            bail!("the spending instrument is not enabled (it awaits the owner's approval)");
        }
        if !(usd.is_finite() && usd > 0.0) {
            bail!("amount must be positive");
        }
        if usd > self.cfg.max_tx_usd + 1e-9 {
            bail!("${usd:.2} is above the per-transaction cap ${:.2}", self.cfg.max_tx_usd);
        }
        if self.spent_today() + usd > self.cfg.max_day_usd + 1e-9 {
            bail!("the daily cap ${:.2} would be exceeded", self.cfg.max_day_usd);
        }
        let t = to.to_ascii_lowercase();
        if hex_to_bytes(&t).map(|b| b.len()).unwrap_or(0) != 20 || t == "0x0000000000000000000000000000000000000000" {
            bail!("{to} is not a valid destination");
        }
        if t == me.to_ascii_lowercase() || self.cfg.denylist.iter().any(|d| d.eq_ignore_ascii_case(&t)) {
            bail!("{to} is not an allowed destination");
        }
        Ok(())
    }

    /// Sends `usd` of USDC to `to` without gas: an EIP-3009 authorization
    /// signed here, settled by the router's x402 facilitator. Returns the tx hash.
    pub fn transfer(&self, to: &str, usd: f64, job: &str) -> Result<String> {
        let key = load_key(&self.cfg.key_file)?;
        let me = address_of(&key);
        self.check(to, usd, &me)?;
        let tx = self.gasless(&key, to, (usd * 1e6).round() as u128)?;
        self.journal(json!({"event": "transfer", "to": to, "usd": usd, "tx": tx, "job": job}))?;
        Ok(tx)
    }

    fn journal(&self, mut rec: Value) -> Result<()> {
        use std::io::Write;
        rec["day"] = json!(crate::util::day(crate::util::now()));
        rec["ts"] = json!(crate::util::now());
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(&self.cfg.journal)?;
        writeln!(f, "{rec}")?;
        Ok(())
    }

    fn requirements(&self, to: &str, amount: u128) -> Value {
        json!({"scheme": "exact", "network": format!("eip155:{}", self.cfg.chain_id), "asset": self.cfg.usdc, "amount": amount.to_string(), "payTo": to,
            "maxTimeoutSeconds": 300, "extra": {"name": self.cfg.usdc_name, "version": self.cfg.usdc_version}})
    }

    fn gasless(&self, key: &k256::ecdsa::SigningKey, to: &str, amount: u128) -> Result<String> {
        let req = self.requirements(to, amount);
        let payload = payment_payload(key, &req, self.cfg.chain_id, crate::util::now())?;
        let token = std::fs::read_to_string(&self.cfg.router_token_file).with_context(|| format!("router token {}", self.cfg.router_token_file.display()))?;
        let v = local_post(&self.cfg.router_url, "/api/x402/settle", token.trim(), &json!({"paymentPayload": payload, "paymentRequirements": req}))?;
        v["transaction"].as_str().filter(|t| !t.is_empty()).map(String::from).ok_or_else(|| anyhow!("settlement failed: {}", v["error"].as_str().unwrap_or("no transaction")))
    }

    /// The wallet's USDC balance (USD).
    pub fn balance(&self) -> Result<f64> {
        let key = load_key(&self.cfg.key_file)?;
        let me = address_of(&key);
        let data = format!("0x70a08231000000000000000000000000{}", me.trim_start_matches("0x").to_ascii_lowercase());
        let r = self.rpc("eth_call", json!([{"to": self.cfg.usdc, "data": data}, "latest"]))?;
        let v = u128::from_str_radix(r.as_str().unwrap_or("0x0").trim_start_matches("0x").trim_start_matches('0').max("0"), 16).unwrap_or(0);
        Ok(v as f64 / 1e6)
    }

    /// Everything above the buffer goes to the owner's wallet (gasless).
    pub fn sweep(&self) -> Result<Option<(f64, String)>> {
        if !self.cfg.enabled || hex_to_bytes(&self.cfg.sweep_to).map(|b| b.len()).unwrap_or(0) != 20 {
            return Ok(None);
        }
        let bal = self.balance()?;
        let excess = ((bal - self.cfg.buffer_usd) * 1e6).floor() / 1e6;
        if excess < 1.0 {
            return Ok(None);
        }
        let key = load_key(&self.cfg.key_file)?;
        let tx = self.gasless(&key, &self.cfg.sweep_to, (excess * 1e6).round() as u128)?;
        self.journal(json!({"event": "sweep", "to": self.cfg.sweep_to, "usd": excess, "tx": tx, "balance_before": bal}))?;
        Ok(Some((excess, tx)))
    }

    /// Pays an x402-priced HTTP API from the wallet (the seller's facilitator
    /// settles, so no gas): one request, at most `max_usd`, within the caps.
    /// Returns (status, body, settlement header).
    pub fn x402_pay(&self, method: &str, url: &str, body: Option<&str>, max_usd: f64, job: &str) -> Result<(u16, String, String)> {
        let key = load_key(&self.cfg.key_file)?;
        let me = address_of(&key);
        let b = body.map(|b| b.as_bytes());
        let ct = vec![("Content-Type".to_string(), "application/json".to_string())];
        let (code, hs, out) = crate::broker::fetch(method, url, &ct, b)?;
        if code != 402 {
            return Ok((code, String::from_utf8_lossy(&out).into_owned(), String::new()));
        }
        let hdr = hs.iter().find(|(k, _)| k == "payment-required").map(|(_, v)| v.clone());
        let pr: Value = hdr
            .and_then(|h| {
                use base64::Engine;
                base64::engine::general_purpose::STANDARD.decode(h.trim()).ok()
            })
            .and_then(|b| serde_json::from_slice(&b).ok())
            .or_else(|| serde_json::from_slice(&out).ok())
            .ok_or_else(|| anyhow!("402 without readable payment terms"))?;
        let version = pr["x402Version"].as_u64().unwrap_or(1);
        let chain = format!("eip155:{}", self.cfg.chain_id);
        let req = pr["accepts"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|a| {
                a["scheme"] == "exact" && (a["network"].as_str() == Some(chain.as_str()) || a["network"] == "base") && a["asset"].as_str().is_some_and(|x| x.eq_ignore_ascii_case(&self.cfg.usdc))
            })
            .cloned()
            .ok_or_else(|| anyhow!("no USDC-on-Base exact terms in the 402"))?;
        let amount: u128 = req["amount"].as_str().or(req["maxAmountRequired"].as_str()).and_then(|a| a.parse().ok()).ok_or_else(|| anyhow!("terms without an amount"))?;
        let usd = amount as f64 / 1e6;
        if usd > max_usd + 1e-9 {
            bail!("the API asks ${usd:.4}, more than the cleared ${max_usd:.4}");
        }
        let to = req["payTo"].as_str().unwrap_or("").to_string();
        self.check(&to, usd, &me)?;
        let mut req2 = req.clone();
        req2["amount"] = json!(amount.to_string());
        let payload = payment_payload(&key, &req2, self.cfg.chain_id, crate::util::now())?;
        use base64::Engine;
        let (hname, hval) = if version >= 2 {
            ("PAYMENT-SIGNATURE", base64::engine::general_purpose::STANDARD.encode(json!({"x402Version": 2, "resource": pr["resource"], "accepted": req, "payload": payload["payload"]}).to_string()))
        } else {
            ("X-PAYMENT", base64::engine::general_purpose::STANDARD.encode(json!({"x402Version": 1, "scheme": "exact", "network": req["network"], "payload": payload["payload"]}).to_string()))
        };
        let mut h = ct.clone();
        h.push((hname.to_string(), hval));
        let (code2, hs2, out2) = crate::broker::fetch(method, url, &h, b)?;
        let receipt = hs2.iter().find(|(k, _)| k == "payment-response" || k == "x-payment-response").map(|(_, v)| v.clone()).unwrap_or_default();
        self.journal(json!({"event": "x402_pay", "url_host": url.split('/').nth(2), "usd": usd, "pay_to": to, "status": code2, "receipt": receipt.chars().take(400).collect::<String>(), "job": job}))?;
        Ok((code2, String::from_utf8_lossy(&out2).into_owned(), receipt))
    }

    /// Asks the facilitator (through the router) to verify a $0.01
    /// authorization to the sweep address, without settling: proves the
    /// EIP-712 signing end to end and spends nothing.
    pub fn verify_signing(&self) -> Result<String> {
        let key = load_key(&self.cfg.key_file)?;
        let req = self.requirements(&self.cfg.sweep_to, 10_000);
        let payload = payment_payload(&key, &req, self.cfg.chain_id, crate::util::now())?;
        let token = std::fs::read_to_string(&self.cfg.router_token_file)?;
        let v = local_post(&self.cfg.router_url, "/api/x402/verify", token.trim(), &json!({"paymentPayload": payload, "paymentRequirements": req}))?;
        Ok(v.to_string())
    }

    /// The journal (transfers, sweeps, x402 payments, routed income notes).
    pub fn events(&self) -> Vec<Value> {
        std::fs::read_to_string(&self.cfg.journal).unwrap_or_default().lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
    }
}

fn u256(v: u128) -> [u8; 32] {
    let mut b = [0u8; 32];
    b[16..].copy_from_slice(&v.to_be_bytes());
    b
}

fn addr32(a: &str) -> Result<[u8; 32]> {
    let x = hex_to_bytes(a)?;
    if x.len() != 20 {
        bail!("{a} is not an address");
    }
    let mut b = [0u8; 32];
    b[12..].copy_from_slice(&x);
    Ok(b)
}

/// EIP-712 digest of a USDC `TransferWithAuthorization` (EIP-3009).
#[allow(clippy::too_many_arguments)]
pub fn eip3009_digest(name: &str, version: &str, chain_id: u64, usdc: &str, from: &str, to: &str, value: u128, valid_after: u64, valid_before: u64, nonce: &[u8; 32]) -> Result<[u8; 32]> {
    let dt = keccak(b"EIP712Domain(string name,string version,uint256 chainId,address verifyingContract)");
    let mut d = dt.to_vec();
    d.extend(keccak(name.as_bytes()));
    d.extend(keccak(version.as_bytes()));
    d.extend(u256(chain_id.into()));
    d.extend(addr32(usdc)?);
    let domain = keccak(&d);
    let tt = keccak(b"TransferWithAuthorization(address from,address to,uint256 value,uint256 validAfter,uint256 validBefore,bytes32 nonce)");
    let mut m = tt.to_vec();
    m.extend(addr32(from)?);
    m.extend(addr32(to)?);
    m.extend(u256(value));
    m.extend(u256(valid_after.into()));
    m.extend(u256(valid_before.into()));
    m.extend(nonce);
    let st = keccak(&m);
    let mut pre = vec![0x19, 0x01];
    pre.extend(domain);
    pre.extend(st);
    Ok(keccak(&pre))
}

/// An x402 v2 payment payload for these terms, signed by `key`.
pub fn payment_payload(key: &k256::ecdsa::SigningKey, req: &Value, chain_id: u64, now: u64) -> Result<Value> {
    let from = address_of(key);
    let to = req["payTo"].as_str().ok_or_else(|| anyhow!("terms without payTo"))?;
    let asset = req["asset"].as_str().ok_or_else(|| anyhow!("terms without asset"))?;
    let value: u128 = req["amount"].as_str().and_then(|a| a.parse().ok()).ok_or_else(|| anyhow!("terms without amount"))?;
    let mut nonce = [0u8; 32];
    getrandom::getrandom(&mut nonce).map_err(|e| anyhow!("random: {e}"))?;
    let valid_before = now + req["maxTimeoutSeconds"].as_u64().unwrap_or(300).clamp(60, 3600);
    let (name, version) = (req["extra"]["name"].as_str().unwrap_or("USD Coin"), req["extra"]["version"].as_str().unwrap_or("2"));
    let digest = eip3009_digest(name, version, chain_id, asset, &from, to, value, 0, valid_before, &nonce)?;
    let (sig, rec) = key.sign_prehash_recoverable(&digest).map_err(|e| anyhow!("sign: {e}"))?;
    let mut sb = sig.to_bytes().to_vec();
    sb.push(27 + rec.to_byte());
    Ok(
        json!({"x402Version": 2, "accepted": req, "payload": {"signature": hx(&sb), "authorization": {"from": from, "to": to, "value": value.to_string(), "validAfter": "0", "validBefore": valid_before.to_string(), "nonce": hx(&nonce)}}}),
    )
}

/// POST JSON to the router's control API (loopback, bearer token).
fn local_post(base: &str, path: &str, token: &str, body: &Value) -> Result<Value> {
    use std::io::{Read, Write};
    let addr = base.trim_start_matches("http://").trim_end_matches('/');
    let b = body.to_string();
    let mut s = std::net::TcpStream::connect(addr).with_context(|| format!("connect {addr}"))?;
    s.set_read_timeout(Some(std::time::Duration::from_secs(120)))?;
    write!(s, "POST {path} HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{b}", b.len())?;
    let mut out = String::new();
    s.read_to_string(&mut out)?;
    let body = out.split_once("\r\n\r\n").map(|x| x.1).unwrap_or("");
    serde_json::from_str(body).with_context(|| format!("router reply: {}", body.chars().take(200).collect::<String>()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eip1559_signing_matches_a_known_vector_shape_and_recovers() {
        // RLP basics
        assert_eq!(rlp_uint(0), vec![0x80]);
        assert_eq!(rlp_uint(1), vec![0x01]);
        assert_eq!(rlp_uint(1024), vec![0x82, 0x04, 0x00]);
        assert_eq!(rlp_list(&[]), vec![0xc0]);
        let d = transfer_data("0x5f2dAbA9EA8B95d86195412A24F3Ab0168791696", 1_000_000).unwrap();
        assert_eq!(d.len(), 68);
        assert_eq!(&d[..4], &[0xa9, 0x05, 0x9c, 0xbb]);
        let key = k256::ecdsa::SigningKey::from_bytes((&[1u8; 32]).into()).unwrap();
        let tx = Tx { chain_id: 84532, nonce: 0, max_priority: 1_000_000, max_fee: 2_000_000, gas: 60_000, to: hex_to_bytes("0x036CbD53842c5426634e7929541eC2318f3dCF7e").unwrap(), data: d };
        let raw = tx.sign(&key).unwrap();
        assert_eq!(raw[0], 0x02);
        // the signature recovers to the signer
        let mut pre = vec![0x02];
        pre.extend(rlp_list(&tx.fields()));
        let h = keccak(&pre);
        let (sig, rec) = key.sign_prehash_recoverable(&h).unwrap();
        let vk = k256::ecdsa::VerifyingKey::recover_from_prehash(&h, &sig, rec).unwrap();
        assert_eq!(&vk, key.verifying_key());
    }

    /// Live format check without spending: an unfunded key's signed transfer
    /// sent to Base Sepolia must be rejected for funds, not for its encoding
    /// or signature. `cargo test -p throng-economy -- --ignored sepolia`
    #[test]
    #[ignore]
    fn sepolia_accepts_the_encoding_and_rejects_only_for_funds() {
        let key = k256::ecdsa::SigningKey::from_bytes((&[7u8; 32]).into()).unwrap();
        let data = transfer_data("0x5f2dAbA9EA8B95d86195412A24F3Ab0168791696", 1).unwrap();
        let tx = Tx { chain_id: 84532, nonce: 0, max_priority: 1_000_000, max_fee: 50_000_000, gas: 60_000, to: hex_to_bytes("0x036CbD53842c5426634e7929541eC2318f3dCF7e").unwrap(), data };
        let raw = tx.sign(&key).unwrap();
        let body = json!({"jsonrpc": "2.0", "id": 1, "method": "eth_sendRawTransaction", "params": [hx(&raw)]}).to_string();
        let (_, _, out) = crate::effectors::CurlNet.post("https://sepolia.base.org", &[], &body).unwrap();
        println!("sender {} -> {out}", address_of(&key));
        assert!(out.to_ascii_lowercase().contains("insufficient funds"), "{out}");
    }

    #[test]
    fn eip3009_payloads_recover_to_the_wallet() {
        let key = k256::ecdsa::SigningKey::from_bytes((&[9u8; 32]).into()).unwrap();
        let req = json!({"scheme": "exact", "network": "eip155:8453", "asset": "0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913", "amount": "10000", "payTo": "0x5f2dAbA9EA8B95d86195412A24F3Ab0168791696", "maxTimeoutSeconds": 300, "extra": {"name": "USD Coin", "version": "2"}});
        let p = payment_payload(&key, &req, 8453, 1_800_000_000).unwrap();
        let a = &p["payload"]["authorization"];
        assert_eq!(a["value"], "10000");
        assert_eq!(a["validBefore"], "1800000300");
        let nonce: [u8; 32] = hex_to_bytes(a["nonce"].as_str().unwrap()).unwrap().try_into().unwrap();
        let d = eip3009_digest("USD Coin", "2", 8453, "0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913", &address_of(&key), "0x5f2dAbA9EA8B95d86195412A24F3Ab0168791696", 10000, 0, 1_800_000_300, &nonce)
            .unwrap();
        let sig = hex_to_bytes(p["payload"]["signature"].as_str().unwrap()).unwrap();
        let s = k256::ecdsa::Signature::from_slice(&sig[..64]).unwrap();
        let rec = k256::ecdsa::RecoveryId::from_byte(sig[64] - 27).unwrap();
        assert_eq!(&k256::ecdsa::VerifyingKey::recover_from_prehash(&d, &s, rec).unwrap(), key.verifying_key());
    }

    #[test]
    fn limits_are_enforced_before_any_call() {
        let d = tempfile::tempdir().unwrap();
        struct NoNet;
        impl Net for NoNet {
            fn post(&self, _: &str, _: &[(String, Secret)], _: &str) -> Result<crate::effectors::Reply> {
                panic!("no call expected")
            }
        }
        let mut cfg = SpendCfg { journal: d.path().join("j"), key_file: d.path().join("k"), ..Default::default() };
        let i = Instrument { cfg: &cfg, net: &NoNet };
        assert!(i.check("0x5f2dAbA9EA8B95d86195412A24F3Ab0168791696", 1.0, "0x1").unwrap_err().to_string().contains("not enabled"));
        cfg.enabled = true;
        let i = Instrument { cfg: &cfg, net: &NoNet };
        assert!(i.check("0x5f2dAbA9EA8B95d86195412A24F3Ab0168791696", 6.0, "0x1").is_err());
        assert!(i.check("0x0000000000000000000000000000000000000000", 1.0, "0x1").is_err());
        assert!(i.check("0x5f2dAbA9EA8B95d86195412A24F3Ab0168791696", 1.0, "0x1").is_ok());
        std::fs::write(&cfg.journal, format!("{}\n", json!({"event": "transfer", "day": crate::util::day(crate::util::now()), "usd": 19.5}))).unwrap();
        assert!(i.check("0x5f2dAbA9EA8B95d86195412A24F3Ab0168791696", 1.0, "0x1").unwrap_err().to_string().contains("daily cap"));
    }
}
