//! Outbound HTTPS from the router: model APIs (the coordinator holds the
//! keys) and the SSRF-guarded fetch tool agents use for research.

use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use throng_swarmnet::minihttp::{read_response, Response};
use throng_swarmnet::ssrf;

static TLS: OnceLock<Result<Arc<rustls::ClientConfig>, String>> = OnceLock::new();

const CA_FILES: &[&str] = &["/etc/ssl/certs/ca-certificates.crt", "/etc/ssl/cert.pem", "/etc/pki/tls/certs/ca-bundle.crt"];

fn tls_config() -> Result<Arc<rustls::ClientConfig>, String> {
    TLS.get_or_init(|| {
        let mut roots = rustls::RootCertStore::empty();
        #[cfg(feature = "bundled-roots")]
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let mut files: Vec<String> = std::env::var("SSL_CERT_FILE").ok().into_iter().collect();
        files.extend(CA_FILES.iter().map(|s| s.to_string()));
        for f in files {
            if let Ok(pem) = std::fs::read(&f) {
                use rustls::pki_types::pem::PemObject;
                for c in rustls::pki_types::CertificateDer::pem_slice_iter(&pem).flatten() {
                    let _ = roots.add(c);
                }
                if !roots.is_empty() {
                    break;
                }
            }
        }
        if roots.is_empty() {
            return Err("no CA certificates (install ca-bundle, or set SSL_CERT_FILE)".into());
        }
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let cfg = rustls::ClientConfig::builder_with_provider(provider).with_safe_default_protocol_versions().map_err(|e| e.to_string())?.with_root_certificates(roots).with_no_client_auth();
        Ok(Arc::new(cfg))
    })
    .clone()
}

pub struct Url {
    pub https: bool,
    pub host: String,
    pub port: u16,
    pub path: String,
}

pub fn parse_url(u: &str) -> Result<Url, String> {
    let (https, rest) = if let Some(r) = u.strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = u.strip_prefix("http://") {
        (false, r)
    } else {
        return Err("only http:// and https:// URLs".into());
    };
    let (hostport, path) = match rest.find(['/', '?', '#']) {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let path = path.split('#').next().unwrap_or("/");
    let path = if path.starts_with('?') { format!("/{path}") } else { path.to_string() };
    if hostport.contains('@') {
        return Err("credentials in URLs are refused".into());
    }
    let (host, port) = if let Some(h) = hostport.strip_prefix('[') {
        let (h, r) = h.split_once(']').ok_or("bad IPv6 host")?;
        (h.to_string(), r.strip_prefix(':').map(|p| p.parse().map_err(|_| "bad port")).transpose()?.unwrap_or(if https { 443 } else { 80 }))
    } else {
        match hostport.rsplit_once(':') {
            Some((h, p)) => (h.to_string(), p.parse().map_err(|_| "bad port")?),
            None => (hostport.to_string(), if https { 443 } else { 80 }),
        }
    };
    if host.is_empty() {
        return Err("no host".into());
    }
    Ok(Url { https, host, port, path })
}

fn connect_any(addrs: &[SocketAddr], timeout: Duration) -> io::Result<TcpStream> {
    let mut last = io::Error::new(io::ErrorKind::NotFound, "no address");
    for a in addrs {
        match TcpStream::connect_timeout(a, timeout) {
            Ok(s) => {
                s.set_read_timeout(Some(timeout))?;
                s.set_write_timeout(Some(timeout))?;
                return Ok(s);
            }
            Err(e) => last = e,
        }
    }
    Err(last)
}

/// One HTTP(S) request to already-vetted addresses; reads the whole response.
pub fn request(url: &Url, addrs: &[SocketAddr], method: &str, headers: &[(&str, String)], body: &[u8], timeout: Duration, max: usize) -> Result<Response, String> {
    let tcp = connect_any(addrs, Duration::from_secs(10).min(timeout)).map_err(|e| format!("connect {}: {e}", url.host))?;
    tcp.set_read_timeout(Some(timeout)).ok();
    let host_hdr = if (url.https && url.port == 443) || (!url.https && url.port == 80) { url.host.clone() } else { format!("{}:{}", url.host, url.port) };
    let mut req = format!("{method} {} HTTP/1.1\r\nHost: {host_hdr}\r\nConnection: close\r\nUser-Agent: throng-router/{}\r\nAccept-Encoding: identity\r\n", url.path, env!("CARGO_PKG_VERSION"));
    for (k, v) in headers {
        if v.contains(['\r', '\n']) {
            return Err("bad header value".into());
        }
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    if !body.is_empty() || method == "POST" {
        req.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    req.push_str("\r\n");
    if url.https {
        let cfg = tls_config()?;
        let name = rustls::pki_types::ServerName::try_from(url.host.clone()).map_err(|e| format!("server name: {e}"))?;
        let conn = rustls::ClientConnection::new(cfg, name).map_err(|e| e.to_string())?;
        let mut s = rustls::StreamOwned::new(conn, tcp);
        s.write_all(req.as_bytes()).and_then(|_| s.write_all(body)).and_then(|_| s.flush()).map_err(|e| format!("send to {}: {e}", url.host))?;
        read_response(TolerantEof(s), max).map_err(|e| format!("read from {}: {e}", url.host))
    } else {
        let mut s = tcp;
        s.write_all(req.as_bytes()).and_then(|_| s.write_all(body)).map_err(|e| format!("send to {}: {e}", url.host))?;
        read_response(s, max).map_err(|e| format!("read from {}: {e}", url.host))
    }
}

/// Servers often close TLS without close_notify after a Connection: close
/// response; treat that as end of stream.
struct TolerantEof<R>(R);
impl<R: Read> Read for TolerantEof<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self.0.read(buf) {
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => Ok(0),
            r => r,
        }
    }
}

/// Call a model API with the coordinator's key. `path` is the API path the
/// client used: /v1/messages (anthropic), /v1/chat/completions (openai),
/// /v1beta/models/M:generateContent (gemini).
/// No limit on how long the model takes unless `set_model_timeout` set one
/// (a slow shared local model can queue a call for a long time). 32 bits:
/// 32-bit MIPS routers have no 64-bit atomics.
static MODEL_TIMEOUT_S: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// `model_timeout_s` from the config (0: no limit).
pub fn set_model_timeout(s: u64) {
    MODEL_TIMEOUT_S.store(s.min(u32::MAX as u64) as u32, std::sync::atomic::Ordering::Relaxed);
}

pub fn model_call(base: &str, api: &str, key: &str, path: &str, body: &[u8], version: Option<&str>, beta: Option<&str>) -> Result<Response, String> {
    let ct = ("content-type", "application/json".to_string());
    let (full, headers): (String, Vec<(&str, String)>) = match api {
        "anthropic" => {
            let mut h = vec![("x-api-key", key.to_string()), ("anthropic-version", version.unwrap_or("2023-06-01").to_string()), ct];
            if let Some(b) = beta {
                h.push(("anthropic-beta", b.to_string()));
            }
            (format!("{base}{path}"), h)
        }
        // The OpenAI base carries its version segment (.../v1, .../v1beta/openai).
        "openai" => (format!("{base}{}", path.strip_prefix("/v1").unwrap_or(path)), vec![("authorization", format!("Bearer {key}")), ct]),
        "gemini" => (format!("{base}{path}"), vec![("x-goog-api-key", key.to_string()), ct]),
        _ => return Err(format!("unknown api {api}")),
    };
    let url = parse_url(&full)?;
    let addrs: Vec<SocketAddr> = (url.host.as_str(), url.port).to_socket_addrs().map_err(|e| format!("resolve {}: {e}", url.host))?.collect();
    let t = crate::config::limit_s(MODEL_TIMEOUT_S.load(std::sync::atomic::Ordering::Relaxed) as u64);
    request(&url, &addrs, "POST", &headers, body, Duration::from_secs(t), 32 << 20)
}

/// Fetch a URL for an agent, through the SSRF guard. Follows up to 3
/// redirects, each re-checked. Returns (final url, content type, text).
pub fn fetch(policy: &ssrf::Policy, url: &str, max: usize, timeout: Duration) -> Result<(String, String, String), String> {
    let mut cur = url.to_string();
    for _ in 0..4 {
        let u = parse_url(&cur)?;
        let addrs = policy.resolve(&u.host, u.port)?;
        let r = request(&u, &addrs, "GET", &[("accept", "text/html,text/plain,application/json;q=0.9,*/*;q=0.5".to_string())], &[], timeout, max)?;
        if (300..400).contains(&r.status) {
            let loc = r.header("location").ok_or("redirect without location")?.to_string();
            cur = if loc.starts_with("http://") || loc.starts_with("https://") {
                loc
            } else {
                format!("{}://{}:{}{}{}", if u.https { "https" } else { "http" }, u.host, u.port, if loc.starts_with('/') { "" } else { "/" }, loc)
            };
            continue;
        }
        let ct = r.header("content-type").unwrap_or("").to_string();
        let text = String::from_utf8_lossy(&r.body).into_owned();
        let text = if ct.contains("html") { html_text(&text) } else { text };
        return Ok((cur, ct, format!("HTTP {}\n{}", r.status, text)));
    }
    Err("too many redirects".into())
}

/// Crude HTML to text: drop script/style, tags, collapse whitespace.
pub fn html_text(h: &str) -> String {
    let mut out = String::with_capacity(h.len() / 3);
    let lower = h.to_ascii_lowercase();
    let mut i = 0;
    let b = h.as_bytes();
    while i < b.len() {
        if b[i] == b'<' {
            for skip in ["<script", "<style", "<noscript"] {
                if lower[i..].starts_with(skip) {
                    let close = format!("</{}", &skip[1..]);
                    i = lower[i..].find(&close).map(|j| i + j).unwrap_or(b.len());
                    break;
                }
            }
            match h[i..].find('>') {
                Some(j) => {
                    out.push(' ');
                    i += j + 1;
                }
                None => break,
            }
        } else {
            let next = h[i..].find('<').map(|j| i + j).unwrap_or(b.len());
            out.push_str(&h[i..next]);
            i = next;
        }
    }
    let out = out.replace("&nbsp;", " ").replace("&amp;", "&").replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&#39;", "'");
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// $ per million tokens (input, output) for models the ladder may use.
/// Unknown models are priced at the most expensive listed rate, so a
/// budget is never underestimated.
pub fn price(model: &str) -> (f64, f64) {
    let m = model.rsplit('/').next().unwrap_or(model);
    let table: &[(&str, f64, f64)] = &[
        ("claude-haiku-5-5", 0.10, 0.50),
        ("claude-haiku-4-5", 1.0, 5.0),
        ("claude-sonnet-5-5", 2.0, 10.0),
        ("claude-sonnet-5", 2.0, 10.0),
        ("claude-sonnet-4-6", 3.0, 15.0),
        ("claude-opus-5-5", 4.0, 20.0),
        ("claude-opus-5", 5.0, 25.0),
        ("claude-opus-4-8", 5.0, 25.0),
        ("claude-fable-5-2", 8.0, 40.0),
        ("claude-fable-5-1", 10.0, 50.0),
        ("gemini-3.5-flash-lite", 0.30, 2.50),
        ("gpt-5-mini", 0.25, 2.0),
        ("gpt-5", 1.25, 10.0),
    ];
    table.iter().find(|(id, _, _)| *id == m).map(|(_, i, o)| (*i, *o)).unwrap_or((10.0, 50.0))
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Usage {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
}

impl Usage {
    pub fn cost(&self, model: &str) -> f64 {
        self.cost_at(price(model))
    }
    pub fn cost_at(&self, (i, o): (f64, f64)) -> f64 {
        (self.input as f64 * i + self.cache_read as f64 * i * 0.1 + self.cache_write as f64 * i * 1.25 + self.output as f64 * o) / 1e6
    }
}

fn walk_usage(v: &serde_json::Value, u: &mut Usage) {
    match v {
        serde_json::Value::Object(m) => {
            if let Some(us) = m.get("usage").and_then(|x| x.as_object()) {
                let g = |k: &str| us.get(k).and_then(|x| x.as_u64()).unwrap_or(0);
                u.input = u.input.max(g("input_tokens").max(g("prompt_tokens")));
                u.output = u.output.max(g("output_tokens").max(g("completion_tokens")));
                u.cache_read = u.cache_read.max(g("cache_read_input_tokens"));
                u.cache_write = u.cache_write.max(g("cache_creation_input_tokens"));
            }
            if let Some(us) = m.get("usageMetadata").and_then(|x| x.as_object()) {
                // Gemini: cumulative per streamed chunk; thinking is billed as output.
                let g = |k: &str| us.get(k).and_then(|x| x.as_u64()).unwrap_or(0);
                let cached = g("cachedContentTokenCount");
                u.input = u.input.max(g("promptTokenCount").saturating_sub(cached));
                u.cache_read = u.cache_read.max(cached);
                u.output = u.output.max(g("candidatesTokenCount") + g("thoughtsTokenCount"));
            }
            for (k, x) in m {
                if k != "usage" && k != "usageMetadata" {
                    walk_usage(x, u);
                }
            }
        }
        serde_json::Value::Array(a) => a.iter().for_each(|x| walk_usage(x, u)),
        _ => {}
    }
}

/// Token usage in a response body: plain JSON or an SSE stream (the
/// largest value of each counter across events; Anthropic's message_delta
/// carries the cumulative output count).
pub fn usage_of(body: &str) -> Usage {
    let mut u = Usage::default();
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(body) {
        walk_usage(&v, &mut u);
        return u;
    }
    for l in body.lines() {
        if let Some(d) = l.strip_prefix("data:") {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(d.trim()) {
                walk_usage(&v, &mut u);
            }
        }
    }
    u
}

/// The model a request body names.
pub fn model_of(body: &str) -> Option<String> {
    serde_json::from_str::<serde_json::Value>(body).ok()?.get("model")?.as_str().map(String::from)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn urls_usage_html() {
        let u = parse_url("https://example.com:8443/a/b?q=1#x").unwrap();
        assert!(u.https);
        assert_eq!((u.host.as_str(), u.port, u.path.as_str()), ("example.com", 8443, "/a/b?q=1"));
        let u = parse_url("http://[::1]/").unwrap();
        assert_eq!((u.host.as_str(), u.port), ("::1", 80));
        assert!(parse_url("ftp://x").is_err());
        assert!(parse_url("http://user:pw@x/").is_err());
        let sse = "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":1000,\"output_tokens\":1,\"cache_read_input_tokens\":500}}}\n\nevent: message_delta\ndata: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":200}}\n";
        let us = usage_of(sse);
        assert_eq!(us, Usage { input: 1000, output: 200, cache_read: 500, cache_write: 0 });
        let c = us.cost("claude-haiku-5-5");
        assert!((c - (1000.0 * 0.1 + 500.0 * 0.01 + 200.0 * 0.5) / 1e6).abs() < 1e-12);
        assert_eq!(price("anthropic/claude-sonnet-5-5"), (2.0, 10.0));
        assert_eq!(price("mystery"), (10.0, 50.0));
        let g = "data: {\"usageMetadata\":{\"promptTokenCount\":100,\"candidatesTokenCount\":5}}\n\ndata: {\"usageMetadata\":{\"promptTokenCount\":100,\"candidatesTokenCount\":20,\"thoughtsTokenCount\":30}}\n";
        assert_eq!(usage_of(g), Usage { input: 100, output: 50, cache_read: 0, cache_write: 0 });
        assert_eq!(html_text("<html><style>x{}</style><p>Hi &amp; bye</p><script>evil()</script></html>"), "Hi & bye");
    }

    #[test]
    fn fetch_refuses_router_admin() {
        let p = ssrf::Policy::default();
        for u in ["http://192.168.1.1/cgi-bin/luci", "http://127.0.0.1:80/", "http://[::1]/", "http://169.254.169.254/latest/meta-data/", "http://localhost/ubus"] {
            let e = fetch(&p, u, 1000, Duration::from_secs(2)).unwrap_err();
            assert!(e.contains("blocked") || e.contains("resolve"), "{u}: {e}");
        }
    }
}
