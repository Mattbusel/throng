//! Enrollment: single-use invites (swarmnet `thr1.` codes) and
//! coordinator-signed enrollment records (swarmnet `Enrollment`).
//! Only enrolled nodes are discovered, dispatched to, or allowed near devices.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use throng_swarmnet::code::Invite;
use throng_swarmnet::proto::Enrollment;
use throng_swarmnet::signed::Signed;
use throng_swarmnet::{b64, Identity};

pub const ROLES: &[&str] = &["run", "devices"];
const INVITE_TTL_S: u64 = 15 * 60;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct EnrolledNode {
    pub name: String,
    pub noise_pub: String,
    pub sign_pub: String,
    pub roles: Vec<String>,
    pub enrolled_at: u64,
    /// Last address it answered discovery from.
    #[serde(default)]
    pub last_addr: String,
    /// The signed enrollment record issued to it (shown to the node on every link).
    #[serde(default)]
    pub record: Option<Signed>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct PendingInvite {
    secret_hash: String,
    expires: u64,
    used: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Registry {
    pub name: String,
    pub nodes: Vec<EnrolledNode>,
    #[serde(default)]
    invites: Vec<PendingInvite>,
}

/// The coordinator's state directory: identity.json + registry.json.
pub struct CoordState {
    pub dir: PathBuf,
    pub id: Identity,
    pub reg: Registry,
}

impl CoordState {
    pub fn open(dir: &Path, name: &str) -> std::io::Result<CoordState> {
        std::fs::create_dir_all(dir)?;
        let id = Identity::load_or_create(&dir.join("identity.json"))?;
        let reg = match std::fs::read(dir.join("registry.json")) {
            Ok(b) => serde_json::from_slice(&b).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e.to_string()))?,
            Err(_) => Registry { name: name.into(), ..Default::default() },
        };
        Ok(CoordState { dir: dir.into(), id, reg })
    }

    pub fn save(&self) -> std::io::Result<()> {
        let tmp = self.dir.join("registry.json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(&self.reg).unwrap_or_default())?;
        std::fs::rename(tmp, self.dir.join("registry.json"))
    }

    /// A new single-use invite for a node to join at `join_addr`.
    pub fn invite(&mut self, join_addr: &str) -> std::io::Result<String> {
        let secret = throng_swarmnet::random_bytes::<32>();
        let now = throng_swarmnet::now_s();
        self.reg.invites.retain(|i| !i.used && i.expires > now);
        self.reg.invites.push(PendingInvite { secret_hash: throng_swarmnet::hash_hex(&secret), expires: now + INVITE_TTL_S, used: false });
        self.save()?;
        Ok(Invite { n: self.reg.name.clone(), a: vec![join_addr.into()], k: b64(&self.id.noise_pub()), s: b64(&secret), r: None }.encode())
    }

    /// Redeem an invite secret for the node on the other end of a link
    /// (`noise_pub` comes from the Noise handshake, not from the message).
    pub fn redeem(&mut self, secret_b64: &str, name: &str, noise_pub: &[u8; 32], sign_pub: &str) -> Result<Signed, String> {
        let secret = throng_swarmnet::unb64(secret_b64).ok_or("bad invite secret")?;
        let h = throng_swarmnet::hash_hex(&secret);
        let now = throng_swarmnet::now_s();
        let inv = self.reg.invites.iter_mut().find(|i| throng_swarmnet::ct_eq(i.secret_hash.as_bytes(), h.as_bytes())).ok_or("unknown invite")?;
        if inv.used || inv.expires <= now {
            return Err("invite already used or expired".into());
        }
        if throng_swarmnet::key32(sign_pub).is_none() {
            return Err("bad signing key".into());
        }
        if name.is_empty() || name.len() > 64 || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
            return Err("node name: 1-64 of [A-Za-z0-9_-]".into());
        }
        inv.used = true;
        let rec = Enrollment {
            name: name.into(),
            noise_pub: b64(noise_pub),
            sign_pub: sign_pub.into(),
            roles: ROLES.iter().map(|r| r.to_string()).collect(),
            issued_at: now,
            coordinator: self.reg.name.clone(),
            coordinator_sign_pub: b64(&self.id.sign_pub()),
        };
        let signed = Signed::seal(&self.id, &rec);
        self.reg.nodes.retain(|n| n.name != name);
        self.reg.nodes.push(EnrolledNode {
            name: name.into(),
            noise_pub: rec.noise_pub.clone(),
            sign_pub: sign_pub.into(),
            roles: rec.roles.clone(),
            enrolled_at: now,
            last_addr: String::new(),
            record: Some(signed.clone()),
        });
        self.save().map_err(|e| e.to_string())?;
        Ok(signed)
    }

    pub fn find_by_noise(&self, noise_pub: &str) -> Option<&EnrolledNode> {
        self.reg.nodes.iter().find(|n| n.noise_pub == noise_pub)
    }

    pub fn revoke(&mut self, name: &str) -> std::io::Result<bool> {
        let before = self.reg.nodes.len();
        self.reg.nodes.retain(|n| n.name != name);
        self.save()?;
        Ok(self.reg.nodes.len() != before)
    }
}

/// A node's state directory: identity.json, enrollment.json, node.json (config).
pub struct NodeState {
    pub dir: PathBuf,
    pub id: Identity,
    pub enrollment: Option<Signed>,
}

impl NodeState {
    pub fn open(dir: &Path) -> std::io::Result<NodeState> {
        std::fs::create_dir_all(dir)?;
        let id = Identity::load_or_create(&dir.join("identity.json"))?;
        let enrollment = std::fs::read(dir.join("enrollment.json")).ok().and_then(|b| serde_json::from_slice(&b).ok());
        Ok(NodeState { dir: dir.into(), id, enrollment })
    }

    /// The enrollment record, checked: signed by the coordinator it names, for this node's keys.
    pub fn record(&self) -> Result<Enrollment, String> {
        let s = self.enrollment.as_ref().ok_or("not enrolled: run `throng-powerline join <invite>`")?;
        let rec: Enrollment = s.open(None)?;
        let ck = throng_swarmnet::key32(&rec.coordinator_sign_pub).ok_or("bad coordinator key")?;
        let rec: Enrollment = s.open(Some(&ck))?;
        if rec.noise_pub != b64(&self.id.noise_pub()) || rec.sign_pub != b64(&self.id.sign_pub()) {
            return Err("enrollment is for another node's keys".into());
        }
        Ok(rec)
    }

    pub fn store_enrollment(&mut self, s: Signed) -> std::io::Result<()> {
        std::fs::write(self.dir.join("enrollment.json"), serde_json::to_vec_pretty(&s).unwrap_or_default())?;
        self.enrollment = Some(s);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn invite_is_single_use() {
        let d = std::env::temp_dir().join(format!("pl-reg-{}", crate::rid()));
        let mut c = CoordState::open(&d, "home").unwrap();
        let inv = Invite::decode(&c.invite("127.0.0.1:1").unwrap()).unwrap();
        let node = Identity::generate();
        let sp = b64(&node.sign_pub());
        let rec = c.redeem(&inv.s, "garage", &node.noise_pub(), &sp).unwrap();
        let e: Enrollment = rec.open(Some(&c.id.sign_pub())).unwrap();
        assert_eq!(e.name, "garage");
        assert!(c.redeem(&inv.s, "garage2", &node.noise_pub(), &sp).is_err());
        assert!(c.redeem("AAAA", "x", &node.noise_pub(), &sp).is_err());
        std::fs::remove_dir_all(d).ok();
    }
}
