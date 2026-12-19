//! Content-addressed result store: memory in front, one JSON file per key on disk.

use crate::rust::TestCounts;
use crate::tree::{hex, Hash};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

/// The recorded outcome of running one unit (a test binary, a doctest run,
/// or a whole command). This is the evidence behind any "tests pass" claim.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UnitResult {
    pub unit: String,
    pub key: String,
    pub ok: bool,
    pub exit_code: i32,
    pub counts: Option<TestCounts>,
    pub failing: Vec<String>,
    /// Tests that failed, then passed on an isolated re-run.
    #[serde(default)]
    pub flaky: Vec<String>,
    pub output: String,
    pub duration_ms: u64,
    /// Wall-clock milliseconds since the Unix epoch when it actually ran.
    pub ran_at_ms: u64,
    /// Which agent's request actually executed it.
    pub ran_for: String,
    /// For a cargo test unit: the source file cargo built the target from,
    /// relative to the slot (`tests/x.rs`), as the build reported it. The
    /// proof gate checks it: a manifest that points a proof target's name
    /// at another file must not grade that file.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub src: String,
}

/// On-disk form: the result plus a digest over the entry's key and payload.
#[derive(Serialize, Deserialize)]
struct Envelope {
    digest: String,
    result: UnitResult,
}

/// blake3 over the lookup key and the full payload (outcome, counts, tests).
fn digest_of(k: &Hash, r: &UnitResult) -> Option<String> {
    let body = serde_json::to_vec(r).ok()?;
    let mut h = blake3::Hasher::new();
    h.update(b"throng-cache-entry-v1");
    h.update(hex(k).as_bytes());
    h.update(&(body.len() as u64).to_le_bytes());
    h.update(&body);
    Some(h.finalize().to_hex().to_string())
}

/// One entry that failed its integrity check and was dropped.
#[derive(Clone, Debug)]
pub struct IntegrityMiss {
    pub key: String,
    pub reason: String,
}

pub struct Cache {
    dir: Option<PathBuf>,
    mem: Mutex<HashMap<Hash, Arc<UnitResult>>>,
    misses: Mutex<Vec<IntegrityMiss>>,
    miss_total: std::sync::atomic::AtomicU64,
}

impl Cache {
    pub fn new(dir: Option<PathBuf>) -> Cache {
        if let Some(d) = &dir {
            let _ = std::fs::create_dir_all(d);
        }
        Cache { dir, mem: Mutex::new(HashMap::new()), misses: Mutex::new(Vec::new()), miss_total: Default::default() }
    }

    fn path(&self, k: &Hash) -> Option<PathBuf> {
        let h = hex(k);
        self.dir.as_ref().map(|d| d.join(&h[..2]).join(format!("{h}.json")))
    }

    fn integrity_miss(&self, k: &Hash, p: &std::path::Path, reason: &str) {
        tracing::warn!("cache entry {} failed integrity check ({reason}); dropped, unit will run for real", hex(k));
        let _ = std::fs::remove_file(p);
        self.miss_total.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.misses.lock().push(IntegrityMiss { key: hex(k), reason: reason.to_string() });
    }

    pub fn get(&self, k: &Hash) -> Option<Arc<UnitResult>> {
        if let Some(r) = self.mem.lock().get(k) {
            return Some(r.clone());
        }
        let p = self.path(k)?;
        let bytes = match std::fs::read(&p) {
            Ok(b) => b,
            Err(_) => return None,
        };
        let env: Envelope = match serde_json::from_slice(&bytes) {
            Ok(e) => e,
            Err(_) => {
                self.integrity_miss(k, &p, "unparseable or truncated entry");
                return None;
            }
        };
        if digest_of(k, &env.result).as_deref() != Some(env.digest.as_str()) {
            self.integrity_miss(k, &p, "digest mismatch");
            return None;
        }
        let r = Arc::new(env.result);
        self.mem.lock().insert(*k, r.clone());
        Some(r)
    }

    /// Drop an entry from memory and disk (a bad or contradicted result).
    pub fn remove(&self, k: &Hash) {
        self.mem.lock().remove(k);
        if let Some(p) = self.path(k) {
            let _ = std::fs::remove_file(p);
        }
    }

    /// Integrity misses since the last call.
    pub fn take_misses(&self) -> Vec<IntegrityMiss> {
        std::mem::take(&mut *self.misses.lock())
    }

    /// Integrity misses over this cache's lifetime.
    pub fn integrity_misses(&self) -> u64 {
        self.miss_total.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn put(&self, k: Hash, r: UnitResult) -> Arc<UnitResult> {
        let r = Arc::new(r);
        if let Some(p) = self.path(&k) {
            if let Some(parent) = p.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            if let Some(digest) = digest_of(&k, &r) {
                let env = serde_json::json!({ "digest": digest, "result": &*r });
                if let Ok(txt) = serde_json::to_string(&env) {
                    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let tmp = p.with_extension(format!("{}.{n}.tmp", std::process::id()));
                    if std::fs::write(&tmp, txt).is_ok() {
                        if std::fs::rename(&tmp, &p).is_err() {
                            let _ = std::fs::remove_file(&tmp);
                        }
                    }
                }
            }
        }
        self.mem.lock().insert(k, r.clone());
        r
    }

    pub fn len(&self) -> usize {
        self.mem.lock().len()
    }

    /// Every result in memory, sorted by key.
    pub fn entries(&self) -> Vec<(Hash, Arc<UnitResult>)> {
        let mut v: Vec<(Hash, Arc<UnitResult>)> = self.mem.lock().iter().map(|(k, r)| (*k, r.clone())).collect();
        v.sort_by(|a, b| a.0.cmp(&b.0));
        v
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn clear_memory(&self) {
        self.mem.lock().clear();
    }
}
