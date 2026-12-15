//! Encrypted, mutually authenticated links: a one-line cleartext preamble,
//! then the Noise XX handshake, then length-framed encrypted messages.
//!
//! Noise transport nonces are implicit and strictly sequential per
//! direction, so a replayed, reordered or altered frame fails to decrypt and
//! the link is dropped. A recorded session cannot be replayed on a new
//! connection either: each handshake mixes in fresh ephemeral keys.

use crate::identity::{Identity, NOISE_PARAMS};
use serde::de::DeserializeOwned;
use serde::Serialize;
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const PROLOGUE: &[u8] = b"throng-swarmnet/1";
/// Plaintext bytes per Noise frame (a frame is at most 65535 bytes).
const CHUNK: usize = 60_000;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);

/// What a connection is for, sent in clear before the handshake.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Preamble {
    /// A link to the node that accepted the TCP connection.
    Direct,
    /// Ask a relay to splice this connection to the coordinator with this Noise key.
    Relay([u8; 32]),
    /// A relayed coordinator answering relay session `id`.
    Accept(String),
}

pub fn write_preamble(s: &mut TcpStream, p: &Preamble) -> io::Result<()> {
    let line = match p {
        Preamble::Direct => format!("{} direct\n", crate::PROTOCOL),
        Preamble::Relay(k) => format!("{} relay {}\n", crate::PROTOCOL, crate::hex(k)),
        Preamble::Accept(id) => format!("{} accept {}\n", crate::PROTOCOL, id),
    };
    s.write_all(line.as_bytes())
}

pub fn read_preamble(s: &mut TcpStream) -> io::Result<Preamble> {
    s.set_read_timeout(Some(HANDSHAKE_TIMEOUT))?;
    let mut line = Vec::with_capacity(96);
    let mut b = [0u8; 1];
    loop {
        s.read_exact(&mut b)?;
        if b[0] == b'\n' {
            break;
        }
        if line.len() >= 160 {
            return Err(bad("preamble too long"));
        }
        line.push(b[0]);
    }
    let line = String::from_utf8(line).map_err(|_| bad("preamble not utf-8"))?;
    let mut it = line.split_whitespace();
    if it.next() != Some(crate::PROTOCOL) {
        return Err(bad("unknown protocol"));
    }
    match (it.next(), it.next()) {
        (Some("direct"), None) => Ok(Preamble::Direct),
        (Some("relay"), Some(k)) => crate::unhex(k).and_then(|v| v.try_into().ok()).map(Preamble::Relay).ok_or_else(|| bad("bad relay key")),
        (Some("accept"), Some(id)) if id.len() <= 64 && id.chars().all(|c| c.is_ascii_hexdigit()) => Ok(Preamble::Accept(id.to_string())),
        _ => Err(bad("bad preamble")),
    }
}

fn bad(m: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, m.to_string())
}

fn noise_err(e: snow::Error) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("noise: {e}"))
}

fn write_frame(s: &mut TcpStream, b: &[u8]) -> io::Result<()> {
    let mut v = Vec::with_capacity(2 + b.len());
    v.extend_from_slice(&(b.len() as u16).to_be_bytes());
    v.extend_from_slice(b);
    s.write_all(&v)
}

fn read_frame(s: &mut TcpStream, buf: &mut Vec<u8>) -> io::Result<()> {
    let mut l = [0u8; 2];
    s.read_exact(&mut l)?;
    let n = u16::from_be_bytes(l) as usize;
    buf.resize(n, 0);
    s.read_exact(buf)
}

/// An established link: who is on the other end, and the two halves.
pub struct Link {
    pub remote: [u8; 32],
    pub reader: LinkReader,
    pub writer: LinkWriter,
}

struct WState {
    s: TcpStream,
    nonce: u64,
}

/// The sending half. Cheap to clone; sends are serialized.
#[derive(Clone)]
pub struct LinkWriter {
    w: Arc<Mutex<WState>>,
    t: Arc<snow::StatelessTransportState>,
}

/// The receiving half; owned by one reader thread.
pub struct LinkReader {
    s: TcpStream,
    nonce: u64,
    t: Arc<snow::StatelessTransportState>,
    /// Largest message accepted, in bytes.
    pub max_message: usize,
}

/// Run the handshake as the dialing side. With `expect`, the remote's Noise
/// key must match it (a pinned coordinator).
pub fn connect(mut s: TcpStream, id: &Identity, expect: Option<[u8; 32]>) -> io::Result<Link> {
    s.set_read_timeout(Some(HANDSHAKE_TIMEOUT))?;
    s.set_nodelay(true).ok();
    let mut hs = snow::Builder::new(NOISE_PARAMS.parse().map_err(noise_err)?).local_private_key(id.noise_priv()).prologue(PROLOGUE).build_initiator().map_err(noise_err)?;
    let mut out = vec![0u8; 65535];
    let mut inb = Vec::new();
    let n = hs.write_message(&[], &mut out).map_err(noise_err)?;
    write_frame(&mut s, &out[..n])?;
    read_frame(&mut s, &mut inb)?;
    let mut scratch = vec![0u8; 65535];
    hs.read_message(&inb, &mut scratch).map_err(noise_err)?;
    let remote: [u8; 32] = hs.get_remote_static().ok_or_else(|| bad("no remote key"))?.try_into().map_err(|_| bad("remote key size"))?;
    if let Some(e) = expect {
        if !crate::ct_eq(&e, &remote) {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "remote key does not match the pinned coordinator key"));
        }
    }
    let n = hs.write_message(&[], &mut out).map_err(noise_err)?;
    write_frame(&mut s, &out[..n])?;
    finish(s, hs, remote)
}

/// Run the handshake as the accepting side.
pub fn accept(mut s: TcpStream, id: &Identity) -> io::Result<Link> {
    s.set_read_timeout(Some(HANDSHAKE_TIMEOUT))?;
    s.set_nodelay(true).ok();
    let mut hs = snow::Builder::new(NOISE_PARAMS.parse().map_err(noise_err)?).local_private_key(id.noise_priv()).prologue(PROLOGUE).build_responder().map_err(noise_err)?;
    let mut out = vec![0u8; 65535];
    let mut inb = Vec::new();
    let mut scratch = vec![0u8; 65535];
    read_frame(&mut s, &mut inb)?;
    hs.read_message(&inb, &mut scratch).map_err(noise_err)?;
    let n = hs.write_message(&[], &mut out).map_err(noise_err)?;
    write_frame(&mut s, &out[..n])?;
    read_frame(&mut s, &mut inb)?;
    hs.read_message(&inb, &mut scratch).map_err(noise_err)?;
    let remote: [u8; 32] = hs.get_remote_static().ok_or_else(|| bad("no remote key"))?.try_into().map_err(|_| bad("remote key size"))?;
    finish(s, hs, remote)
}

fn finish(s: TcpStream, hs: snow::HandshakeState, remote: [u8; 32]) -> io::Result<Link> {
    s.set_read_timeout(None)?;
    let t = Arc::new(hs.into_stateless_transport_mode().map_err(noise_err)?);
    let r = s.try_clone()?;
    Ok(Link { remote, reader: LinkReader { s: r, nonce: 0, t: t.clone(), max_message: 32 << 20 }, writer: LinkWriter { w: Arc::new(Mutex::new(WState { s, nonce: 0 })), t } })
}

impl LinkWriter {
    pub fn send_bytes(&self, data: &[u8]) -> io::Result<()> {
        let mut g = self.w.lock().map_err(|_| bad("writer poisoned"))?;
        let mut out = vec![0u8; CHUNK + 64];
        let mut pt = Vec::with_capacity(CHUNK + 1);
        let mut chunks = data.chunks(CHUNK).peekable();
        if data.is_empty() {
            pt.clear();
            pt.push(1);
            let n = self.t.write_message(g.nonce, &pt, &mut out).map_err(noise_err)?;
            g.nonce += 1;
            return write_frame(&mut g.s, &out[..n]);
        }
        while let Some(c) = chunks.next() {
            pt.clear();
            pt.push(if chunks.peek().is_none() { 1 } else { 0 });
            pt.extend_from_slice(c);
            let n = self.t.write_message(g.nonce, &pt, &mut out).map_err(noise_err)?;
            g.nonce += 1;
            let st = &mut g.s;
            write_frame(st, &out[..n])?;
        }
        Ok(())
    }

    pub fn send<T: Serialize>(&self, m: &T) -> io::Result<()> {
        let b = serde_json::to_vec(m).map_err(|e| bad(&e.to_string()))?;
        self.send_bytes(&b)
    }

    /// Close both directions (wakes the reader thread).
    pub fn shutdown(&self) {
        if let Ok(g) = self.w.lock() {
            let _ = g.s.shutdown(std::net::Shutdown::Both);
        }
    }

    pub fn peer_addr(&self) -> Option<std::net::SocketAddr> {
        self.w.lock().ok().and_then(|g| g.s.peer_addr().ok())
    }
}

impl LinkReader {
    /// Set a read timeout (None blocks forever). Use it as a keepalive deadline.
    pub fn set_timeout(&self, d: Option<Duration>) -> io::Result<()> {
        self.s.set_read_timeout(d)
    }

    pub fn recv_bytes(&mut self) -> io::Result<Vec<u8>> {
        let mut frame = Vec::new();
        let mut pt = vec![0u8; 65535];
        let mut msg = Vec::new();
        loop {
            read_frame(&mut self.s, &mut frame)?;
            let n = self.t.read_message(self.nonce, &frame, &mut pt).map_err(noise_err)?;
            self.nonce += 1;
            if n == 0 {
                return Err(bad("empty frame"));
            }
            msg.extend_from_slice(&pt[1..n]);
            if msg.len() > self.max_message {
                return Err(bad("message too large"));
            }
            if pt[0] == 1 {
                return Ok(msg);
            }
        }
    }

    pub fn recv<T: DeserializeOwned>(&mut self) -> io::Result<T> {
        let b = self.recv_bytes()?;
        serde_json::from_slice(&b).map_err(|e| bad(&format!("bad message: {e}")))
    }
}

/// Dial `addr` (host:port), send the preamble and run the handshake.
pub fn dial(addr: &str, pre: &Preamble, id: &Identity, expect: Option<[u8; 32]>, timeout: Duration) -> io::Result<Link> {
    use std::net::ToSocketAddrs;
    let mut last = io::Error::new(io::ErrorKind::NotFound, format!("{addr}: no address"));
    for a in addr.to_socket_addrs()? {
        match TcpStream::connect_timeout(&a, timeout) {
            Ok(mut s) => {
                write_preamble(&mut s, pre)?;
                return connect(s, id, expect);
            }
            Err(e) => last = e,
        }
    }
    Err(last)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    fn pair() -> (Link, Link, Identity, Identity) {
        let a = Identity::generate();
        let b = Identity::generate();
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap().to_string();
        let bpub = b.noise_pub();
        let th = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            assert_eq!(read_preamble(&mut s).unwrap(), Preamble::Direct);
            (accept(s, &b).unwrap(), b)
        });
        let la = dial(&addr, &Preamble::Direct, &a, Some(bpub), Duration::from_secs(5)).unwrap();
        let (lb, b) = th.join().unwrap();
        (la, lb, a, b)
    }

    #[test]
    fn handshake_and_large_messages() {
        let (la, mut lb, a, b) = pair();
        assert_eq!(la.remote, b.noise_pub());
        assert_eq!(lb.remote, a.noise_pub());
        let big: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
        let b2 = big.clone();
        let w = la.writer.clone();
        // Send from another thread: 300 kB is more than the socket buffers hold.
        let t = std::thread::spawn(move || {
            w.send_bytes(&b2).unwrap();
            w.send_bytes(b"").unwrap();
            w.send(&serde_json::json!({"x": 1})).unwrap();
        });
        assert_eq!(lb.reader.recv_bytes().unwrap(), big);
        assert_eq!(lb.reader.recv_bytes().unwrap(), b"");
        let v: serde_json::Value = lb.reader.recv().unwrap();
        assert_eq!(v["x"], 1);
        t.join().unwrap();
    }

    #[test]
    fn pinned_key_mismatch_is_refused() {
        let a = Identity::generate();
        let b = Identity::generate();
        let wrong = Identity::generate().noise_pub();
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap().to_string();
        std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let _ = read_preamble(&mut s);
            let _ = accept(s, &b);
        });
        let e = dial(&addr, &Preamble::Direct, &a, Some(wrong), Duration::from_secs(5)).err().unwrap();
        assert_eq!(e.kind(), io::ErrorKind::PermissionDenied);
    }

    #[test]
    fn replayed_session_bytes_fail_on_a_new_connection() {
        // Record what a client sends on one connection, then replay the same
        // bytes on a fresh connection: the responder's new ephemeral key makes
        // the replayed handshake and transport frames undecryptable.
        let a = Identity::generate();
        let b = Arc::new(Identity::generate());
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        // A recording proxy in front of the responder.
        let rec = Arc::new(Mutex::new(Vec::<u8>::new()));
        let pl = TcpListener::bind("127.0.0.1:0").unwrap();
        let paddr = pl.local_addr().unwrap().to_string();
        let rec2 = rec.clone();
        std::thread::spawn(move || {
            let (mut c, _) = pl.accept().unwrap();
            let mut up = TcpStream::connect(addr).unwrap();
            let mut up2 = up.try_clone().unwrap();
            let mut c2 = c.try_clone().unwrap();
            std::thread::spawn(move || {
                let _ = io::copy(&mut up2, &mut c2);
            });
            let mut buf = [0u8; 4096];
            loop {
                let n = match c.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => n,
                };
                rec2.lock().unwrap().extend_from_slice(&buf[..n]);
                if up.write_all(&buf[..n]).is_err() {
                    break;
                }
            }
        });
        let b2 = b.clone();
        let th = std::thread::spawn(move || {
            let mut results = Vec::new();
            for _ in 0..2 {
                let (mut s, _) = l.accept().unwrap();
                let _ = read_preamble(&mut s);
                match accept(s, &b2) {
                    Ok(mut lk) => results.push(lk.reader.recv_bytes().is_ok()),
                    Err(_) => results.push(false),
                }
            }
            results
        });
        let la = dial(&paddr, &Preamble::Direct, &a, Some(b.noise_pub()), Duration::from_secs(5)).unwrap();
        la.writer.send_bytes(b"submit job 1").unwrap();
        std::thread::sleep(Duration::from_millis(300));
        la.writer.shutdown();
        std::thread::sleep(Duration::from_millis(200));
        let recorded = rec.lock().unwrap().clone();
        assert!(recorded.len() > 100);
        let mut s = TcpStream::connect(addr).unwrap();
        s.write_all(&recorded).unwrap();
        let _ = s.shutdown(std::net::Shutdown::Write);
        let r = th.join().unwrap();
        assert_eq!(r, vec![true, false], "original accepted, replay rejected");
    }
}
