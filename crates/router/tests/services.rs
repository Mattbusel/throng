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
