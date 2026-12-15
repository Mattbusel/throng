//! SSRF guard for outbound fetches made on behalf of agents.
//!
//! A coordinator on a router sits next to the router's own admin interfaces
//! (LuCI, ubus over HTTP, SSH) and the LAN. An agent-driven fetch must never
//! reach them unless the owner allowed it: every resolved address is checked
//! (loopback, private, link-local, CGNAT, multicast, the router's own
//! addresses), and the connection goes to the address that was checked, so a
//! DNS answer that changes between check and connect (rebinding) cannot slip
//! through.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs};

#[derive(Clone, Debug, Default)]
pub struct Policy {
    /// Allow private, loopback and link-local destinations (off by default).
    pub allow_private: bool,
    /// Hosts (exact, or ".suffix") allowed even when they resolve to a
    /// blocked address, e.g. a LAN git server.
    pub allow_hosts: Vec<String>,
    /// Hosts always refused.
    pub deny_hosts: Vec<String>,
}

fn host_match(host: &str, pat: &str) -> bool {
    let h = host.trim_end_matches('.').to_ascii_lowercase();
    let p = pat.trim().to_ascii_lowercase();
    if let Some(suf) = p.strip_prefix('.') {
        h == suf || h.ends_with(&format!(".{suf}"))
    } else {
        h == p
    }
}

pub fn blocked_v4(ip: Ipv4Addr) -> Option<&'static str> {
    let o = ip.octets();
    if ip.is_loopback() {
        Some("loopback")
    } else if ip.is_private() {
        Some("private network")
    } else if ip.is_link_local() {
        Some("link-local")
    } else if o[0] == 100 && (o[1] & 0xc0) == 64 {
        Some("carrier-grade NAT")
    } else if ip.is_unspecified() || o[0] == 0 {
        Some("unspecified")
    } else if ip.is_multicast() || ip.is_broadcast() || o[0] >= 240 {
        Some("multicast/reserved")
    } else {
        None
    }
}

pub fn blocked_v6(ip: Ipv6Addr) -> Option<&'static str> {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return blocked_v4(v4);
    }
    let s = ip.segments();
    if ip.is_loopback() {
        Some("loopback")
    } else if ip.is_unspecified() {
        Some("unspecified")
    } else if ip.is_multicast() {
        Some("multicast")
    } else if (s[0] & 0xfe00) == 0xfc00 {
        Some("unique local")
    } else if (s[0] & 0xffc0) == 0xfe80 {
        Some("link-local")
    } else if s[0] == 0x64 && s[1] == 0xff9b {
        // NAT64 can point at anything, including private v4.
        Some("NAT64")
    } else {
        None
    }
}

/// The addresses this machine owns (Linux: /proc/net/fib_trie local /32s
/// and /proc/net/if_inet6). A WAN address of the router reaches LuCI too.
pub fn local_addrs() -> Vec<IpAddr> {
    let mut out = Vec::new();
    if let Ok(s) = std::fs::read_to_string("/proc/net/fib_trie") {
        let mut last: Option<Ipv4Addr> = None;
        for l in s.lines() {
            let t = l.trim_start_matches(|c: char| c == ' ' || c == '|' || c == '+' || c == '-' || c == '`');
            if let Ok(ip) = t.trim().parse::<Ipv4Addr>() {
                last = Some(ip);
            } else if l.contains("/32 host LOCAL") {
                if let Some(ip) = last {
                    if !out.contains(&IpAddr::V4(ip)) {
                        out.push(IpAddr::V4(ip));
                    }
                }
            }
        }
    }
    if let Ok(s) = std::fs::read_to_string("/proc/net/if_inet6") {
        for l in s.lines() {
            if let Some(h) = l.split_whitespace().next() {
                if h.len() == 32 {
                    let mut seg = [0u16; 8];
                    for (i, sg) in seg.iter_mut().enumerate() {
                        *sg = u16::from_str_radix(&h[i * 4..i * 4 + 4], 16).unwrap_or(0);
                    }
                    out.push(IpAddr::V6(Ipv6Addr::from(seg)));
                }
            }
        }
    }
    out
}

impl Policy {
    /// Why `ip` is refused, or None.
    pub fn refuse_ip(&self, ip: IpAddr, locals: &[IpAddr]) -> Option<String> {
        if locals.contains(&ip) {
            return Some(format!("{ip} is this router's own address"));
        }
        if self.allow_private {
            return None;
        }
        match ip {
            IpAddr::V4(v) => blocked_v4(v),
            IpAddr::V6(v) => blocked_v6(v),
        }
        .map(|why| format!("{ip} is {why}"))
    }

    /// Resolve `host:port` and return the addresses a fetch may connect to,
    /// or why it is refused.
    pub fn resolve(&self, host: &str, port: u16) -> Result<Vec<SocketAddr>, String> {
        let h = host.trim_start_matches('[').trim_end_matches(']');
        if self.deny_hosts.iter().any(|p| host_match(h, p)) {
            return Err(format!("{h} is on the deny list"));
        }
        let allowed = self.allow_hosts.iter().any(|p| host_match(h, p));
        let addrs: Vec<SocketAddr> = (h, port).to_socket_addrs().map_err(|e| format!("resolve {h}: {e}"))?.collect();
        if addrs.is_empty() {
            return Err(format!("{h}: no address"));
        }
        if allowed {
            return Ok(addrs);
        }
        let locals = local_addrs();
        for a in &addrs {
            if let Some(why) = self.refuse_ip(a.ip(), &locals) {
                return Err(format!("blocked: {h} resolves to {why}"));
            }
        }
        Ok(addrs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn blocks_router_and_lan() {
        let p = Policy::default();
        for h in ["192.168.1.1", "127.0.0.1", "10.0.0.8", "169.254.169.254", "100.64.1.1", "0.0.0.0", "::1", "fe80::1", "fd00::1", "::ffff:192.168.1.1", "localhost"] {
            assert!(p.resolve(h, 80).is_err(), "{h} should be blocked");
        }
        assert!(p.refuse_ip("93.184.216.34".parse().unwrap(), &[]).is_none());
        assert!(p.refuse_ip("2606:4700::1".parse().unwrap(), &[]).is_none());
        // The router's own public address is refused too.
        let me: IpAddr = "203.0.113.1".parse().unwrap();
        assert!(p.refuse_ip(me, &[me]).is_some());
        // Explicit allow wins for a named LAN host.
        let q = Policy { allow_hosts: vec!["localhost".into()], ..Default::default() };
        assert!(q.resolve("localhost", 80).is_ok());
        let d = Policy { deny_hosts: vec![".example.com".into()], allow_private: true, ..Default::default() };
        assert!(d.resolve("a.example.com", 80).is_err());
    }
}
