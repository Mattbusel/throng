//! Post-quantum seal for the False-Done Challenge board.
//!
//! `board.json` holds rows the independent verifier produced. `board.seal.json` commits to every row
//! (SHA-256 of its canonical JSON) and carries one qstate hybrid signature over that manifest:
//! ML-DSA-87 (FIPS 204) and SLH-DSA-SHAKE-256f (FIPS 205), two independent post-quantum families.
//! A row edited after verification, a row added or a row removed breaks the seal.
//!
//!   board-seal keygen <seed-file>                         new signing seed (keep it private)
//!   board-seal seal <seed-file> <board.json> <out.seal>   sign the board
//!   board-seal check <board.json> <seal> [<pinned.pub>]    verify; exits 1 on any mismatch
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use qstate::{HybridPublicKey, HybridSecretKey, HybridSignature, MasterSeed, SignatureSuite};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::process::exit;

const CTX: &[u8] = b"tensorust/false-done-board/v1";

fn die(m: &str) -> ! {
    eprintln!("board-seal: {m}");
    exit(1)
}

fn read(p: &str) -> String {
    std::fs::read_to_string(p).unwrap_or_else(|e| die(&format!("{p}: {e}")))
}

/// serde_json's default map is a BTreeMap, so `to_string` gives sorted keys: a canonical form.
fn canonical(v: &Value) -> String {
    serde_json::to_string(v).unwrap()
}

/// The signed message: suite, board metadata and one digest per row, in board order.
fn manifest(board: &Value) -> Value {
    let rows = board["rows"].as_array().unwrap_or_else(|| die("board has no rows"));
    let mut meta = board.clone();
    meta.as_object_mut().unwrap().remove("rows");
    json!({
        "context": String::from_utf8_lossy(CTX),
        "board_meta_sha256": hex::encode(Sha256::digest(canonical(&meta))),
        "rows": rows.iter().map(|r| json!({
            "name": r["name"],
            "sha256": hex::encode(Sha256::digest(canonical(r))),
        })).collect::<Vec<_>>(),
    })
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    match a.get(1).map(String::as_str) {
        Some("keygen") if a.len() == 3 => {
            let seed = MasterSeed::generate().unwrap_or_else(|e| die(&format!("{e:?}")));
            std::fs::write(&a[2], hex::encode(seed.expose_secret())).unwrap_or_else(|e| die(&e.to_string()));
            let sk = HybridSecretKey::from_seed(&seed, SignatureSuite::DEFAULT);
            println!("{}", hex::encode(sk.public_key().to_bytes()));
        }
        Some("seal") if a.len() == 5 => {
            let mut raw = hex::decode(read(&a[2]).trim()).unwrap_or_else(|_| die("seed file is not hex"));
            let seed = MasterSeed::from_slice(&raw).unwrap_or_else(|e| die(&format!("{e:?}")));
            raw.iter_mut().for_each(|b| *b = 0);
            let sk = HybridSecretKey::from_seed(&seed, SignatureSuite::DEFAULT);
            let board: Value = serde_json::from_str(&read(&a[3])).unwrap_or_else(|e| die(&e.to_string()));
            let m = manifest(&board);
            let sig = sk.sign(canonical(&m).as_bytes(), CTX).unwrap_or_else(|e| die(&format!("{e:?}")));
            let seal = json!({
                "suite": SignatureSuite::DEFAULT.to_string(),
                "public_key_hex": hex::encode(sk.public_key().to_bytes()),
                "manifest": m,
                "signature_b64": B64.encode(sig.to_bytes()),
            });
            std::fs::write(&a[4], serde_json::to_string_pretty(&seal).unwrap() + "\n").unwrap_or_else(|e| die(&e.to_string()));
            println!("sealed {} rows, signature {} bytes", m["rows"].as_array().unwrap().len(), sig.to_bytes().len());
        }
        Some("check") if a.len() == 4 || a.len() == 5 => {
            let board: Value = serde_json::from_str(&read(&a[2])).unwrap_or_else(|e| die(&e.to_string()));
            let seal: Value = serde_json::from_str(&read(&a[3])).unwrap_or_else(|e| die(&e.to_string()));
            let pk_hex = seal["public_key_hex"].as_str().unwrap_or_else(|| die("seal has no public key"));
            if let Some(pinned) = a.get(4) {
                if read(pinned).trim() != pk_hex {
                    die("seal was signed by a key other than the pinned one");
                }
            }
            let pk = HybridPublicKey::from_bytes(&hex::decode(pk_hex).unwrap_or_else(|_| die("bad public key hex")))
                .unwrap_or_else(|e| die(&format!("{e:?}")));
            let sig = HybridSignature::from_bytes(
                &B64.decode(seal["signature_b64"].as_str().unwrap_or_else(|| die("seal has no signature")))
                    .unwrap_or_else(|_| die("bad signature base64")),
            )
            .unwrap_or_else(|e| die(&format!("{e:?}")));
            let m = manifest(&board);
            if m != seal["manifest"] {
                let want = seal["manifest"]["rows"].as_array().cloned().unwrap_or_default();
                let got = m["rows"].as_array().cloned().unwrap_or_default();
                for r in got.iter().filter(|r| !want.contains(r)) {
                    eprintln!("changed or added since sealing: {}", r["name"]);
                }
                for r in want.iter().filter(|r| !got.contains(r)) {
                    eprintln!("removed or changed since sealing: {}", r["name"]);
                }
                die("board does not match the sealed manifest");
            }
            if !pk.verify(canonical(&m).as_bytes(), CTX, &sig) {
                die("signature does not verify");
            }
            println!("seal OK: {} rows, {} (ML-DSA and SLH-DSA halves both verified)", m["rows"].as_array().unwrap().len(), seal["suite"].as_str().unwrap_or("?"));
        }
        _ => die("usage: board-seal keygen <seed> | seal <seed> <board.json> <out> | check <board.json> <seal> [<pinned.pub>]"),
    }
}
