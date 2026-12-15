//! Signed envelopes. The body is kept as the exact JSON text that was
//! signed, so verification never depends on re-serializing.

use crate::identity::{verify, Identity};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Signed {
    /// JSON text of the signed value.
    pub body: String,
    /// Ed25519 public key of the signer, base64.
    pub signer: String,
    /// Signature over `"throng-signed/1\n" + body`, base64.
    pub sig: String,
}

const DOMAIN: &[u8] = b"throng-signed/1\n";

fn signing_input(body: &str) -> Vec<u8> {
    let mut v = DOMAIN.to_vec();
    v.extend_from_slice(body.as_bytes());
    v
}

impl Signed {
    pub fn seal<T: Serialize>(id: &Identity, v: &T) -> Signed {
        let body = serde_json::to_string(v).unwrap_or_default();
        let sig = id.sign(&signing_input(&body));
        Signed { body, signer: crate::b64(&id.sign_pub()), sig: crate::b64(&sig) }
    }

    /// The signer's key, if well formed.
    pub fn signer_key(&self) -> Option<[u8; 32]> {
        crate::key32(&self.signer)
    }

    /// Check the signature (and, with `expect`, who signed) and parse the body.
    pub fn open<T: DeserializeOwned>(&self, expect: Option<&[u8; 32]>) -> Result<T, String> {
        let k = self.signer_key().ok_or("bad signer key")?;
        if let Some(e) = expect {
            if !crate::ct_eq(e, &k) {
                return Err("signed by an unexpected key".into());
            }
        }
        let sig = crate::unb64(&self.sig).ok_or("bad signature encoding")?;
        if !verify(&k, &signing_input(&self.body), &sig) {
            return Err("signature does not verify".into());
        }
        serde_json::from_str(&self.body).map_err(|e| format!("signed body: {e}"))
    }

    /// blake3 of the signed body: how results point at the task they answer.
    pub fn body_hash(&self) -> String {
        crate::hash_hex(self.body.as_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tamper_and_wrong_signer_fail() {
        let a = Identity::generate();
        let s = Signed::seal(&a, &serde_json::json!({"task": "t1", "budget": 0.5}));
        let v: serde_json::Value = s.open(Some(&a.sign_pub())).unwrap();
        assert_eq!(v["task"], "t1");
        let mut t = s.clone();
        t.body = t.body.replace("0.5", "50.0");
        assert!(t.open::<serde_json::Value>(None).is_err());
        let b = Identity::generate();
        assert!(s.open::<serde_json::Value>(Some(&b.sign_pub())).is_err());
        let mut forged = Signed::seal(&b, &serde_json::json!({"task": "t1"}));
        forged.signer = s.signer.clone();
        assert!(forged.open::<serde_json::Value>(None).is_err());
    }
}
