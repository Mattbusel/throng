//! Enrolled nodes, invites, revocations and per-node limits.
//!
//! A node is known by its Noise public key. It gets one by redeeming a
//! single-use invite; the coordinator signs an `Enrollment` naming its keys
//! and roles. Revoking a node marks the record and drops its live link
//! within seconds; a revoked key cannot redeem another invite.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime};
use throng_swarmnet::proto::{role, Enrollment};
use throng_swarmnet::signed::Signed;
use throng_swarmnet::{b64, hash_hex, now_s, random_bytes, unb64, write_private, Identity};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NodeRec {
    pub name: String,
    pub noise_pub: String,
    pub sign_pub: String,
    pub roles: Vec<String>,
    pub enrollment: Signed,
    pub enrolled_at: u64,
    #[serde(default)]
    pub revoked_at: Option<u64>,
}

impl NodeRec {
    pub fn has(&self, r: &str) -> bool {
        self.revoked_at.is_none() && self.roles.iter().any(|x| x == r)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct InviteRec {
    pub name: String,
    pub roles: Vec<String>,
    pub secret_hash: String,
    pub created: u64,
    pub expires: u64,
    #[serde(default)]
    pub used_by: Option<String>,
}

pub struct NodeDb {
    dir: PathBuf,
    pub nodes: Vec<NodeRec>,
    stamp: Option<SystemTime>,
}

fn mtime(p: &Path) -> Option<SystemTime> {
    std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

pub fn validate_roles(roles: &[String]) -> Result<(), String> {
    for r in roles {
        if !role::ALL.contains(&r.as_str()) {
            return Err(format!("unknown role {r} (roles: {})", role::ALL.join(", ")));
        }
    }
    Ok(())
}

fn valid_name(n: &str) -> bool {
    !n.is_empty() && n.len() <= 48 && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
}

impl NodeDb {
    pub fn open(dir: &Path) -> NodeDb {
        let mut d = NodeDb { dir: dir.to_path_buf(), nodes: vec![], stamp: None };
        d.reload();
        d
    }
    fn nodes_path(&self) -> PathBuf {
        self.dir.join("nodes.json")
    }
    fn invites_path(&self) -> PathBuf {
        self.dir.join("invites.json")
    }
    pub fn reload(&mut self) {
        let p = self.nodes_path();
        self.stamp = mtime(&p);
        self.nodes = std::fs::read(&p).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    }
    /// Pick up changes the CLI made (invites, revocations). True if reloaded.
    pub fn reload_if_changed(&mut self) -> bool {
        if mtime(&self.nodes_path()) != self.stamp {
            self.reload();
            true
        } else {
            false
        }
    }
    pub fn save(&mut self) -> std::io::Result<()> {
        write_private(&self.nodes_path(), serde_json::to_string_pretty(&self.nodes).unwrap_or_default().as_bytes())?;
        self.stamp = mtime(&self.nodes_path());
        Ok(())
    }
    fn invites(&self) -> Vec<InviteRec> {
        std::fs::read(self.invites_path()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }
    fn save_invites(&self, v: &[InviteRec]) -> std::io::Result<()> {
        write_private(&self.invites_path(), serde_json::to_string_pretty(v).unwrap_or_default().as_bytes())
    }

    /// An active (not revoked) node by Noise key.
    pub fn active(&self, noise_pub: &str) -> Option<&NodeRec> {
        self.nodes.iter().find(|n| n.noise_pub == noise_pub && n.revoked_at.is_none())
    }
    pub fn is_revoked_key(&self, noise_pub: &str) -> bool {
        self.nodes.iter().any(|n| n.noise_pub == noise_pub && n.revoked_at.is_some())
    }

    /// Make a single-use invite; returns the secret to put in the code.
    pub fn create_invite(&mut self, name: &str, roles: Vec<String>, ttl_s: u64) -> Result<String, String> {
        validate_roles(&roles)?;
        if !valid_name(name) {
            return Err("name: 1-48 of A-Z a-z 0-9 - _ .".into());
        }
        if self.nodes.iter().any(|n| n.name == name && n.revoked_at.is_none()) {
            return Err(format!("a node named {name} is already enrolled (revoke it first)"));
        }
        let secret = random_bytes::<24>();
        let mut inv = self.invites();
        let now = now_s();
        inv.retain(|i| i.expires > now && i.used_by.is_none() && i.name != name);
        inv.push(InviteRec { name: name.into(), roles, secret_hash: hash_hex(&secret), created: now, expires: now + ttl_s, used_by: None });
        self.save_invites(&inv).map_err(|e| e.to_string())?;
        Ok(b64(&secret))
    }

    /// Redeem an invite for the node holding these keys.
    pub fn redeem(&mut self, secret_b64: &str, noise_pub: &str, sign_pub: &str, id: &Identity, coordinator: &str) -> Result<NodeRec, String> {
        let secret = unb64(secret_b64).ok_or("bad invite")?;
        let h = hash_hex(&secret);
        let now = now_s();
        let mut inv = self.invites();
        let pos = inv.iter().position(|i| throng_swarmnet::ct_eq(i.secret_hash.as_bytes(), h.as_bytes())).ok_or("unknown invite")?;
        if inv[pos].used_by.is_some() {
            return Err("invite already used".into());
        }
        if inv[pos].expires <= now {
            return Err("invite expired".into());
        }
        if self.is_revoked_key(noise_pub) {
            return Err("this key was revoked".into());
        }
        if throng_swarmnet::key32(sign_pub).is_none() {
            return Err("bad signing key".into());
        }
        let e = Enrollment {
            name: inv[pos].name.clone(),
            noise_pub: noise_pub.into(),
            sign_pub: sign_pub.into(),
            roles: inv[pos].roles.clone(),
            issued_at: now,
            coordinator: coordinator.into(),
            coordinator_sign_pub: b64(&id.sign_pub()),
        };
        let rec =
            NodeRec { name: e.name.clone(), noise_pub: noise_pub.into(), sign_pub: sign_pub.into(), roles: e.roles.clone(), enrollment: Signed::seal(id, &e), enrolled_at: now, revoked_at: None };
        inv[pos].used_by = Some(noise_pub.into());
        self.save_invites(&inv).map_err(|e| e.to_string())?;
        self.nodes.retain(|n| !(n.noise_pub == noise_pub && n.revoked_at.is_none()));
        self.nodes.push(rec.clone());
        self.save().map_err(|e| e.to_string())?;
        Ok(rec)
    }

    /// Revoke by name or Noise key. Returns the revoked keys.
    pub fn revoke(&mut self, who: &str) -> Vec<String> {
        let now = now_s();
        let mut out = vec![];
        for n in self.nodes.iter_mut() {
            if (n.name == who || n.noise_pub == who) && n.revoked_at.is_none() {
                n.revoked_at = Some(now);
                out.push(n.noise_pub.clone());
            }
        }
        if !out.is_empty() {
            let _ = self.save();
        }
        out
    }
}

/// Sliding counters: handshakes per address, submits per node.
#[derive(Default)]
pub struct Limits {
    hs: HashMap<IpAddr, (Instant, u32)>,
    submits: HashMap<String, (Instant, u32)>,
}

impl Limits {
    fn bump<K: std::hash::Hash + Eq>(m: &mut HashMap<K, (Instant, u32)>, k: K, window: u64, max: u32) -> bool {
        let now = Instant::now();
        let e = m.entry(k).or_insert((now, 0));
        if now.duration_since(e.0).as_secs() >= window {
            *e = (now, 0);
        }
        e.1 += 1;
        e.1 <= max
    }
    pub fn handshake(&mut self, ip: IpAddr, per_min: u32) -> bool {
        if self.hs.len() > 4096 {
            self.hs.retain(|_, (t, _)| t.elapsed().as_secs() < 60);
        }
        Self::bump(&mut self.hs, ip, 60, per_min)
    }
    pub fn submit(&mut self, node: &str, per_hour: u32) -> bool {
        Self::bump(&mut self.submits, node.to_string(), 3600, per_hour)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn invite_single_use_and_revoke() {
        let d = std::env::temp_dir().join(format!("throng-nodes-{}", throng_swarmnet::random_id()));
        let id = Identity::generate();
        let mut db = NodeDb::open(&d);
        let w = Identity::generate();
        let s = db.create_invite("w1", vec!["run".into()], 60).unwrap();
        let rec = db.redeem(&s, &b64(&w.noise_pub()), &b64(&w.sign_pub()), &id, "r").unwrap();
        assert_eq!(rec.roles, vec!["run".to_string()]);
        let e: Enrollment = rec.enrollment.open(Some(&id.sign_pub())).unwrap();
        assert_eq!(e.name, "w1");
        assert!(db.redeem(&s, &b64(&w.noise_pub()), &b64(&w.sign_pub()), &id, "r").unwrap_err().contains("already used"));
        assert!(db.active(&b64(&w.noise_pub())).is_some());
        assert_eq!(db.revoke("w1").len(), 1);
        assert!(db.active(&b64(&w.noise_pub())).is_none());
        let s2 = db.create_invite("w1b", vec!["run".into()], 60).unwrap();
        assert!(db.redeem(&s2, &b64(&w.noise_pub()), &b64(&w.sign_pub()), &id, "r").unwrap_err().contains("revoked"));
        assert!(db.create_invite("x", vec!["root".into()], 60).is_err());
        let mut l = Limits::default();
        let ip: IpAddr = "1.2.3.4".parse().unwrap();
        assert!((0..5).all(|_| l.handshake(ip, 5)));
        assert!(!l.handshake(ip, 5));
        let _ = std::fs::remove_dir_all(d);
    }
}
