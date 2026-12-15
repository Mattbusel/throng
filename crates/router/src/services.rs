//! The service gateway: one HTTP listener that a public tunnel (Tailscale
//! Funnel, Cloudflare Tunnel) points at, and that forwards
//! `/<service>/<rest>` to a service listening on this router's loopback.
//!
//! * Off unless `service_listen` is set (UCI `service_port`); it binds
//!   loopback by default, so only the tunnel client on the router reaches it.
//! * Routes come from `services_file` (`<state_dir>/services.json`,
//!   `{"services":{"<name>":{"port":9001,"strategy":"s1","price_usd":0.01}}}`),
//!   written by the Economic Node's executor when its policy clears an
//!   `expose_service` (and a price, through `publish_listing`/`set_price`),
//!   read on every request; nothing else can add a route.
//! * Backends are `127.0.0.1:<port>` only, ports 1024-65535, never the
//!   swarm port, the control API or the gateway itself. Nothing else on the
//!   router (LuCI, SSH, ubus, the control API) is reachable through it.
//! * With x402 on (`x402.pay_to` set): every call to a route must be paid at
//!   the route's price (see [`crate::x402`]); a route without a price is not
//!   served (503), never served free. The gateway also serves
//!   `/.well-known/x402` and `/openapi.json` (with `x-payment-info`) listing
//!   the priced routes, for x402 discovery directories.
//! * `GET /_health` answers `ok` (the tunnel's health check);
//!   `/_optout?r=<recipient>&t=<token>` records a one-click opt-out from an
//!   email the node sent (the token is keyed, so nobody can opt out others).

use crate::core::Core;
use crate::x402::{self, Answer, Facilitator, HttpFacilitator};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::Write;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;
use throng_swarmnet::minihttp::{read_request, read_response, write_response, Request, Response};
use throng_swarmnet::now_s;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Route {
    pub port: u16,
    /// The strategy that exposed it (settlements are attributed to it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strategy: Option<String>,
    /// Price of one call in USD, from the cleared listing or price.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub price_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
struct File {
    #[serde(default)]
    services: BTreeMap<String, Route>,
}

/// The routes as the file says now (a small file, read per request, so a
/// change applies at once and a removed route stops at once).
pub fn routes(path: &std::path::Path) -> BTreeMap<String, Route> {
    let mut map = std::fs::read(path).ok().and_then(|b| serde_json::from_slice::<File>(&b).ok()).map(|f| f.services).unwrap_or_default();
    map.retain(|k, r| valid_name(k) && r.port >= 1024);
    map
}

/// A service name as it appears in a URL path.
pub fn valid_name(n: &str) -> bool {
    !n.is_empty() && n.len() <= 63 && !n.starts_with('_') && n.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

fn hop(h: &str) -> bool {
    matches!(h.to_ascii_lowercase().as_str(), "connection" | "keep-alive" | "proxy-connection" | "transfer-encoding" | "upgrade" | "te" | "trailer" | "content-length" | "host")
}

pub fn serve(core: Arc<Core>, l: TcpListener) {
    let x = &core.cfg.x402;
    let key = match x402::CdpKey::load(&x.cdp_key_id_file, &x.cdp_key_secret_file) {
        Ok(k) => k,
        Err(e) => {
            core.note(format!("service gateway: CDP key not usable ({e}); facilitator calls go unauthenticated"));
            None
        }
    };
    let fac: Arc<dyn Facilitator> = Arc::new(HttpFacilitator { url: x.facilitator_url.clone(), key });
    serve_with(core, l, fac)
}

/// [`serve`] with a given facilitator (tests use a fake one).
pub fn serve_with(core: Arc<Core>, l: TcpListener, fac: Arc<dyn Facilitator>) {
    let paid = if x402::enabled(&core.cfg.x402) {
        format!("x402 on: {} pays {} on {}", core.cfg.x402.facilitator_url, core.cfg.x402.pay_to, core.cfg.x402.network)
    } else {
        "x402 off (no pay_to): routes are forwarded unpaid".to_string()
    };
    let _ = x402::optout_key(&core.cfg.optout_key_file());
    core.note(format!("service gateway on http://{} (routes in {}; {paid})", l.local_addr().map(|a| a.to_string()).unwrap_or_default(), core.cfg.services_file().display()));
    let open = Arc::new(AtomicU32::new(0));
    for s in l.incoming() {
        let Ok(mut s) = s else { continue };
        if open.load(Ordering::Relaxed) >= 32 {
            let _ = write_response(&mut s, 503, "text/plain", b"busy");
            continue;
        }
        let (c, o, f) = (core.clone(), open.clone(), fac.clone());
        o.fetch_add(1, Ordering::Relaxed);
        let _ = std::thread::Builder::new().stack_size(256 * 1024).spawn(move || {
            let _ = s.set_read_timeout(Some(Duration::from_secs(30)));
            let _ = s.set_write_timeout(Some(Duration::from_secs(30)));
            handle(&c, &*f, &mut s);
            o.fetch_sub(1, Ordering::Relaxed);
        });
    }
}

fn respond(s: &mut TcpStream, status: u16, ct: &str, extra: &[(&str, String)], body: &[u8]) {
    let mut head = format!(
        "HTTP/1.1 {status} {}\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\n",
        throng_swarmnet::minihttp::reason(status),
        body.len()
    );
    for (k, v) in extra {
        if !v.contains(['\r', '\n']) {
            head.push_str(&format!("{k}: {v}\r\n"));
        }
    }
    head.push_str("\r\n");
    let _ = s.write_all(head.as_bytes()).and_then(|_| s.write_all(body)).and_then(|_| s.flush());
}

fn json_resp(s: &mut TcpStream, status: u16, extra: &[(&str, String)], v: &Value) {
    respond(s, status, "application/json", extra, serde_json::to_string_pretty(v).unwrap_or_default().as_bytes());
}

/// The public origin (`https://host`) the request came in on.
fn origin(core: &Core, req: &Request) -> String {
    let u = core.cfg.x402.public_url.trim().trim_end_matches('/');
    if !u.is_empty() {
        return u.to_string();
    }
    let h = req.header("x-forwarded-host").or(req.header("host")).unwrap_or("localhost");
    let h: String = h.chars().filter(|c| c.is_ascii_alphanumeric() || ".-:[]".contains(*c)).collect();
    format!("https://{h}")
}

fn query_param(path: &str, key: &str) -> Option<String> {
    let q = path.split_once('?')?.1;
    q.split('&').find_map(|kv| {
        let (k, v) = kv.split_once('=')?;
        (k == key).then(|| pct_decode(v))
    })
}

fn pct_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < b.len() => match std::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok()).ok_or(()) {
                Ok(v) => {
                    out.push(v);
                    i += 2;
                }
                Err(_) => out.push(b'%'),
            },
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn handle(core: &Core, fac: &dyn Facilitator, s: &mut TcpStream) {
    let Ok(req) = read_request(&mut *s, 4 << 20) else {
        let _ = write_response(s, 400, "text/plain", b"bad request");
        return;
    };
    let path = req.path.clone();
    let bare = path.split('?').next().unwrap_or("");
    if bare == "/_health" {
        let _ = write_response(s, 200, "text/plain", b"ok");
        return;
    }
    if bare == "/_optout" {
        return optout(core, &req, s);
    }
    let routes = routes(&core.cfg.services_file());
    let paid = x402::enabled(&core.cfg.x402);
    if paid && (bare == "/.well-known/x402" || bare == "/openapi.json") {
        let o = origin(core, &req);
        let doc = if bare == "/openapi.json" { openapi(core, &o, &routes) } else { well_known(&o, &routes) };
        return json_resp(s, 200, &[("Access-Control-Allow-Origin", "*".into())], &doc);
    }
    let trimmed = path.trim_start_matches('/');
    let (name, rest) = match trimmed.find(['/', '?']) {
        Some(i) => (&trimmed[..i], &trimmed[i..]),
        None => (trimmed, ""),
    };
    let rest = if rest.is_empty() {
        "/".to_string()
    } else if rest.starts_with('?') {
        format!("/{rest}")
    } else {
        rest.to_string()
    };
    let Some(route) = routes.get(name).cloned().filter(|_| valid_name(name)) else {
        let _ = write_response(s, 404, "text/plain", b"no such service");
        return;
    };
    let reserved: Vec<u16> = core.bound.lock().unwrap().map(|(a, b)| vec![a.port(), b.port()]).unwrap_or_default();
    if reserved.contains(&route.port) || core.cfg.service_listen.ends_with(&format!(":{}", route.port)) {
        let _ = write_response(s, 403, "text/plain", b"reserved port");
        return;
    }
    if !paid {
        return match forward(&req, name, &rest, route.port, &[]) {
            Ok(r) => send(s, &r, &[]),
            Err((c, m)) => {
                let _ = write_response(s, c, "text/plain", m.as_bytes());
            }
        };
    }
    paid_call(core, fac, s, &req, name, &rest, &route)
}

const CORS_EXPOSE: &str = "PAYMENT-REQUIRED, PAYMENT-RESPONSE";

fn paid_call(core: &Core, fac: &dyn Facilitator, s: &mut TcpStream, req: &Request, name: &str, rest: &str, route: &Route) {
    let cors = ("Access-Control-Expose-Headers", CORS_EXPOSE.to_string());
    // a payment names one of our two wallets; an unpaid request gets the next pay-to in rotation
    let signed = req.header("payment-signature").and_then(|h| x402::decode_payment(h).ok());
    let pay_to =
        signed.as_ref().and_then(|p| p["accepted"]["payTo"].as_str()).filter(|p| x402::accepted_pay_to(&core.cfg.x402, p)).map(String::from).unwrap_or_else(|| x402::next_pay_to(&core.cfg.x402));
    let Some(terms) = route.price_usd.and_then(|p| x402::requirements_to(&core.cfg.x402, p, &pay_to)) else {
        return json_resp(s, 503, &[cors], &json!({"error": "this service has no price yet; it is not served until it has one"}));
    };
    let price = route.price_usd.unwrap_or(0.0);
    let net = x402::network(&core.cfg.x402.network).map(|n| n.label).unwrap_or("Base");
    let resource = format!("{}/{name}{}", origin(core, req), rest.split('?').next().unwrap_or("/"));
    let desc = if route.description.is_empty() { route.title.clone() } else { route.description.clone() };
    let challenge = |s: &mut TcpStream, error: &str| {
        let pr = x402::payment_required(&terms, &resource, &desc, error);
        json_resp(s, 402, &[cors.clone(), ("PAYMENT-REQUIRED", x402::b64(pr.to_string().as_bytes()))], &pr);
    };
    let Some(sig) = req.header("payment-signature") else {
        if req.header("x-payment").is_some() {
            return challenge(s, "This endpoint speaks x402 version 2: send the payment in PAYMENT-SIGNATURE (X-PAYMENT is version 1).");
        }
        return challenge(s, &format!("Payment required: ${price} in USDC on {net} for this call."));
    };
    let payload = match x402::decode_payment(sig) {
        Ok(p) => p,
        Err(e) => return challenge(s, &e),
    };
    if let Err(e) = x402::payload_matches(&payload, &terms) {
        return challenge(s, &e);
    }
    match fac.verify(&payload, &terms) {
        Answer::Ok(_) => {}
        Answer::Refused(why) => return challenge(s, &format!("The payment did not verify: {why}. Sign a fresh payment for these terms.")),
        Answer::Unavailable(e) => {
            core.note(format!("x402 verify for /{name}: {e}"));
            return json_resp(s, 503, &[cors, ("Retry-After", "10".into())], &json!({"error": "the payment could not be verified right now; nothing was charged; try again"}));
        }
    }
    // Verified: the service answers; the answer goes out only once paid.
    let answer = match forward(req, name, rest, route.port, &["payment-signature", "x-payment"]) {
        Ok(r) => r,
        Err((c, m)) => {
            let _ = write_response(s, c, "text/plain", format!("{m}; nothing was charged").as_bytes());
            return;
        }
    };
    if answer.status >= 400 {
        // a failed call is never settled
        return send(s, &answer, &[cors]);
    }
    match fac.settle(&payload, &terms) {
        Answer::Ok(v) => {
            let rec = x402::settlement_record(&v, &terms, name, route.strategy.as_deref(), &resource, now_s());
            if let Err(e) = x402::record(&core.cfg.settlements_file(), &rec) {
                core.note(format!("x402: settled {} but could not record it: {e}", v["transaction"]));
            }
            core.note(format!("x402: /{name} paid ${price} (tx {})", v["transaction"].as_str().unwrap_or("")));
            send(s, &answer, &[cors, ("PAYMENT-RESPONSE", x402::b64(v.to_string().as_bytes()))]);
        }
        Answer::Refused(why) => challenge(s, &format!("Payment settlement was refused: {why}. The answer was withheld.")),
        Answer::Unavailable(e) => {
            core.note(format!("x402 settle for /{name}: {e}"));
            json_resp(s, 503, &[cors, ("Retry-After", "10".into())], &json!({"error": "the payment could not be settled right now; the answer was withheld"}));
        }
    }
}

/// Send the request to the service on loopback and read its whole answer.
fn forward(req: &Request, name: &str, rest: &str, port: u16, drop: &[&str]) -> Result<Response, (u16, &'static str)> {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut b = TcpStream::connect_timeout(&addr, Duration::from_secs(5)).map_err(|_| (502, "service not running"))?;
    let _ = b.set_read_timeout(Some(Duration::from_secs(120)));
    let mut head = format!("{} {rest} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\nX-Forwarded-Prefix: /{name}\r\n", req.method);
    for (k, v) in &req.headers {
        if !hop(k) && !v.contains(['\r', '\n']) && !drop.iter().any(|d| k.eq_ignore_ascii_case(d)) {
            head.push_str(&format!("{k}: {v}\r\n"));
        }
    }
    if let Some(h) = req.header("host") {
        if !h.contains(['\r', '\n']) {
            head.push_str(&format!("X-Forwarded-Host: {h}\r\n"));
        }
    }
    head.push_str(&format!("Content-Length: {}\r\n\r\n", req.body.len()));
    b.write_all(head.as_bytes()).and_then(|_| b.write_all(&req.body)).map_err(|_| (502, "service write failed"))?;
    read_response(&mut b, 32 << 20).map_err(|_| (502, "bad answer from the service"))
}

fn send(s: &mut TcpStream, resp: &Response, extra: &[(&str, String)]) {
    let mut out = format!("HTTP/1.1 {} {}\r\n", resp.status, throng_swarmnet::minihttp::reason(resp.status));
    for (k, v) in &resp.headers {
        let lk = k.to_ascii_lowercase();
        if !hop(k) && !v.contains(['\r', '\n']) && !extra.iter().any(|(e, _)| e.eq_ignore_ascii_case(&lk)) {
            out.push_str(&format!("{k}: {v}\r\n"));
        }
    }
    for (k, v) in extra {
        if !v.contains(['\r', '\n']) {
            out.push_str(&format!("{k}: {v}\r\n"));
        }
    }
    out.push_str(&format!("Content-Length: {}\r\nConnection: close\r\n\r\n", resp.body.len()));
    let _ = s.write_all(out.as_bytes()).and_then(|_| s.write_all(&resp.body)).and_then(|_| s.flush());
}

fn priced(routes: &BTreeMap<String, Route>) -> impl Iterator<Item = (&String, &Route, f64)> {
    routes.iter().filter_map(|(n, r)| r.price_usd.filter(|p| x402::atomic(*p).is_some()).map(|p| (n, r, p)))
}

/// `/.well-known/x402`: the priced routes (each answers a bare call with a
/// 402 challenge).
pub fn well_known(origin: &str, routes: &BTreeMap<String, Route>) -> Value {
    let resources: Vec<String> = priced(routes).map(|(n, _, _)| format!("{origin}/{n}/")).collect();
    let lines: Vec<String> = priced(routes).map(|(n, r, p)| format!("{origin}/{n}/ (${p}): {}", if r.description.is_empty() { &r.title } else { &r.description })).collect();
    json!({"version": 1, "resources": resources, "instructions": format!("Pay per call over x402 v2 (USDC). {}", lines.join(" "))})
}

/// `/openapi.json` with `x-payment-info` on every priced route.
pub fn openapi(core: &Core, origin: &str, routes: &BTreeMap<String, Route>) -> Value {
    let net = x402::network(&core.cfg.x402.network).map(|n| (n.caip2, n.label)).unwrap_or(("eip155:8453", "Base"));
    let mut paths = serde_json::Map::new();
    for (n, r, p) in priced(routes) {
        let summary = if r.title.is_empty() { n.clone() } else { r.title.clone() };
        let op = |id: &str| {
            json!({
                "operationId": format!("{id}_{}", n.replace('-', "_")), "summary": summary, "description": r.description,
                "x-payment-info": {"protocols": [{"x402": {}}], "price": {"mode": "fixed", "currency": "USD", "amount": format!("{p}")}},
                "responses": {
                    "200": {"description": "The answer (released after the payment settled; the receipt is in PAYMENT-RESPONSE)."},
                    "402": {"description": format!("Payment required: ${p} in USDC on {} ({}) over x402 v2. The terms are in the PAYMENT-REQUIRED header; retry with PAYMENT-SIGNATURE.", net.1, net.0)}
                }
            })
        };
        paths.insert(format!("/{n}/"), json!({"get": op("get"), "post": op("post")}));
    }
    let title = if core.cfg.x402.service_name.is_empty() { core.cfg.name.clone() } else { core.cfg.x402.service_name.clone() };
    json!({"openapi": "3.1.0", "info": {"title": title, "version": "1", "description": "Pay-per-call services over x402 v2 (USDC)."}, "servers": [{"url": origin}], "paths": paths})
}

fn optout(core: &Core, req: &Request, s: &mut TcpStream) {
    let (Some(r), Some(t)) = (query_param(&req.path, "r"), query_param(&req.path, "t")) else {
        let _ = write_response(s, 400, "text/plain", b"this opt-out link is incomplete");
        return;
    };
    let r = r.trim().to_ascii_lowercase();
    let Some(key) = x402::optout_key(&core.cfg.optout_key_file()) else {
        let _ = write_response(s, 503, "text/plain", b"opt-out is unavailable right now; reply to the email instead");
        return;
    };
    if r.is_empty() || r.len() > 320 || r.contains(['\r', '\n']) || x402::optout_token(&key, &r) != t.trim() {
        let _ = write_response(s, 400, "text/plain", b"this opt-out link is not valid");
        return;
    }
    let rec = json!({"ts": now_s(), "recipient": r, "via": "one-click link", "method": req.method});
    if x402::record(&core.cfg.optouts_file(), &rec).is_err() {
        let _ = write_response(s, 503, "text/plain", b"opt-out could not be recorded right now; reply to the email instead");
        return;
    }
    core.note("opt-out recorded from a one-click link");
    let _ = write_response(s, 200, "text/plain; charset=utf-8", format!("Done: {r} will not be contacted again.").as_bytes());
}

#[cfg(test)]
mod tests {
    #[test]
    fn query_params_decode() {
        assert_eq!(super::query_param("/_optout?r=a%40b.com&t=abc", "r").as_deref(), Some("a@b.com"));
        assert_eq!(super::query_param("/_optout?r=a%40b.com&t=abc", "t").as_deref(), Some("abc"));
        assert_eq!(super::query_param("/_optout?r=x%4", "r").as_deref(), Some("x%4"));
        assert!(super::query_param("/_optout", "r").is_none());
    }
}

/// The node's own gasless USDC transfers (EIP-3009 authorizations it signed
/// with its operations wallet): the facilitator verifies and settles them and
/// pays the gas. Called on the control API (bearer token) by the economy node.
pub fn settle_own(core: &Core, body: &[u8]) -> (u16, Value) {
    own(core, body, true)
}

/// [`settle_own`] without settling: the facilitator only verifies.
pub fn verify_own(core: &Core, body: &[u8]) -> (u16, Value) {
    own(core, body, false)
}

fn own(core: &Core, body: &[u8], settle: bool) -> (u16, Value) {
    let v: Value = match serde_json::from_slice(body) {
        Ok(v) => v,
        Err(e) => return (400, json!({"error": format!("body: {e}")})),
    };
    let (payload, req) = (&v["paymentPayload"], &v["paymentRequirements"]);
    if let Err(e) = x402::payload_matches(payload, req) {
        return (400, json!({"error": e}));
    }
    let x = &core.cfg.x402;
    let key = x402::CdpKey::load(&x.cdp_key_id_file, &x.cdp_key_secret_file).ok().flatten();
    let fac = HttpFacilitator { url: x.facilitator_url.clone(), key };
    match fac.verify(payload, req) {
        Answer::Ok(v) if !settle => return (200, v),
        Answer::Ok(_) => {}
        Answer::Refused(w) | Answer::Unavailable(w) => return (502, json!({"error": format!("verify: {w}")})),
    }
    match fac.settle(payload, req) {
        Answer::Ok(r) => {
            core.note(format!("x402: own transfer of {} to {} settled (tx {})", req["amount"], req["payTo"], r["transaction"].as_str().unwrap_or("")));
            (200, r)
        }
        Answer::Refused(w) => (502, json!({"error": format!("settle refused: {w}")})),
        Answer::Unavailable(w) => (503, json!({"error": format!("settle unavailable: {w}")})),
    }
}
