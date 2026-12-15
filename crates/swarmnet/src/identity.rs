//! A node's key pair: X25519 for the Noise handshake, Ed25519 for signatures.
//! Stored as JSON in a file only its owner can read.

use crate::{b64, key32, write_private};
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use serde::{Deserialize, Serialize};
use std::path::Path;

pub const NOISE_PARAMS: &str = "Noise_XX_25519_ChaChaPoly_BLAKE2s";

pub struct Identity {
    ed: SigningKey,
    x_priv: [u8; 32],
    x_pub: [u8; 32],
}

#[derive(Serialize, Deserialize)]
struct Stored {
    ed_seed: String,
    x_priv: String,
    x_pub: String,
}

impl Identity {
    pub fn generate() -> Identity {
        let ed = SigningKey::from_bytes(&crate::random_bytes::<32>());
        let kp = snow::Builder::new(NOISE_PARAMS.parse().expect("noise params")).generate_keypair().expect("x25519 keypair");
        Identity { ed, x_priv: kp.private.try_into().expect("32"), x_pub: kp.public.try_into().expect("32") }
    }

    /// Load the identity at `path`, creating it (mode 0600) if it does not exist.
    pub fn load_or_create(path: &Path) -> std::io::Result<Identity> {
        match std::fs::read(path) {
            Ok(b) => {
                let s: Stored = serde_json::from_slice(&b).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
                let bad = || std::io::Error::new(std::io::ErrorKind::InvalidData, "bad key in identity file");
                Ok(Identity { ed: SigningKey::from_bytes(&key32(&s.ed_seed).ok_or_else(bad)?), x_priv: key32(&s.x_priv).ok_or_else(bad)?, x_pub: key32(&s.x_pub).ok_or_else(bad)? })
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let id = Identity::generate();
                let s = Stored { ed_seed: b64(&id.ed.to_bytes()), x_priv: b64(&id.x_priv), x_pub: b64(&id.x_pub) };
                write_private(path, serde_json::to_string_pretty(&s).unwrap_or_default().as_bytes())?;
                Ok(id)
            }
            Err(e) => Err(e),
        }
    }

    /// The Noise (X25519) public key: what a coordinator knows a node by.
    pub fn noise_pub(&self) -> [u8; 32] {
        self.x_pub
    }
    pub fn noise_priv(&self) -> &[u8; 32] {
        &self.x_priv
    }
    /// The Ed25519 public key that verifies this node's signatures.
    pub fn sign_pub(&self) -> [u8; 32] {
        self.ed.verifying_key().to_bytes()
    }
    pub fn sign(&self, msg: &[u8]) -> [u8; 64] {
        self.ed.sign(msg).to_bytes()
    }
    /// Short printable id: the first 8 bytes of the Noise key, hex.
    pub fn short_id(&self) -> String {
        crate::hex(&self.x_pub[..8])
    }
}

/// Verify an Ed25519 signature.
pub fn verify(pubkey: &[u8; 32], msg: &[u8], sig: &[u8]) -> bool {
    let Ok(k) = VerifyingKey::from_bytes(pubkey) else { return false };
    let Ok(sig): Result<[u8; 64], _> = sig.try_into() else { return false };
    k.verify(msg, &Signature::from_bytes(&sig)).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn create_load_sign_verify() {
        let d = std::env::temp_dir().join(format!("throng-id-{}", crate::random_id()));
        let p = d.join("id.json");
        let a = Identity::load_or_create(&p).unwrap();
        let b = Identity::load_or_create(&p).unwrap();
        assert_eq!(a.noise_pub(), b.noise_pub());
        assert_eq!(a.sign_pub(), b.sign_pub());
        let s = a.sign(b"hello");
        assert!(verify(&b.sign_pub(), b"hello", &s));
        assert!(!verify(&b.sign_pub(), b"hellO", &s));
        let _ = std::fs::remove_dir_all(d);
    }
}
