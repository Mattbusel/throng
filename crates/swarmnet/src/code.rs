//! Invite codes: everything a new node needs to join a coordinator, in one
//! copy-pasteable string: `thr1.<base64url JSON>`.

use base64::Engine;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Invite {
    /// Coordinator name.
    pub n: String,
    /// Addresses to dial (host:port), LAN first, then public.
    pub a: Vec<String>,
    /// The coordinator's Noise public key (base64): the joining node pins it.
    pub k: String,
    /// Single-use secret (base64).
    pub s: String,
    /// Optional relay (host:port) and its Noise key, for a coordinator with
    /// no reachable address of its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub r: Option<(String, String)>,
}

impl Invite {
    pub fn encode(&self) -> String {
        format!("thr1.{}", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(serde_json::to_vec(self).unwrap_or_default()))
    }
    pub fn decode(s: &str) -> Result<Invite, String> {
        let b = s.trim().strip_prefix("thr1.").ok_or("not a throng invite (thr1.)")?;
        let j = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(b).map_err(|_| "invite: bad base64")?;
        serde_json::from_slice(&j).map_err(|e| format!("invite: {e}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn roundtrip() {
        let i = Invite { n: "router".into(), a: vec!["192.168.1.1:7787".into()], k: "abc".into(), s: "def".into(), r: None };
        assert_eq!(Invite::decode(&i.encode()).unwrap(), i);
        assert!(Invite::decode("nope").is_err());
    }
}
