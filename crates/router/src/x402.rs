//! x402 (version 2) on the service gateway: payment terms, the facilitator
//! that verifies and settles payments, and the settlement record.
//!
//! A request to a priced route without a payment gets `402` with the terms
//! (body and `PAYMENT-REQUIRED` header: USDC, `exact` scheme, the owner's
//! wallet as `payTo`, the route's price; never zero). A request with a
//! `PAYMENT-SIGNATURE` header is checked against those exact terms and
//! verified by the facilitator; only then is it forwarded to the service.
//! The service's answer is released only after the payment settled (a
//! failed call is never settled, so it costs nothing), with the receipt in
//! `PAYMENT-RESPONSE`. Each settlement is appended to `settlements.jsonl`
//! (tx hash, route, strategy, amount), which the Economic Node uses to
//! attribute the on-chain income to the strategy that earned it.
//!
//! Coinbase's facilitator authenticates each call with a short-lived JWT
//! signed by the CDP API key (Ed25519); other facilitators (x402.org on
//! Base Sepolia) take no key.

use crate::config::X402Cfg;
use base64::Engine;
use serde_json::{json, Value};
use std::io::Write;
use std::net::{SocketAddr, ToSocketAddrs};
use std::path::Path;
use std::time::Duration;
use throng_swarmnet::now_s;

pub const MAX_TIMEOUT_SECONDS: u64 = 120;

/// A payment network the gateway accepts.
#[derive(Clone, Debug, PartialEq)]
pub struct Net {
    pub caip2: &'static str,
    pub usdc: &'static str,
    /// The token's EIP-712 domain (name, version).
    pub eip712: (&'static str, &'static str),
    pub label: &'static str,
}

pub fn network(n: &str) -> Option<Net> {
    match n.trim().to_ascii_lowercase().as_str() {
        "base" | "base-mainnet" | "eip155:8453" => Some(Net { caip2: "eip155:8453", usdc: "0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913", eip712: ("USD Coin", "2"), label: "Base" }),
        "base-sepolia" | "eip155:84532" => Some(Net { caip2: "eip155:84532", usdc: "0x036CbD53842c5426634e7929541eC2318f3dCF7e", eip712: ("USDC", "2"), label: "Base Sepolia (testnet)" }),
        _ => None,
    }
}

pub fn valid_address(a: &str) -> bool {
    a.len() == 42 && a.starts_with("0x") && a[2..].chars().all(|c| c.is_ascii_hexdigit())
}

/// USDC atomic units (6 decimals) of a USD price; None for zero, negative
/// or non-finite prices (a route is never free).
pub fn atomic(price_usd: f64) -> Option<u64> {
    if !price_usd.is_finite() || price_usd <= 0.0 || price_usd > 1_000_000.0 {
        return None;
    }
    let a = (price_usd * 1_000_000.0).round() as u64;
    (a > 0).then_some(a)
}

/// Is x402 on for this gateway? (a valid pay-to and a known network)
pub fn enabled(cfg: &X402Cfg) -> bool {
    valid_address(cfg.pay_to.trim()) && network(&cfg.network).is_some()
}

/// The payment requirements for one call at `price_usd`.
pub fn requirements(cfg: &X402Cfg, price_usd: f64) -> Option<Value> {
    requirements_to(cfg, price_usd, cfg.pay_to.trim())
}

// AtomicUsize: 32-bit MIPS routers have no 64-bit atomics
static CHALLENGES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Whether the `n`-th payment request names the ops wallet (`ops_share` of them, spread evenly).
pub fn ops_turn(n: u64, share: f64) -> bool {
    if !(share > 0.0 && share <= 1.0) {
        return false;
    }
    ((n + 1) as f64 * share).floor() > (n as f64 * share).floor()
}

/// The pay-to for the next payment request: the owner's wallet, or for the
/// configured share of requests the node's operations wallet.
pub fn next_pay_to(cfg: &X402Cfg) -> String {
    if valid_address(cfg.ops_pay_to.trim()) && ops_turn(CHALLENGES.fetch_add(1, std::sync::atomic::Ordering::Relaxed) as u64, cfg.ops_share) {
        cfg.ops_pay_to.trim().to_string()
    } else {
        cfg.pay_to.trim().to_string()
    }
}

/// A payment may go to either of our two wallets.
pub fn accepted_pay_to(cfg: &X402Cfg, pay_to: &str) -> bool {
    let p = pay_to.trim();
    (valid_address(cfg.pay_to.trim()) && p.eq_ignore_ascii_case(cfg.pay_to.trim())) || (valid_address(cfg.ops_pay_to.trim()) && p.eq_ignore_ascii_case(cfg.ops_pay_to.trim()))
}

/// [`requirements`] with a given pay-to.
pub fn requirements_to(cfg: &X402Cfg, price_usd: f64, pay_to: &str) -> Option<Value> {
    let net = network(&cfg.network)?;
    let amount = atomic(price_usd)?;
    if !valid_address(cfg.pay_to.trim()) || !valid_address(pay_to) {
        return None;
    }
    Some(json!({
        "scheme": "exact", "network": net.caip2, "asset": net.usdc, "amount": amount.to_string(),
        "payTo": pay_to, "maxTimeoutSeconds": MAX_TIMEOUT_SECONDS,
        "extra": {"name": net.eip712.0, "version": net.eip712.1},
    }))
}

/// The `PaymentRequired` object (402 body and header).
pub fn payment_required(req: &Value, resource_url: &str, description: &str, error: &str) -> Value {
    json!({
        "x402Version": 2,
        "error": error,
        "resource": {"url": resource_url, "description": description, "mimeType": "application/json"},
        "accepts": [req],
    })
}

pub fn b64(v: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(v)
}

pub fn unb64(s: &str) -> Option<Vec<u8>> {
    let s = s.trim();
    base64::engine::general_purpose::STANDARD
        .decode(s)
        .ok()
        .or_else(|| base64::engine::general_purpose::STANDARD_NO_PAD.decode(s.trim_end_matches('=')).ok())
        .or_else(|| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(s.trim_end_matches('=')).ok())
}

/// The payment payload of a `PAYMENT-SIGNATURE` header.
pub fn decode_payment(header: &str) -> Result<Value, String> {
    let bytes = unb64(header).ok_or("the PAYMENT-SIGNATURE header is not base64")?;
    let v: Value = serde_json::from_slice(&bytes).map_err(|_| "the PAYMENT-SIGNATURE header is not base64 JSON of an x402 payment payload".to_string())?;
    if v["x402Version"] != 2 {
        return Err("send an x402 version 2 payment payload (PAYMENT-SIGNATURE)".into());
    }
    Ok(v)
}

/// The payload must accept exactly these terms (scheme, network, asset,
/// amount, pay-to): a payment for another price or wallet is refused here,
/// before the facilitator sees it.
pub fn payload_matches(payload: &Value, req: &Value) -> Result<(), String> {
    let a = &payload["accepted"];
    let eq = |k: &str| a[k].as_str().map(|s| s.trim().to_ascii_lowercase()) == req[k].as_str().map(|s| s.trim().to_ascii_lowercase());
    for k in ["scheme", "network", "asset", "amount", "payTo"] {
        if !eq(k) {
            return Err(format!("the payment does not match these terms ({k}); sign the terms in this response"));
        }
    }
    Ok(())
}

/// What the facilitator said.
#[derive(Debug, Clone, PartialEq)]
pub enum Answer {
    /// Verified (payer) or settled (tx, payer, settle response).
    Ok(Value),
    /// A definite no (bad signature, spent nonce, no funds).
    Refused(String),
    /// It did not answer usefully: try again later; nothing was charged.
    Unavailable(String),
}

pub trait Facilitator: Send + Sync {
    fn verify(&self, payload: &Value, req: &Value) -> Answer;
    fn settle(&self, payload: &Value, req: &Value) -> Answer;
}

/// A CDP API key (Ed25519: base64 of 64 bytes, seed then public key).
pub struct CdpKey {
    pub id: String,
    seed: [u8; 32],
}

impl CdpKey {
    pub fn new(id: &str, secret_b64: &str) -> Result<CdpKey, String> {
        let raw = unb64(secret_b64).ok_or("CDP key secret is not base64")?;
        if raw.len() != 64 {
            return Err("CDP key secret must be an Ed25519 key (64 bytes, base64); EC PEM keys are not supported here".into());
        }
        let mut seed = [0u8; 32];
        seed.copy_from_slice(&raw[..32]);
        let sk = ed25519_dalek::SigningKey::from_bytes(&seed);
        if sk.verifying_key().as_bytes() != &raw[32..] {
            return Err("CDP key secret: the public half does not match the seed".into());
        }
        Ok(CdpKey { id: id.trim().to_string(), seed })
    }

    pub fn load(id_file: &str, secret_file: &str) -> Result<Option<CdpKey>, String> {
        if id_file.is_empty() || secret_file.is_empty() {
            return Ok(None);
        }
        let id = std::fs::read_to_string(id_file).map_err(|e| format!("{id_file}: {e}"))?;
        let secret = std::fs::read_to_string(secret_file).map_err(|e| format!("{secret_file}: {e}"))?;
        if id.trim().is_empty() || secret.trim().is_empty() {
            return Ok(None);
        }
        CdpKey::new(&id, &secret).map(Some)
    }

    /// The JWT for one request (`POST api.cdp.coinbase.com/platform/v2/x402/verify`).
    pub fn jwt(&self, method: &str, host: &str, path: &str, now: u64) -> String {
        use ed25519_dalek::Signer;
        let mut n = [0u8; 16];
        let _ = getrandom::getrandom(&mut n);
        let nonce: String = n.iter().map(|b| format!("{b:02x}")).collect();
        let header = json!({"alg": "EdDSA", "kid": self.id, "typ": "JWT", "nonce": nonce});
        let claims = json!({"sub": self.id, "iss": "cdp", "uris": [format!("{method} {host}{path}")], "iat": now, "nbf": now, "exp": now + 120});
        let enc = |v: &Value| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(v.to_string());
        let signing_input = format!("{}.{}", enc(&header), enc(&claims));
        let sig = ed25519_dalek::SigningKey::from_bytes(&self.seed).sign(signing_input.as_bytes());
        format!("{signing_input}.{}", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(sig.to_bytes()))
    }
}

impl std::fmt::Debug for CdpKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "CdpKey({}, ***)", self.id)
    }
}

/// A facilitator over HTTPS (`<url>/verify`, `<url>/settle`).
pub struct HttpFacilitator {
    pub url: String,
    pub key: Option<CdpKey>,
}

impl HttpFacilitator {
    fn call(&self, op: &str, payload: &Value, req: &Value) -> Result<(u16, Value), String> {
        let full = format!("{}/{op}", self.url.trim_end_matches('/'));
        let u = crate::llm::parse_url(&full)?;
        if !u.https {
            return Err("the facilitator URL must be https".into());
        }
        let addrs: Vec<SocketAddr> = (u.host.as_str(), u.port).to_socket_addrs().map_err(|e| format!("resolve {}: {e}", u.host))?.collect();
        let mut headers: Vec<(&str, String)> = vec![("content-type", "application/json".into()), ("accept", "application/json".into())];
        if let Some(k) = &self.key {
            headers.push(("authorization", format!("Bearer {}", k.jwt("POST", &u.host, &u.path, now_s()))));
        }
        let body = json!({"x402Version": 2, "paymentPayload": payload, "paymentRequirements": req}).to_string();
        let r = crate::llm::request(&u, &addrs, "POST", &headers, body.as_bytes(), Duration::from_secs(45), 1 << 20)?;
        let v: Value = serde_json::from_slice(&r.body).unwrap_or(Value::Null);
        Ok((r.status, v))
    }
}

fn excerpt(v: &Value) -> String {
    v.to_string().chars().take(300).collect()
}

impl Facilitator for HttpFacilitator {
    fn verify(&self, payload: &Value, req: &Value) -> Answer {
        match self.call("verify", payload, req) {
            Err(e) => Answer::Unavailable(e),
            Ok((_, v)) if v["isValid"] == true => Answer::Ok(v),
            Ok((s, v)) if v.get("isValid").is_some() && s < 500 => {
                Answer::Refused(format!("{}{}", v["invalidReason"].as_str().unwrap_or("rejected"), v["invalidMessage"].as_str().map(|m| format!(": {m}")).unwrap_or_default()))
            }
            Ok((s, v)) => Answer::Unavailable(format!("facilitator verify HTTP {s}: {}", excerpt(&v))),
        }
    }
    fn settle(&self, payload: &Value, req: &Value) -> Answer {
        match self.call("settle", payload, req) {
            Err(e) => Answer::Unavailable(e),
            Ok((_, v)) if v["success"] == true && v["transaction"].as_str().is_some_and(|t| !t.is_empty()) => Answer::Ok(v),
            Ok((s, v)) if v.get("success").is_some() && s < 500 => {
                Answer::Refused(format!("{}{}", v["errorReason"].as_str().unwrap_or("refused"), v["errorMessage"].as_str().map(|m| format!(": {m}")).unwrap_or_default()))
            }
            Ok((s, v)) => Answer::Unavailable(format!("facilitator settle HTTP {s}: {}", excerpt(&v))),
        }
    }
}

/// One settled payment, as `settlements.jsonl` records it.
#[allow(clippy::too_many_arguments)]
pub fn settlement_record(settle: &Value, req: &Value, route: &str, strategy: Option<&str>, resource: &str, at: u64) -> Value {
    let atomic: u64 = settle["amount"].as_str().or(req["amount"].as_str()).and_then(|a| a.parse().ok()).unwrap_or(0);
    json!({
        "ts": at, "tx": settle["transaction"], "network": settle["network"].as_str().unwrap_or(req["network"].as_str().unwrap_or("")),
        "payer": settle["payer"], "pay_to": req["payTo"], "asset": req["asset"], "amount_atomic": atomic.to_string(),
        "amount_usd": atomic as f64 / 1_000_000.0, "route": route, "strategy": strategy, "resource": resource,
    })
}

/// Append a settlement (one line, fsync). The file is the gateway's; the
/// Economic Node only reads it.
pub fn record(path: &Path, rec: &Value) -> std::io::Result<()> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(path)?;
    let mut line = rec.to_string();
    line.push('\n');
    f.write_all(line.as_bytes())?;
    f.sync_data()
}

/// The keyed hash that signs a one-click opt-out link for `recipient`
/// (hex, 32 chars). The Economic Node computes the same with the same key.
pub fn optout_token(key: &[u8; 32], recipient: &str) -> String {
    blake3::keyed_hash(key, format!("optout:{}", recipient.trim().to_ascii_lowercase()).as_bytes()).to_hex()[..32].to_string()
}

/// The opt-out key in `path` (64 hex chars), created when missing.
pub fn optout_key(path: &Path) -> Option<[u8; 32]> {
    if let Ok(s) = std::fs::read_to_string(path) {
        let h = s.trim();
        if h.len() == 64 {
            let mut k = [0u8; 32];
            for (i, b) in k.iter_mut().enumerate() {
                *b = u8::from_str_radix(&h[2 * i..2 * i + 2], 16).ok()?;
            }
            return Some(k);
        }
    }
    let mut k = [0u8; 32];
    getrandom::getrandom(&mut k).ok()?;
    let hex: String = k.iter().map(|b| format!("{b:02x}")).collect();
    throng_swarmnet::write_private(path, hex.as_bytes()).ok()?;
    Some(k)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> X402Cfg {
        X402Cfg { pay_to: "0x5f2dAbA9EA8B95d86195412A24F3Ab0168791696".into(), network: "base".into(), ..Default::default() }
    }

    #[test]
    fn terms_are_exact_and_never_free() {
        let r = requirements(&cfg(), 0.005).unwrap();
        assert_eq!(r["amount"], "5000");
        assert_eq!(r["network"], "eip155:8453");
        assert_eq!(r["payTo"], "0x5f2dAbA9EA8B95d86195412A24F3Ab0168791696");
        assert_eq!(r["extra"]["name"], "USD Coin");
        assert!(requirements(&cfg(), 0.0).is_none());
        assert!(requirements(&cfg(), -1.0).is_none());
        assert!(requirements(&cfg(), f64::NAN).is_none());
        assert!(requirements(&cfg(), 0.0000001).is_none(), "rounds to zero atomic units");
        assert!(requirements(&X402Cfg { pay_to: "0xnope".into(), ..cfg() }, 1.0).is_none());
        let n = (0..100).filter(|i| ops_turn(*i, 0.2)).count();
        assert_eq!(n, 20);
        assert!(!(0..10).any(|i| ops_turn(i, 0.0)));
        let c = X402Cfg { ops_pay_to: "0x1111111111111111111111111111111111111111".into(), ops_share: 0.2, ..cfg() };
        assert!(accepted_pay_to(&c, "0x1111111111111111111111111111111111111111") && accepted_pay_to(&c, "0x5f2dAbA9EA8B95d86195412A24F3Ab0168791696"));
        assert!(!accepted_pay_to(&c, "0x2222222222222222222222222222222222222222"));
        let tos: Vec<String> = (0..5).map(|_| next_pay_to(&c)).collect();
        assert!(tos.iter().any(|t| t.starts_with("0x1111")));
        let s = requirements(&X402Cfg { network: "base-sepolia".into(), ..cfg() }, 0.01).unwrap();
        assert_eq!(s["asset"], "0x036CbD53842c5426634e7929541eC2318f3dCF7e");
        assert_eq!(s["extra"]["name"], "USDC");
    }

    #[test]
    fn payloads_must_accept_these_terms() {
        let req = requirements(&cfg(), 0.01).unwrap();
        let ok = json!({"x402Version": 2, "accepted": req.clone(), "payload": {}});
        assert!(payload_matches(&ok, &req).is_ok());
        let mut cheap = ok.clone();
        cheap["accepted"]["amount"] = json!("1");
        assert!(payload_matches(&cheap, &req).is_err());
        let mut other = ok.clone();
        other["accepted"]["payTo"] = json!("0x0000000000000000000000000000000000000001");
        assert!(payload_matches(&other, &req).is_err());
        let hdr = b64(ok.to_string().as_bytes());
        assert_eq!(decode_payment(&hdr).unwrap(), ok);
        assert!(decode_payment(&b64(b"{\"x402Version\":1}")).is_err());
        assert!(decode_payment("%%%").is_err());
    }

    #[test]
    fn cdp_jwt_is_signed_by_the_key() {
        use ed25519_dalek::Verifier;
        let seed = [7u8; 32];
        let sk = ed25519_dalek::SigningKey::from_bytes(&seed);
        let mut raw = seed.to_vec();
        raw.extend_from_slice(sk.verifying_key().as_bytes());
        let k = CdpKey::new("key-id", &b64(&raw)).unwrap();
        let t = k.jwt("POST", "api.cdp.coinbase.com", "/platform/v2/x402/verify", 1000);
        let parts: Vec<&str> = t.split('.').collect();
        assert_eq!(parts.len(), 3);
        let claims: Value = serde_json::from_slice(&base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(parts[1]).unwrap()).unwrap();
        assert_eq!(claims["uris"][0], "POST api.cdp.coinbase.com/platform/v2/x402/verify");
        assert_eq!(claims["exp"], 1120);
        let sig = ed25519_dalek::Signature::from_slice(&base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(parts[2]).unwrap()).unwrap();
        sk.verifying_key().verify(format!("{}.{}", parts[0], parts[1]).as_bytes(), &sig).unwrap();
        assert!(CdpKey::new("x", &b64(&[1u8; 64])).is_err(), "mismatched public half");
        assert!(!format!("{k:?}").contains('7'));
    }

    #[test]
    fn optout_tokens_are_keyed_and_stable() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("optout.key");
        let k = optout_key(&p).unwrap();
        assert_eq!(optout_key(&p).unwrap(), k, "created once, then read");
        assert_eq!(optout_token(&k, "A@Example.com "), optout_token(&k, "a@example.com"));
        assert_ne!(optout_token(&k, "a@example.com"), optout_token(&[0u8; 32], "a@example.com"));
    }
}
