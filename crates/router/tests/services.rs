//! The service gateway over real sockets: routes from services.json,
//! loopback backends only, reserved ports refused, health endpoint.

use std::io::{Read, Write};
use std::net::TcpListener;
use throng_router::config::Config;

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

fn get(port: u16, path: &str) -> (u16, String) {
    let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    write!(s, "GET {path} HTTP/1.1\r\nHost: svc.example.ts.net\r\nX-Payment: abc\r\nConnection: close\r\n\r\n").unwrap();
    let mut out = String::new();
    s.read_to_string(&mut out).unwrap();
    (out.split_whitespace().nth(1).unwrap().parse().unwrap(), out)
}

#[test]
fn gateway_forwards_only_registered_loopback_services() {
    // a backend that echoes what it got
    let be = TcpListener::bind("127.0.0.1:0").unwrap();
    let be_port = be.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for s in be.incoming().take(2) {
            let mut s = s.unwrap();
            let mut buf = [0u8; 8192];
            let n = s.read(&mut buf).unwrap();
            let req = String::from_utf8_lossy(&buf[..n]).into_owned();
            let line = req.lines().next().unwrap_or("").to_string();
            let fwd = req.lines().find(|l| l.starts_with("X-Forwarded-Prefix")).unwrap_or("").to_string();
            let pay = req.lines().find(|l| l.to_ascii_lowercase().starts_with("x-payment")).unwrap_or("").to_string();
            let body = format!("{line}|{fwd}|{pay}");
            write!(s, "HTTP/1.1 402 Payment Required\r\nPayment-Required: x402\r\nContent-Length: {}\r\n\r\n{body}", body.len()).unwrap();
        }
    });
    let dir = std::env::temp_dir().join(format!("throng-router-svc-{}", throng_swarmnet::random_id()));
    std::fs::create_dir_all(&dir).unwrap();
    let svc_port = free_port();
    let cfg = Config {
        name: "svc".into(),
        state_dir: dir.clone(),
        listen: "127.0.0.1:0".into(),
        api_listen: "127.0.0.1:0".into(),
        service_listen: format!("127.0.0.1:{svc_port}"),
        mdns: false,
        ..Default::default()
    };
    let core = throng_router::start(cfg).unwrap();
    let api_port = core.bound.lock().unwrap().unwrap().1.port();
    std::fs::write(dir.join("services.json"), format!("{{\"services\":{{\"geo-api\":{{\"port\":{be_port}}},\"api\":{{\"port\":{api_port}}},\"Bad\":{{\"port\":{be_port}}}}}}}")).unwrap();

    assert_eq!(get(svc_port, "/_health").0, 200);
    let (code, out) = get(svc_port, "/geo-api/v1/lookup?ip=1.1.1.1");
    assert_eq!(code, 402, "{out}");
    assert!(out.contains("GET /v1/lookup?ip=1.1.1.1 HTTP/1.1"), "{out}");
    assert!(out.contains("X-Forwarded-Prefix: /geo-api"), "{out}");
    assert!(out.contains("abc"), "payment headers pass through: {out}");
    assert!(out.contains("Payment-Required: x402"), "{out}");
    assert_eq!(get(svc_port, "/nope/x").0, 404);
    assert_eq!(get(svc_port, "/Bad/x").0, 404, "invalid names never route");
    assert_eq!(get(svc_port, "/api/api/status").0, 403, "the control API is never published");
    // a route whose service is not running
    std::fs::write(dir.join("services.json"), format!("{{\"services\":{{\"down\":{{\"port\":{}}}}}}}", free_port())).unwrap();
    assert_eq!(get(svc_port, "/down/").0, 502);
    assert_eq!(get(svc_port, "/geo-api/").0, 404, "routes follow the file");
}

// ---------------------------------------------------------------- x402

use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use throng_router::x402::{self, Answer, Facilitator};

#[derive(Default)]
struct FakeFacilitator {
    verified: Mutex<Vec<Value>>,
    settled: Mutex<Vec<Value>>,
}

impl Facilitator for FakeFacilitator {
    fn verify(&self, payload: &Value, req: &Value) -> Answer {
        self.verified.lock().unwrap().push(payload.clone());
        assert_eq!(&payload["accepted"], req, "the gateway only asks about its own terms");
        match payload["payload"]["signature"].as_str() {
            Some("good") | Some("unsettleable") => Answer::Ok(json!({"isValid": true, "payer": "0xbuyer"})),
            Some("flaky") => Answer::Unavailable("connect: Network unreachable".into()),
            _ => Answer::Refused("invalid_exact_evm_payload_signature".into()),
        }
    }
    fn settle(&self, payload: &Value, req: &Value) -> Answer {
        self.settled.lock().unwrap().push(payload.clone());
        if payload["payload"]["signature"] == "unsettleable" {
            return Answer::Refused("insufficient_funds".into());
        }
        Answer::Ok(json!({"success": true, "transaction": "0xfeed", "network": req["network"], "payer": "0xbuyer"}))
    }
}

fn call(port: u16, method: &str, path: &str, headers: &[(&str, String)]) -> (u16, String) {
    let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    let mut h = String::new();
    for (k, v) in headers {
        h.push_str(&format!("{k}: {v}\r\n"));
    }
    write!(s, "{method} {path} HTTP/1.1\r\nHost: skynet.example.ts.net\r\n{h}Content-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
    let mut out = String::new();
    s.read_to_string(&mut out).unwrap();
    (out.split_whitespace().nth(1).unwrap().parse().unwrap(), out)
}

fn header<'a>(out: &'a str, name: &str) -> Option<&'a str> {
    out.split("\r\n\r\n").next()?.lines().find_map(|l| l.split_once(':').filter(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.trim()))
}

fn body(out: &str) -> &str {
    out.split_once("\r\n\r\n").map(|x| x.1).unwrap_or("")
}

#[test]
fn x402_gateway_quotes_verifies_forwards_settles_and_records() {
    let hits = Arc::new(Mutex::new(0u32));
    let be = TcpListener::bind("127.0.0.1:0").unwrap();
    let be_port = be.local_addr().unwrap().port();
    let h2 = hits.clone();
    std::thread::spawn(move || {
        for s in be.incoming() {
            let mut s = s.unwrap();
            let mut buf = [0u8; 8192];
            let n = s.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]).into_owned();
            *h2.lock().unwrap() += 1;
            assert!(!req.to_ascii_lowercase().contains("payment-signature"), "the payment header is not forwarded");
            let (code, b) = if req.starts_with("GET /fail") { ("500 Internal Server Error", "boom") } else { ("200 OK", "{\"answer\":42}") };
            let _ = write!(s, "HTTP/1.1 {code}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{b}", b.len());
        }
    });
    let dir = std::env::temp_dir().join(format!("throng-router-x402-{}", throng_swarmnet::random_id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut cfg = Config { name: "svc".into(), state_dir: dir.clone(), listen: "127.0.0.1:0".into(), api_listen: "127.0.0.1:0".into(), mdns: false, ..Default::default() };
    cfg.x402.pay_to = "0x5f2dAbA9EA8B95d86195412A24F3Ab0168791696".into();
    cfg.x402.network = "base-sepolia".into();
    cfg.x402.public_url = "https://skynet.example.ts.net".into();
    let core = throng_router::start(cfg).unwrap();
    let fac = Arc::new(FakeFacilitator::default());
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let (c, f) = (core.clone(), fac.clone());
    std::thread::spawn(move || throng_router::services::serve_with(c, l, f));
    std::fs::write(
        dir.join("services.json"),
        json!({"services": {
            "geo-api": {"port": be_port, "strategy": "st-geo", "price_usd": 0.01, "title": "IP geolocation", "description": "Country and city for an IP."},
            "unpriced": {"port": be_port, "strategy": "st-x"},
            "free": {"port": be_port, "price_usd": 0.0}
        }})
        .to_string(),
    )
    .unwrap();

    // no payment: 402 with the exact terms, in the body and the header
    let (code, out) = call(port, "GET", "/geo-api/v1?ip=1.1.1.1", &[]);
    assert_eq!(code, 402, "{out}");
    let pr: Value = serde_json::from_str(body(&out)).unwrap();
    let hdr: Value = serde_json::from_slice(&x402::unb64(header(&out, "PAYMENT-REQUIRED").unwrap()).unwrap()).unwrap();
    assert_eq!(pr, hdr);
    let terms = pr["accepts"][0].clone();
    assert_eq!(terms["amount"], "10000");
    assert_eq!(terms["payTo"], "0x5f2dAbA9EA8B95d86195412A24F3Ab0168791696");
    assert_eq!(terms["network"], "eip155:84532");
    assert_eq!(pr["resource"]["url"], "https://skynet.example.ts.net/geo-api/v1");
    assert_eq!(*hits.lock().unwrap(), 0, "nothing reaches the service unpaid");

    // routes with no price, or a zero price, are never served
    assert_eq!(call(port, "GET", "/unpriced/", &[]).0, 503);
    assert_eq!(call(port, "GET", "/free/", &[]).0, 503);
    assert_eq!(*hits.lock().unwrap(), 0);

    let pay = |sig: &str, accepted: &Value| x402::b64(json!({"x402Version": 2, "accepted": accepted, "payload": {"signature": sig}}).to_string().as_bytes());
    // a payment for other terms (a lower amount) is refused before the facilitator
    let mut cheap = terms.clone();
    cheap["amount"] = json!("1");
    assert_eq!(call(port, "GET", "/geo-api/v1", &[("PAYMENT-SIGNATURE", pay("good", &cheap))]).0, 402);
    assert!(fac.verified.lock().unwrap().is_empty());
    // a v1 header gets told to use v2
    let (code, out) = call(port, "GET", "/geo-api/v1", &[("X-PAYMENT", "abc".into())]);
    assert_eq!(code, 402);
    assert!(out.contains("version 2"));
    // a bad signature: 402, not forwarded, not settled
    assert_eq!(call(port, "GET", "/geo-api/v1", &[("PAYMENT-SIGNATURE", pay("bad", &terms))]).0, 402);
    // facilitator down: 503, nothing charged, not forwarded
    assert_eq!(call(port, "GET", "/geo-api/v1", &[("PAYMENT-SIGNATURE", pay("flaky", &terms))]).0, 503);
    assert_eq!(*hits.lock().unwrap(), 0);
    assert!(fac.settled.lock().unwrap().is_empty());

    // paid: forwarded, settled, answer released with the receipt
    let (code, out) = call(port, "GET", "/geo-api/v1?ip=1.1.1.1", &[("PAYMENT-SIGNATURE", pay("good", &terms))]);
    assert_eq!(code, 200, "{out}");
    assert_eq!(body(&out), "{\"answer\":42}");
    let receipt: Value = serde_json::from_slice(&x402::unb64(header(&out, "PAYMENT-RESPONSE").unwrap()).unwrap()).unwrap();
    assert_eq!(receipt["transaction"], "0xfeed");
    let rec: Value = serde_json::from_str(std::fs::read_to_string(dir.join("settlements.jsonl")).unwrap().lines().next().unwrap()).unwrap();
    assert_eq!(rec["tx"], "0xfeed");
    assert_eq!(rec["strategy"], "st-geo");
    assert_eq!(rec["route"], "geo-api");
    assert_eq!(rec["amount_atomic"], "10000");
    assert_eq!(rec["pay_to"], "0x5f2dAbA9EA8B95d86195412A24F3Ab0168791696");

    // the service failed: not settled, nothing recorded
    let before = fac.settled.lock().unwrap().len();
    assert_eq!(call(port, "GET", "/geo-api/fail", &[("PAYMENT-SIGNATURE", pay("good", &terms))]).0, 500);
    assert_eq!(fac.settled.lock().unwrap().len(), before);
    // settlement refused: the answer is withheld
    let (code, out) = call(port, "GET", "/geo-api/v1", &[("PAYMENT-SIGNATURE", pay("unsettleable", &terms))]);
    assert_eq!(code, 402);
    assert!(!out.contains("answer\":42"));
    assert_eq!(std::fs::read_to_string(dir.join("settlements.jsonl")).unwrap().lines().count(), 1);

    // discovery documents list priced routes only
    let (code, out) = call(port, "GET", "/.well-known/x402", &[]);
    assert_eq!(code, 200);
    let wk: Value = serde_json::from_str(body(&out)).unwrap();
    assert_eq!(wk["resources"], json!(["https://skynet.example.ts.net/geo-api/"]));
    let (_, out) = call(port, "GET", "/openapi.json", &[]);
    let oa: Value = serde_json::from_str(body(&out)).unwrap();
    assert_eq!(oa["paths"]["/geo-api/"]["get"]["x-payment-info"]["price"]["amount"], "0.01");
    assert!(oa["paths"].get("/unpriced/").is_none() && oa["paths"].get("/free/").is_none());

    // one-click opt-out: only with the keyed token
    let key = x402::optout_key(&dir.join("optout.key")).unwrap();
    let t = x402::optout_token(&key, "buyer@example.com");
    assert_eq!(call(port, "GET", "/_optout?r=buyer%40example.com&t=0000", &[]).0, 400);
    assert!(!dir.join("optouts.jsonl").exists());
    assert_eq!(call(port, "POST", &format!("/_optout?r=buyer%40example.com&t={t}"), &[]).0, 200);
    let o: Value = serde_json::from_str(std::fs::read_to_string(dir.join("optouts.jsonl")).unwrap().lines().next().unwrap()).unwrap();
    assert_eq!(o["recipient"], "buyer@example.com");
}
