//! Minimal mDNS / DNS-SD (RFC 6762/6763) for finding a coordinator on the
//! LAN: a responder that answers PTR queries for one service instance, and a
//! one-shot browser. The TXT record carries the coordinator's Noise key, so
//! a joining node can check it against its invite.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::time::{Duration, Instant};

pub const SERVICE: &str = "_throng._tcp.local";
const GROUP: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 251);
const PORT: u16 = 5353;
const T_A: u16 = 1;
const T_PTR: u16 = 12;
const T_TXT: u16 = 16;
const T_SRV: u16 = 33;
const T_ANY: u16 = 255;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    pub instance: String,
    pub host: String,
    pub addr: IpAddr,
    pub port: u16,
    pub txt: Vec<String>,
}

impl Found {
    pub fn txt_value(&self, key: &str) -> Option<&str> {
        self.txt.iter().find_map(|t| t.strip_prefix(key).and_then(|r| r.strip_prefix('=')))
    }
    pub fn socket(&self) -> String {
        SocketAddr::new(self.addr, self.port).to_string()
    }
}

fn put_name(out: &mut Vec<u8>, name: &str) {
    for l in name.trim_end_matches('.').split('.') {
        let l = &l.as_bytes()[..l.len().min(63)];
        out.push(l.len() as u8);
        out.extend_from_slice(l);
    }
    out.push(0);
}

fn put_rr(out: &mut Vec<u8>, name: &str, ty: u16, flush: bool, ttl: u32, rdata: &[u8]) {
    put_name(out, name);
    out.extend_from_slice(&ty.to_be_bytes());
    out.extend_from_slice(&(if flush { 0x8001u16 } else { 1 }).to_be_bytes());
    out.extend_from_slice(&ttl.to_be_bytes());
    out.extend_from_slice(&(rdata.len() as u16).to_be_bytes());
    out.extend_from_slice(rdata);
}

pub fn build_query(service: &str) -> Vec<u8> {
    let mut q = vec![0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0];
    put_name(&mut q, service);
    q.extend_from_slice(&T_PTR.to_be_bytes());
    q.extend_from_slice(&0x8001u16.to_be_bytes()); // IN, unicast response wanted
    q
}

pub struct Announce {
    pub service: String,
    pub instance: String,
    pub host: String,
    pub port: u16,
    pub txt: Vec<String>,
}

impl Announce {
    fn full_instance(&self) -> String {
        format!("{}.{}", self.instance, self.service)
    }
    pub fn build_response(&self, id: u16, ip: Ipv4Addr) -> Vec<u8> {
        let mut o = Vec::new();
        o.extend_from_slice(&id.to_be_bytes());
        o.extend_from_slice(&[0x84, 0x00, 0, 0, 0, 4, 0, 0, 0, 0]);
        let inst = self.full_instance();
        let host = format!("{}.local", self.host);
        let mut ptr = Vec::new();
        put_name(&mut ptr, &inst);
        put_rr(&mut o, &self.service, T_PTR, false, 4500, &ptr);
        let mut srv = vec![0, 0, 0, 0];
        srv.extend_from_slice(&self.port.to_be_bytes());
        put_name(&mut srv, &host);
        put_rr(&mut o, &inst, T_SRV, true, 120, &srv);
        let mut txt = Vec::new();
        for t in &self.txt {
            let b = &t.as_bytes()[..t.len().min(255)];
            txt.push(b.len() as u8);
            txt.extend_from_slice(b);
        }
        if txt.is_empty() {
            txt.push(0);
        }
        put_rr(&mut o, &inst, T_TXT, true, 4500, &txt);
        put_rr(&mut o, &host, T_A, true, 120, &ip.octets());
        o
    }
}

fn read_name(p: &[u8], mut i: usize) -> Option<(String, usize)> {
    let mut labels: Vec<String> = Vec::new();
    let mut end = None;
    for _ in 0..64 {
        let l = *p.get(i)? as usize;
        if l == 0 {
            if end.is_none() {
                end = Some(i + 1);
            }
            return Some((labels.join("."), end?));
        }
        if l & 0xc0 == 0xc0 {
            let off = ((l & 0x3f) << 8) | *p.get(i + 1)? as usize;
            if end.is_none() {
                end = Some(i + 2);
            }
            i = off;
            continue;
        }
        labels.push(String::from_utf8_lossy(p.get(i + 1..i + 1 + l)?).into_owned());
        i += 1 + l;
    }
    None
}

fn u16_at(p: &[u8], i: usize) -> Option<u16> {
    Some(u16::from_be_bytes([*p.get(i)?, *p.get(i + 1)?]))
}

/// Question names and types in a query packet (empty for responses).
pub fn parse_questions(p: &[u8]) -> Vec<(String, u16)> {
    let mut out = Vec::new();
    if p.len() < 12 || p[2] & 0x80 != 0 {
        return out;
    }
    let qd = u16_at(p, 4).unwrap_or(0);
    let mut i = 12;
    for _ in 0..qd.min(32) {
        let Some((n, j)) = read_name(p, i) else { break };
        let Some(t) = u16_at(p, j) else { break };
        out.push((n, t));
        i = j + 4;
    }
    out
}

/// Instances of `service` announced in a response packet from `src`.
pub fn parse_response(p: &[u8], service: &str, src: IpAddr) -> Vec<Found> {
    let mut out = Vec::new();
    if p.len() < 12 || p[2] & 0x80 == 0 {
        return out;
    }
    let qd = u16_at(p, 4).unwrap_or(0) as usize;
    let rr = u16_at(p, 6).unwrap_or(0) as usize + u16_at(p, 8).unwrap_or(0) as usize + u16_at(p, 10).unwrap_or(0) as usize;
    let mut i = 12;
    for _ in 0..qd.min(32) {
        let Some((_, j)) = read_name(p, i) else { return out };
        i = j + 4;
    }
    let mut ptrs = Vec::new();
    let mut srv: HashMap<String, (u16, String)> = HashMap::new();
    let mut txt: HashMap<String, Vec<String>> = HashMap::new();
    let mut a: HashMap<String, Ipv4Addr> = HashMap::new();
    for _ in 0..rr.min(64) {
        let Some((name, j)) = read_name(p, i) else { break };
        let (Some(ty), Some(len)) = (u16_at(p, j), u16_at(p, j + 8)) else { break };
        let d = j + 10;
        let len = len as usize;
        if d + len > p.len() {
            break;
        }
        let lname = name.to_ascii_lowercase();
        match ty {
            T_PTR if lname == service.to_ascii_lowercase() => {
                if let Some((t, _)) = read_name(p, d) {
                    ptrs.push(t);
                }
            }
            T_SRV if len > 6 => {
                if let (Some(port), Some((t, _))) = (u16_at(p, d + 4), read_name(p, d + 6)) {
                    srv.insert(lname, (port, t));
                }
            }
            T_TXT => {
                let mut k = d;
                let mut v = Vec::new();
                while k < d + len {
                    let l = p[k] as usize;
                    if l > 0 && k + 1 + l <= d + len {
                        v.push(String::from_utf8_lossy(&p[k + 1..k + 1 + l]).into_owned());
                    }
                    k += 1 + l;
                }
                txt.insert(lname, v);
            }
            T_A if len == 4 => {
                a.insert(lname, Ipv4Addr::new(p[d], p[d + 1], p[d + 2], p[d + 3]));
            }
            _ => {}
        }
        i = d + len;
    }
    for inst in ptrs {
        let k = inst.to_ascii_lowercase();
        let Some((port, host)) = srv.get(&k).cloned() else { continue };
        let addr = a.get(&host.to_ascii_lowercase()).map(|v| IpAddr::V4(*v)).unwrap_or(src);
        let short = inst.strip_suffix(&format!(".{service}")).unwrap_or(&inst).to_string();
        out.push(Found { instance: short, host, addr, port, txt: txt.get(&k).cloned().unwrap_or_default() });
    }
    out
}

fn mdns_socket(bind_port: u16) -> std::io::Result<UdpSocket> {
    use socket2::{Domain, Protocol, Socket, Type};
    let s = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    s.set_reuse_address(true)?;
    #[cfg(all(unix, not(target_os = "solaris"), not(target_os = "illumos")))]
    s.set_reuse_port(true)?;
    s.bind(&SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, bind_port)).into())?;
    s.set_multicast_ttl_v4(255)?;
    Ok(s.into())
}

/// Ask the LAN for instances of `service`; collect answers for `wait`.
pub fn browse(service: &str, wait: Duration) -> std::io::Result<Vec<Found>> {
    let s = mdns_socket(0)?;
    let q = build_query(service);
    s.send_to(&q, (GROUP, PORT))?;
    let deadline = Instant::now() + wait;
    let mut out: Vec<Found> = Vec::new();
    let mut buf = [0u8; 9000];
    let mut resent = false;
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        if left.is_zero() {
            break;
        }
        if !resent && left < wait / 2 {
            let _ = s.send_to(&q, (GROUP, PORT));
            resent = true;
        }
        s.set_read_timeout(Some(left.min(Duration::from_millis(250))))?;
        match s.recv_from(&mut buf) {
            Ok((n, from)) => {
                for f in parse_response(&buf[..n], service, from.ip()) {
                    if !out.contains(&f) {
                        out.push(f);
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock || e.kind() == std::io::ErrorKind::TimedOut => {}
            Err(e) => return Err(e),
        }
    }
    Ok(out)
}

fn local_ip_towards(dst: SocketAddr) -> Option<Ipv4Addr> {
    let u = UdpSocket::bind("0.0.0.0:0").ok()?;
    u.connect(dst).ok()?;
    match u.local_addr().ok()?.ip() {
        IpAddr::V4(v) => Some(v),
        _ => None,
    }
}

/// Answer queries for `a` on the given interface addresses (empty: the
/// default interface) until `stop` returns true. Blocks; run it on a thread.
pub fn respond(a: &Announce, ifaces: &[Ipv4Addr], stop: &dyn Fn() -> bool) -> std::io::Result<()> {
    let s = mdns_socket(PORT)?;
    if ifaces.is_empty() {
        s.join_multicast_v4(&GROUP, &Ipv4Addr::UNSPECIFIED)?;
    }
    for i in ifaces {
        s.join_multicast_v4(&GROUP, i)?;
    }
    s.set_read_timeout(Some(Duration::from_secs(1)))?;
    let inst = a.full_instance().to_ascii_lowercase();
    let svc = a.service.to_ascii_lowercase();
    let mut buf = [0u8; 9000];
    let mut last: HashMap<SocketAddr, Instant> = HashMap::new();
    while !stop() {
        let (n, from) = match s.recv_from(&mut buf) {
            Ok(x) => x,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock || e.kind() == std::io::ErrorKind::TimedOut => continue,
            Err(e) => return Err(e),
        };
        let qs = parse_questions(&buf[..n]);
        let hit = qs.iter().any(|(name, t)| {
            let l = name.to_ascii_lowercase();
            (l == svc && (*t == T_PTR || *t == T_ANY)) || (l == inst && (*t == T_SRV || *t == T_TXT || *t == T_ANY))
        });
        if !hit {
            continue;
        }
        // At most one answer per querier per second.
        let now = Instant::now();
        if last.get(&from).map(|t| now.duration_since(*t) < Duration::from_secs(1)).unwrap_or(false) {
            continue;
        }
        last.insert(from, now);
        if last.len() > 256 {
            last.retain(|_, t| now.duration_since(*t) < Duration::from_secs(10));
        }
        let IpAddr::V4(src4) = from.ip() else { continue };
        if !ifaces.is_empty() && !ifaces.iter().any(|i| same_net24(*i, src4)) {
            continue;
        }
        let Some(ip) = local_ip_towards(from) else { continue };
        let id = u16_at(&buf, 0).unwrap_or(0);
        let resp = a.build_response(if from.port() == PORT { 0 } else { id }, ip);
        let _ = s.send_to(&resp, from);
        if from.port() == PORT {
            let _ = s.send_to(&resp, (GROUP, PORT));
        }
    }
    Ok(())
}

fn same_net24(a: Ipv4Addr, b: Ipv4Addr) -> bool {
    a.octets()[..3] == b.octets()[..3] || a.is_unspecified()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn response_roundtrip() {
        let a = Announce { service: SERVICE.into(), instance: "router".into(), host: "openwrt".into(), port: 7787, txt: vec!["k=abc".into(), "v=1".into()] };
        let p = a.build_response(0, Ipv4Addr::new(192, 168, 1, 1));
        let f = parse_response(&p, SERVICE, IpAddr::V4(Ipv4Addr::new(192, 168, 1, 1)));
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].instance, "router");
        assert_eq!(f[0].port, 7787);
        assert_eq!(f[0].addr, IpAddr::V4(Ipv4Addr::new(192, 168, 1, 1)));
        assert_eq!(f[0].txt_value("k"), Some("abc"));
        let q = build_query(SERVICE);
        assert_eq!(parse_questions(&q), vec![(SERVICE.to_string(), T_PTR)]);
    }
}
