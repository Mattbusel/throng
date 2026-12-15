//! The throng swarm network.
//!
//! A coordinator (`throng-router`, usually on an OpenWrt router) and its
//! members (workers on PCs, servers and SBCs, and peer coordinators that lend
//! capacity) talk over TCP links encrypted and mutually authenticated with the
//! Noise XX handshake (`Noise_XX_25519_ChaChaPoly_BLAKE2s`). Every node has
//! its own key pair: an X25519 key for Noise and an Ed25519 key for
//! signatures. A node joins with a single-use invite code and gets an
//! enrollment record signed by the coordinator; tasks are signed by the
//! coordinator and results by the worker that produced them, so a result
//! forwarded across coordinators stays attributable.
//!
//! Members always dial out, so a worker or a peer coordinator behind NAT
//! needs no inbound port. A coordinator that is not reachable at all can be
//! reached through a relay: any reachable coordinator splices the TCP stream,
//! and the Noise session stays end to end.
//!
//! Everything here is pure Rust with no 64-bit atomics, so it builds for
//! 32-bit MIPS routers as well as ARM.

pub mod caps;
pub mod code;
pub mod identity;
pub mod mdns;
pub mod minihttp;
pub mod proto;
pub mod secure;
pub mod signed;
pub mod ssrf;

pub use identity::Identity;
pub use secure::{Link, LinkReader, LinkWriter};

/// Default TCP port of a coordinator's swarm listener.
pub const DEFAULT_PORT: u16 = 7787;
/// Protocol version carried in the Noise prologue and the preamble.
pub const PROTOCOL: &str = "THRONG/1";

/// Milliseconds since the Unix epoch.
pub fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// Seconds since the Unix epoch.
pub fn now_s() -> u64 {
    now_ms() / 1000
}

/// `n` random bytes from the OS.
pub fn random_bytes<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    getrandom::getrandom(&mut b).expect("OS random source");
    b
}

/// A random id, hex encoded (16 bytes).
pub fn random_id() -> String {
    hex(&random_bytes::<16>())
}

pub fn hex(b: &[u8]) -> String {
    let mut s = String::with_capacity(b.len() * 2);
    for x in b {
        s.push_str(&format!("{x:02x}"));
    }
    s
}

pub fn unhex(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
}

pub fn b64(b: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD_NO_PAD.encode(b)
}

pub fn unb64(s: &str) -> Option<Vec<u8>> {
    use base64::Engine;
    let s = s.trim().trim_end_matches('=');
    base64::engine::general_purpose::STANDARD_NO_PAD.decode(s).ok()
}

/// 32 bytes from base64, or None.
pub fn key32(s: &str) -> Option<[u8; 32]> {
    unb64(s)?.try_into().ok()
}

/// blake3 of bytes, hex.
pub fn hash_hex(b: &[u8]) -> String {
    blake3::hash(b).to_hex().to_string()
}

/// Constant-time equality for secrets.
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut d = 0u8;
    for (x, y) in a.iter().zip(b) {
        d |= x ^ y;
    }
    d == 0
}

/// Write a file readable by its owner only (0600 on Unix), atomically.
pub fn write_private(path: &std::path::Path, data: &[u8]) -> std::io::Result<()> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    {
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            o.mode(0o600);
        }
        use std::io::Write;
        let mut f = o.open(&tmp)?;
        f.write_all(data)?;
        f.sync_all().ok();
    }
    std::fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn hex_and_b64_roundtrip() {
        let b = random_bytes::<32>();
        assert_eq!(unhex(&hex(&b)).unwrap(), b.to_vec());
        assert_eq!(key32(&b64(&b)).unwrap(), b);
        assert!(ct_eq(b"abc", b"abc"));
        assert!(!ct_eq(b"abc", b"abd"));
    }
}
