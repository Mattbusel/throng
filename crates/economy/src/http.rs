//! Outbound HTTP for the node, read-only by construction.
//!
//! There is no general POST: [`Http`] offers authenticated GETs to
//! allowlisted API hosts, guarded GETs to public hosts (SSRF guard, robots.txt,
//! per-host rate limit), and JSON-RPC calls restricted to read methods. The
//! transport is the host's `curl`, driven through a config on stdin so secrets
//! never appear in a process argument list.

use anyhow::{anyhow, bail, Context, Result};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::net::{IpAddr, ToSocketAddrs};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub const USER_AGENT: &str = concat!("throng-economy/", env!("CARGO_PKG_VERSION"));

/// JSON-RPC methods the node may call: reads only.
pub const READ_RPC: &[&str] = &["eth_blockNumber", "eth_getLogs", "eth_getTransactionReceipt", "eth_getBlockByNumber", "eth_chainId"];

/// A secret read from the environment. Never printed.
#[derive(Clone)]
pub struct Secret(String);

impl Secret {
    pub fn from_env(name: &str) -> Option<Secret> {
        std::env::var(name).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty()).map(Secret)
    }
    pub fn new(v: &str) -> Secret {
        Secret(v.to_string())
    }
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(***)")
    }
}

#[derive(Clone, Debug)]
pub struct Response {
    pub status: u16,
    pub body: Vec<u8>,
}

/// The wire. `curl` in production, a mock in tests.
pub trait Transport: Send + Sync {
    /// `pin` = (host, ip) to resolve the host to (SSRF: no re-resolution).
    fn get(&self, url: &str, headers: &[(String, Secret)], pin: Option<(String, IpAddr)>) -> Result<Response>;
    fn post_json(&self, url: &str, body: &str) -> Result<Response>;
}

pub struct CurlTransport {
    pub binary: String,
    pub timeout_secs: u64,
}

impl Default for CurlTransport {
    fn default() -> Self {
        CurlTransport { binary: std::env::var("THRONG_ECONOMY_CURL").unwrap_or_else(|_| "curl".into()), timeout_secs: 30 }
    }
}

fn q(s: &str) -> Result<String> {
    if s.contains('\n') || s.contains('\r') {
        bail!("newline in a request field");
    }
    Ok(format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\"")))
}

impl CurlTransport {
    fn run(&self, cfg: String) -> Result<Response> {
        let mut child = Command::new(&self.binary)
            .args(["-sS", "-K", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .with_context(|| format!("run {} (install curl: opkg install curl)", self.binary))?;
        child.stdin.take().unwrap().write_all(cfg.as_bytes())?;
        let out = child.wait_with_output()?;
        let mut body = out.stdout;
        let nl = body.iter().rposition(|&b| b == b'\n').ok_or_else(|| anyhow!("curl failed: {}", String::from_utf8_lossy(&out.stderr).trim()))?;
        let code: u16 = std::str::from_utf8(&body[nl + 1..]).ok().and_then(|s| s.trim().parse().ok()).ok_or_else(|| anyhow!("curl gave no status: {}", String::from_utf8_lossy(&out.stderr).trim()))?;
        body.truncate(nl);
        if code == 0 {
            bail!("request failed: {}", String::from_utf8_lossy(&out.stderr).trim());
        }
        Ok(Response { status: code, body })
    }

    fn base(&self, url: &str) -> Result<String> {
        Ok(format!("url = {}\nproto = \"=https\"\nmax-time = {}\nuser-agent = {}\nwrite-out = \"\\n%{{http_code}}\"\nmax-filesize = 20000000\n", q(url)?, self.timeout_secs, q(USER_AGENT)?))
    }
}

impl Transport for CurlTransport {
    fn get(&self, url: &str, headers: &[(String, Secret)], pin: Option<(String, IpAddr)>) -> Result<Response> {
        let mut cfg = self.base(url)?;
        cfg.push_str("header = \"Accept: application/json\"\n");
        for (k, v) in headers {
            cfg.push_str(&format!("header = {}\n", q(&format!("{k}: {}", v.expose()))?));
        }
        if let Some((host, ip)) = pin {
            let ip = match ip {
                IpAddr::V6(v6) => format!("[{v6}]"),
                IpAddr::V4(v4) => v4.to_string(),
            };
            cfg.push_str(&format!("resolve = {}\n", q(&format!("{host}:443:{ip}"))?));
        }
        self.run(cfg)
    }

    fn post_json(&self, url: &str, body: &str) -> Result<Response> {
        let mut cfg = self.base(url)?;
        cfg.push_str("header = \"Content-Type: application/json\"\n");
        cfg.push_str(&format!("data = {}\n", q(body)?));
        self.run(cfg)
    }
}

/// Is this address on the public internet? (SSRF guard)
pub fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(a) => {
            let o = a.octets();
            !(a.is_private()
                || a.is_loopback()
                || a.is_link_local()
                || a.is_broadcast()
                || a.is_documentation()
                || a.is_unspecified()
                || a.is_multicast()
                || o[0] == 0
                || (o[0] == 100 && (o[1] & 0xc0) == 64)
                || (o[0] == 192 && o[1] == 0 && o[2] == 0)
                || (o[0] == 198 && (o[1] & 0xfe) == 18)
                || o[0] >= 240)
        }
        IpAddr::V6(a) => {
            let s = a.segments();
            if let Some(v4) = a.to_ipv4_mapped() {
                return is_public(IpAddr::V4(v4));
            }
            !(a.is_loopback() || a.is_unspecified() || a.is_multicast() || (s[0] & 0xfe00) == 0xfc00 || (s[0] & 0xffc0) == 0xfe80 || s[0] == 0x2001 && s[1] == 0xdb8)
        }
    }
}

/// Split an https URL into (host, path-and-query). Anything else is refused.
pub fn https_host(url: &str) -> Result<(String, String)> {
    let rest = url.strip_prefix("https://").ok_or_else(|| anyhow!("only https URLs are allowed: {url}"))?;
    let (auth, path) = match rest.find(['/', '?', '#']) {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    if auth.contains('@') || auth.is_empty() {
        bail!("URL with credentials or no host: {url}");
    }
    let host = match auth.rsplit_once(':') {
        Some((h, p)) if !h.ends_with(']') || auth.starts_with('[') => {
            if p != "443" {
                bail!("only port 443 is allowed: {url}");
            }
            h
        }
        _ => auth,
    };
    let host = host.trim_start_matches('[').trim_end_matches(']').to_ascii_lowercase();
    if host.chars().any(|c| !(c.is_ascii_alphanumeric() || ".-:".contains(c))) {
        bail!("bad host in {url}");
    }
    Ok((host, path.to_string()))
}

/// robots.txt rules that apply to us: `User-agent: *` or `throng-economy`.
#[derive(Clone, Debug, Default)]
pub struct Robots {
    disallow: Vec<String>,
    allow: Vec<String>,
}

impl Robots {
    pub fn parse(text: &str) -> Robots {
        let mut r = Robots::default();
        let mut applies = false;
        let mut in_agents = false;
        for line in text.lines() {
            let line = line.split('#').next().unwrap_or("").trim();
            let Some((k, v)) = line.split_once(':') else { continue };
            let (k, v) = (k.trim().to_ascii_lowercase(), v.trim());
            match k.as_str() {
                "user-agent" => {
                    if !in_agents {
                        applies = false;
                    }
                    in_agents = true;
                    let v = v.to_ascii_lowercase();
                    if v == "*" || v.starts_with("throng-economy") {
                        applies = true;
                    }
                }
                "disallow" | "allow" => {
                    in_agents = false;
                    if applies && !v.is_empty() {
                        if k == "allow" {
                            r.allow.push(v.to_string())
                        } else {
                            r.disallow.push(v.to_string())
                        }
                    }
                }
                _ => in_agents = false,
            }
        }
        r
    }
    /// Longest match wins; ties go to allow.
    pub fn allowed(&self, path: &str) -> bool {
        let m = |rules: &Vec<String>| rules.iter().filter(|p| path.starts_with(p.trim_end_matches('*'))).map(|p| p.len()).max();
        match (m(&self.allow), m(&self.disallow)) {
            (_, None) => true,
            (None, Some(_)) => false,
            (Some(a), Some(d)) => a >= d,
        }
    }
}

pub struct Http {
    t: Box<dyn Transport>,
    /// Hosts that take credentials (connectors).
    pub api_hosts: HashSet<String>,
    /// Hosts whose published APIs we read without robots checks.
    pub min_interval: Duration,
    /// Skip DNS resolution in the SSRF guard (tests with a mock transport).
    pub skip_dns: bool,
    last: Mutex<HashMap<String, Instant>>,
    robots: Mutex<HashMap<String, Robots>>,
    calls: Mutex<u64>,
}

impl Http {
    pub fn new(t: Box<dyn Transport>, api_hosts: &[&str]) -> Http {
        Http {
            t,
            api_hosts: api_hosts.iter().map(|s| s.to_string()).collect(),
            min_interval: Duration::from_millis(1100),
            skip_dns: false,
            last: Mutex::new(HashMap::new()),
            robots: Mutex::new(HashMap::new()),
            calls: Mutex::new(0),
        }
    }

    pub fn calls(&self) -> u64 {
        *self.calls.lock().unwrap()
    }

    fn pace(&self, host: &str) {
        let wait = {
            let last = self.last.lock().unwrap();
            last.get(host).map(|t| self.min_interval.saturating_sub(t.elapsed())).unwrap_or_default()
        };
        if !wait.is_zero() {
            std::thread::sleep(wait);
        }
        self.last.lock().unwrap().insert(host.to_string(), Instant::now());
        *self.calls.lock().unwrap() += 1;
    }

    fn with_retry(&self, host: &str, f: impl Fn() -> Result<Response>) -> Result<Response> {
        let mut delay = 2;
        for attempt in 0..4 {
            self.pace(host);
            let r = f()?;
            if (r.status == 429 || r.status >= 500) && attempt < 3 {
                std::thread::sleep(Duration::from_secs(delay));
                delay *= 2;
                continue;
            }
            return Ok(r);
        }
        unreachable!()
    }

    /// GET a JSON API on an allowlisted host, optionally with credentials.
    pub fn get_api(&self, url: &str, headers: &[(String, Secret)]) -> Result<Value> {
        let (host, _) = https_host(url)?;
        if !self.api_hosts.contains(&host) {
            bail!("host {host} is not an allowlisted API host");
        }
        let r = self.with_retry(&host, || self.t.get(url, headers, None))?;
        if !(200..300).contains(&r.status) {
            bail!("GET {} -> HTTP {}: {}", redact_query(url), r.status, String::from_utf8_lossy(&r.body).chars().take(200).collect::<String>());
        }
        serde_json::from_slice(&r.body).with_context(|| format!("GET {} returned non-JSON", redact_query(url)))
    }

    /// Resolve `host` and refuse private, loopback, link-local and reserved
    /// addresses. Returns the address the request is pinned to.
    pub fn guard(&self, host: &str) -> Result<Option<IpAddr>> {
        if let Ok(ip) = host.parse::<IpAddr>() {
            if !is_public(ip) {
                bail!("SSRF guard: {host} is not a public address");
            }
            return Ok(Some(ip));
        }
        if host == "localhost" || host.ends_with(".local") || host.ends_with(".lan") || host.ends_with(".internal") || !host.contains('.') {
            bail!("SSRF guard: {host} is not a public host name");
        }
        if self.skip_dns {
            return Ok(None);
        }
        let addrs: Vec<IpAddr> = (host, 443).to_socket_addrs().with_context(|| format!("resolve {host}"))?.map(|a| a.ip()).collect();
        if addrs.is_empty() || addrs.iter().any(|ip| !is_public(*ip)) {
            bail!("SSRF guard: {host} resolves to a non-public address");
        }
        Ok(Some(addrs[0]))
    }

    fn robots_for(&self, host: &str) -> Robots {
        if let Some(r) = self.robots.lock().unwrap().get(host) {
            return r.clone();
        }
        let url = format!("https://{host}/robots.txt");
        let r = match self.t.get(&url, &[], None) {
            Ok(r) if r.status == 200 => Robots::parse(&String::from_utf8_lossy(&r.body)),
            // 4xx: no robots file, everything allowed. 5xx/error: be safe.
            Ok(r) if (400..500).contains(&r.status) => Robots::default(),
            _ => Robots { disallow: vec!["/".into()], allow: vec![] },
        };
        self.robots.lock().unwrap().insert(host.to_string(), r.clone());
        r
    }

    /// GET a public URL without credentials: SSRF guard, robots.txt, rate
    /// limit. Any status is returned (402 is an answer, not an error).
    pub fn get_public(&self, url: &str) -> Result<Response> {
        let (host, path) = https_host(url)?;
        let pin = self.guard(&host)?;
        if !self.robots_for(&host).allowed(&path) {
            bail!("robots.txt of {host} disallows {path}");
        }
        self.with_retry(&host, || self.t.get(url, &[], pin.map(|ip| (host.clone(), ip))))
    }

    /// A read-only JSON-RPC call.
    pub fn rpc(&self, url: &str, method: &str, params: Value) -> Result<Value> {
        if !READ_RPC.contains(&method) {
            bail!("JSON-RPC method {method} is not a read method");
        }
        let (host, _) = https_host(url)?;
        if !self.api_hosts.contains(&host) {
            bail!("RPC host {host} is not allowlisted");
        }
        let body = serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}).to_string();
        let r = self.with_retry(&host, || self.t.post_json(url, &body))?;
        if !(200..300).contains(&r.status) {
            bail!("RPC {method} -> HTTP {}: {}", r.status, String::from_utf8_lossy(&r.body).chars().take(200).collect::<String>());
        }
        let v: Value = serde_json::from_slice(&r.body).context("RPC returned non-JSON")?;
        if let Some(e) = v.get("error") {
            bail!("RPC {method} error: {e}");
        }
        v.get("result").cloned().ok_or_else(|| anyhow!("RPC {method}: no result"))
    }
}

/// Drop the query string (it may carry ids) when a URL goes into an error.
pub fn redact_query(url: &str) -> &str {
    url.split('?').next().unwrap_or(url)
}

#[cfg(test)]
pub mod mock {
    use super::*;

    /// Answers by URL prefix; records every request.
    #[derive(Default)]
    pub struct Mock {
        pub routes: Vec<(String, u16, String)>,
        pub seen: Mutex<Vec<String>>,
    }

    impl Mock {
        pub fn route(mut self, prefix: &str, status: u16, body: &str) -> Mock {
            self.routes.push((prefix.into(), status, body.into()));
            self
        }
        fn answer(&self, key: &str) -> Result<Response> {
            self.seen.lock().unwrap().push(key.to_string());
            for (p, s, b) in &self.routes {
                if key.starts_with(p.as_str()) {
                    return Ok(Response { status: *s, body: b.clone().into_bytes() });
                }
            }
            Ok(Response { status: 404, body: b"{}".to_vec() })
        }
    }

    impl Transport for Mock {
        fn get(&self, url: &str, _h: &[(String, Secret)], _p: Option<(String, IpAddr)>) -> Result<Response> {
            self.answer(url)
        }
        fn post_json(&self, url: &str, body: &str) -> Result<Response> {
            let m: Value = serde_json::from_str(body)?;
            self.answer(&format!("{url}#{}", m["method"].as_str().unwrap_or("")))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::mock::Mock;
    use super::*;

    #[test]
    fn ssrf_guard_refuses_private_targets() {
        let h = Http::new(Box::new(Mock::default()), &[]);
        for host in ["127.0.0.1", "10.0.0.5", "192.168.1.1", "169.254.169.254", "100.64.0.1", "localhost", "router.lan", "printer", "::1", "fd00::1", "0.0.0.0"] {
            assert!(h.guard(host).is_err(), "{host} passed");
        }
        assert!(h.guard("1.1.1.1").is_ok());
        assert!(https_host("http://example.com/").is_err());
        assert!(https_host("https://user:pw@example.com/").is_err());
        assert!(https_host("https://example.com:8080/").is_err());
        assert!(https_host("file:///etc/passwd").is_err());
        assert_eq!(https_host("https://Example.com/a?b").unwrap(), ("example.com".into(), "/a?b".into()));
    }

    #[test]
    fn robots_rules() {
        let r = Robots::parse("User-agent: googlebot\nDisallow: /\n\nUser-agent: *\nDisallow: /private\nAllow: /private/ok\n");
        assert!(r.allowed("/public"));
        assert!(!r.allowed("/private/x"));
        assert!(r.allowed("/private/ok/1"));
        let all = Robots::parse("User-agent: *\nDisallow: /\n");
        assert!(!all.allowed("/anything"));
    }

    #[test]
    fn public_get_respects_robots_and_rpc_is_read_only() {
        let m = Mock::default().route("https://shop.example.com/robots.txt", 200, "User-agent: *\nDisallow: /cart\n").route("https://shop.example.com/", 402, "{}");
        let mut h = Http::new(Box::new(m), &["rpc.example.com", "api.example.com"]);
        h.skip_dns = true;
        h.min_interval = Duration::ZERO;
        assert_eq!(h.get_public("https://shop.example.com/api").unwrap().status, 402);
        assert!(h.get_public("https://shop.example.com/cart/1").unwrap_err().to_string().contains("robots"));
        for m in ["eth_sendRawTransaction", "eth_sendTransaction", "eth_sign", "personal_sign"] {
            assert!(h.rpc("https://rpc.example.com/", m, serde_json::json!([])).is_err());
        }
        assert!(h.get_api("https://evil.example.org/x", &[]).unwrap_err().to_string().contains("allowlisted"));
    }

    #[test]
    fn secrets_do_not_print() {
        let s = Secret::new("sk_live_abc");
        assert_eq!(format!("{s:?}"), "Secret(***)");
        assert!(q("a\nb").is_err());
    }
}
