//! A tiny plain-HTTP client for local hubs (Home Assistant, ESPHome) on the
//! node's own network. One request per connection, size-capped.

use std::io::{self, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;
use throng_swarmnet::minihttp;

pub struct Reply {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub content_type: String,
    pub body: Vec<u8>,
}

impl Reply {
    pub fn json(&self) -> io::Result<serde_json::Value> {
        serde_json::from_slice(&self.body).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))
    }
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

/// Split `http://host:port/path` into (host:port, path).
pub fn split_url(url: &str) -> io::Result<(String, String, String)> {
    let rest = url.strip_prefix("http://").ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, format!("{url}: only http:// local hubs are supported")))?;
    let (hostport, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let host = hostport.split(':').next().unwrap_or(hostport).to_string();
    let hp = if hostport.contains(':') { hostport.to_string() } else { format!("{hostport}:80") };
    Ok((hp, host, path.to_string()))
}

pub fn request(method: &str, url: &str, headers: &[(&str, &str)], body: Option<&[u8]>, timeout: Duration) -> io::Result<Reply> {
    let (hp, host, path) = split_url(url)?;
    let addr = hp.to_socket_addrs()?.next().ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, hp.clone()))?;
    let mut s = TcpStream::connect_timeout(&addr, timeout)?;
    s.set_read_timeout(Some(timeout))?;
    s.set_write_timeout(Some(timeout))?;
    let mut head = format!("{method} {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\nUser-Agent: throng-powerline\r\n");
    for (k, v) in headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    let body = body.unwrap_or(&[]);
    if method != "GET" || !body.is_empty() {
        head.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    head.push_str("\r\n");
    s.write_all(head.as_bytes())?;
    s.write_all(body)?;
    let r = minihttp::read_response(s, 8 << 20)?;
    let ct = r.header("content-type").unwrap_or("").to_string();
    Ok(Reply { status: r.status, headers: r.headers, content_type: ct, body: r.body })
}

#[cfg(test)]
mod tests {
    #[test]
    fn urls() {
        let (hp, host, path) = super::split_url("http://homeassistant.local:8123/api/mcp").unwrap();
        assert_eq!((hp.as_str(), host.as_str(), path.as_str()), ("homeassistant.local:8123", "homeassistant.local", "/api/mcp"));
        assert_eq!(super::split_url("http://10.0.0.5").unwrap().0, "10.0.0.5:80");
        assert!(super::split_url("https://x").is_err());
    }
}
