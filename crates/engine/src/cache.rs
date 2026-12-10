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
}

pub struct Cache {
    dir: Option<PathBuf>,
    mem: Mutex<HashMap<Hash, Arc<UnitResult>>>,
}

impl Cache {
    pub fn new(dir: Option<PathBuf>) -> Cache {
        if let Some(d) = &dir {
            let _ = std::fs::create_dir_all(d);
        }
        Cache { dir, mem: Mutex::new(HashMap::new()) }
    }

    fn path(&self, k: &Hash) -> Option<PathBuf> {
        let h = hex(k);
        self.dir.as_ref().map(|d| d.join(&h[..2]).join(format!("{h}.json")))
    }

    pub fn get(&self, k: &Hash) -> Option<Arc<UnitResult>> {
        if let Some(r) = self.mem.lock().get(k) {
            return Some(r.clone());
        }
        let p = self.path(k)?;
        let txt = std::fs::read_to_string(p).ok()?;
        let r: UnitResult = serde_json::from_str(&txt).ok()?;
        let r = Arc::new(r);
        self.mem.lock().insert(*k, r.clone());
        Some(r)
    }

    pub fn put(&self, k: Hash, r: UnitResult) -> Arc<UnitResult> {
        let r = Arc::new(r);
        if let Some(p) = self.path(&k) {
            if let Some(parent) = p.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            if let Ok(txt) = serde_json::to_string(&*r) {
                let tmp = p.with_extension(format!("{}.tmp", std::process::id()));
                if std::fs::write(&tmp, txt).is_ok() {
                    let _ = std::fs::rename(&tmp, &p);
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
