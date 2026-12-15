//! Just enough HTTP/1.1 for a status API, a loopback model shim and a
//! client over TLS: one request per connection, Content-Length or chunked
//! bodies, size caps everywhere.

use std::io::{self, BufRead, BufReader, Read, Write};

pub struct Request {
    pub method: String,
    pub path: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Request {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
    /// The bearer token of an `Authorization: Bearer` header.
    pub fn bearer(&self) -> Option<&str> {
        self.header("authorization").and_then(|v| v.strip_prefix("Bearer ").or_else(|| v.strip_prefix("bearer "))).map(str::trim)
    }
}

fn bad(m: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, m.to_string())
}

/// Read one request (headers at most 16 KiB, body at most `max_body`).
pub fn read_request<R: Read>(r: R, max_body: usize) -> io::Result<Request> {
    let mut r = BufReader::new(r);
    let mut line = String::new();
    let mut total = 0usize;
    r.read_line(&mut line)?;
    let mut it = line.split_whitespace();
    let method = it.next().ok_or_else(|| bad("empty request"))?.to_string();
    let path = it.next().ok_or_else(|| bad("no path"))?.to_string();
    let mut headers = Vec::new();
    loop {
        let mut h = String::new();
        let n = r.read_line(&mut h)?;
        total += n;
        if n == 0 || total > 16 * 1024 || headers.len() > 64 {
            return Err(bad("headers too large or truncated"));
        }
        let h = h.trim_end();
        if h.is_empty() {
            break;
        }
        if let Some((k, v)) = h.split_once(':') {
            headers.push((k.trim().to_string(), v.trim().to_string()));
        }
    }
    let mut req = Request { method, path, headers, body: Vec::new() };
    if req.header("transfer-encoding").map(|v| v.eq_ignore_ascii_case("chunked")).unwrap_or(false) {
        req.body = read_chunked(&mut r, max_body)?;
    } else if let Some(n) = req.header("content-length").and_then(|v| v.parse::<usize>().ok()) {
        if n > max_body {
            return Err(bad("body too large"));
        }
        let mut b = vec![0u8; n];
        r.read_exact(&mut b)?;
        req.body = b;
    }
    Ok(req)
}

fn read_chunked<R: BufRead>(r: &mut R, max: usize) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let mut l = String::new();
        r.read_line(&mut l)?;
        let n = usize::from_str_radix(l.trim().split(';').next().unwrap_or("").trim(), 16).map_err(|_| bad("bad chunk size"))?;
        if n == 0 {
            let mut t = String::new();
            let _ = r.read_line(&mut t);
            return Ok(out);
        }
        if out.len() + n > max {
            return Err(bad("body too large"));
        }
        let s = out.len();
        out.resize(s + n, 0);
        r.read_exact(&mut out[s..])?;
        let mut crlf = [0u8; 2];
        r.read_exact(&mut crlf)?;
    }
}

pub fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        400 => "Bad Request",
        401 => "Unauthorized",
        402 => "Payment Required",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        413 => "Payload Too Large",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        _ => "Status",
    }
}

pub fn write_response<W: Write>(w: &mut W, status: u16, content_type: &str, body: &[u8]) -> io::Result<()> {
    let head = format!(
        "HTTP/1.1 {status} {}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\n\r\n",
        reason(status),
        body.len()
    );
    w.write_all(head.as_bytes())?;
    w.write_all(body)?;
    w.flush()
}

pub struct Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Response {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
}

/// Read a whole response (the request asked for `Connection: close`).
pub fn read_response<R: Read>(r: R, max_body: usize) -> io::Result<Response> {
    let mut r = BufReader::new(r);
    let mut line = String::new();
    r.read_line(&mut line)?;
    let status = line.split_whitespace().nth(1).and_then(|s| s.parse().ok()).ok_or_else(|| bad("bad status line"))?;
    let mut headers = Vec::new();
    loop {
        let mut h = String::new();
        if r.read_line(&mut h)? == 0 {
            break;
        }
        let h = h.trim_end();
        if h.is_empty() {
            break;
        }
        if let Some((k, v)) = h.split_once(':') {
            headers.push((k.trim().to_string(), v.trim().to_string()));
        }
        if headers.len() > 128 {
            return Err(bad("too many headers"));
        }
    }
    let mut resp = Response { status, headers, body: Vec::new() };
    if resp.header("transfer-encoding").map(|v| v.to_ascii_lowercase().contains("chunked")).unwrap_or(false) {
        resp.body = read_chunked(&mut r, max_body)?;
    } else if let Some(n) = resp.header("content-length").and_then(|v| v.parse::<usize>().ok()) {
        if n > max_body {
            return Err(bad("response too large"));
        }
        let mut b = vec![0u8; n];
        r.read_exact(&mut b)?;
        resp.body = b;
    } else {
        let mut b = Vec::new();
        r.take(max_body as u64 + 1).read_to_end(&mut b)?;
        if b.len() > max_body {
            return Err(bad("response too large"));
        }
        resp.body = b;
    }
    Ok(resp)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parse_request_and_chunked_response() {
        let raw = b"POST /v1/messages HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer tok\r\nContent-Length: 5\r\n\r\nhello";
        let r = read_request(&raw[..], 100).unwrap();
        assert_eq!(r.method, "POST");
        assert_eq!(r.bearer(), Some("tok"));
        assert_eq!(r.body, b"hello");
        let raw = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n";
        let r = read_response(&raw[..], 100).unwrap();
        assert_eq!(r.status, 200);
        assert_eq!(r.body, b"hello world");
        assert!(read_request(&b"POST / HTTP/1.1\r\nContent-Length: 500\r\n\r\n"[..], 100).is_err());
    }
}
