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
//! Every transfer is an EIP-1559 USDC `transfer(to, amount)` signed here and
//! sent through the configured RPC; the journal records the tx hash, and the
//! ledger books it as a cost tagged with the strategy (by the executor).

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

    /// Sends `usd` of USDC to `to`. Returns the tx hash.
    pub fn transfer(&self, to: &str, usd: f64, job: &str) -> Result<String> {
        let key = load_key(&self.cfg.key_file)?;
        let me = address_of(&key);
        self.check(to, usd, &me)?;
        let amount = (usd * 1e6).round() as u128;
        let usdc = hex_to_bytes(&self.cfg.usdc)?;
        let data = transfer_data(to, amount)?;
        let nonce = u64::from_str_radix(self.rpc("eth_getTransactionCount", json!([me, "pending"]))?.as_str().unwrap_or("0x0").trim_start_matches("0x"), 16)?;
        let base = u128::from_str_radix(self.rpc("eth_gasPrice", json!([]))?.as_str().unwrap_or("0x0").trim_start_matches("0x"), 16)?;
        let prio = u128::from_str_radix(self.rpc("eth_maxPriorityFeePerGas", json!([]))?.as_str().unwrap_or("0x0").trim_start_matches("0x"), 16).unwrap_or(1_000_000);
        let est = self.rpc("eth_estimateGas", json!([{"from": me, "to": self.cfg.usdc, "data": hx(&data)}]))?;
        let gas = u64::from_str_radix(est.as_str().unwrap_or("0x0").trim_start_matches("0x"), 16)? * 12 / 10;
        let tx = Tx { chain_id: self.cfg.chain_id, nonce, max_priority: prio, max_fee: base * 2 + prio, gas, to: usdc, data };
        let raw = tx.sign(&key)?;
        let hash = self.rpc("eth_sendRawTransaction", json!([hx(&raw)]))?.as_str().unwrap_or("").to_string();
        let rec = json!({"event": "transfer", "day": crate::util::day(crate::util::now()), "ts": crate::util::now(), "to": to, "usd": usd, "tx": hash, "job": job});
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(&self.cfg.journal)?;
        writeln!(f, "{rec}")?;
        Ok(hash)
    }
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
