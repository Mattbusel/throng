//! Per-installation counters: passing fixes pushed (the billable unit),
//! diagnoses posted (free) and attempts per pull request (for the cap).
//! Persisted as one JSON file, written atomically.

use anyhow::Result;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct InstallationUsage {
    pub fixes: u64,
    pub diagnoses: u64,
    /// "owner/repo#number" -> attempts made.
    #[serde(default)]
    pub pr_attempts: BTreeMap<String, u32>,
    /// Fix commits, newest last (sha and PR), for audit and invoicing.
    #[serde(default)]
    pub fix_log: Vec<FixEntry>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct FixEntry {
    pub pr: String,
    pub sha: String,
    pub at_unix: u64,
}

pub struct Usage {
    path: Option<PathBuf>,
    data: Mutex<BTreeMap<u64, InstallationUsage>>,
}

impl Usage {
    pub fn in_memory() -> Usage {
        Usage { path: None, data: Mutex::new(BTreeMap::new()) }
    }

    pub fn open(path: PathBuf) -> Result<Usage> {
        let data = match std::fs::read_to_string(&path) {
            Ok(t) => serde_json::from_str(&t)?,
            Err(_) => BTreeMap::new(),
        };
        Ok(Usage { path: Some(path), data: Mutex::new(data) })
    }

    fn save(&self, d: &BTreeMap<u64, InstallationUsage>) -> Result<()> {
        if let Some(p) = &self.path {
            if let Some(dir) = p.parent() {
                std::fs::create_dir_all(dir)?;
            }
            let tmp = p.with_extension("json.tmp");
            std::fs::write(&tmp, serde_json::to_vec_pretty(d)?)?;
            std::fs::rename(tmp, p)?;
        }
        Ok(())
    }

    /// Count an attempt on a PR; false if the PR has reached `cap`.
    pub fn take_attempt(&self, inst: u64, pr: &str, cap: u32) -> Result<bool> {
        let mut d = self.data.lock();
        let e = d.entry(inst).or_default().pr_attempts.entry(pr.to_string()).or_insert(0);
        if *e >= cap {
            return Ok(false);
        }
        *e += 1;
        self.save(&d)?;
        Ok(true)
    }

    pub fn record_fix(&self, inst: u64, pr: &str, sha: &str) -> Result<u64> {
        let mut d = self.data.lock();
        let u = d.entry(inst).or_default();
        u.fixes += 1;
        let at_unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        u.fix_log.push(FixEntry { pr: pr.into(), sha: sha.into(), at_unix });
        let n = u.fixes;
        self.save(&d)?;
        Ok(n)
    }

    pub fn record_diagnosis(&self, inst: u64) -> Result<()> {
        let mut d = self.data.lock();
        d.entry(inst).or_default().diagnoses += 1;
        self.save(&d)
    }

    pub fn get(&self, inst: u64) -> InstallationUsage {
        self.data.lock().get(&inst).cloned().unwrap_or_default()
    }

    pub fn snapshot(&self) -> BTreeMap<u64, InstallationUsage> {
        self.data.lock().clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_persist_and_cap() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("usage.json");
        let u = Usage::open(p.clone()).unwrap();
        assert!(u.take_attempt(1, "a/b#1", 2).unwrap());
        assert!(u.take_attempt(1, "a/b#1", 2).unwrap());
        assert!(!u.take_attempt(1, "a/b#1", 2).unwrap());
        assert!(u.take_attempt(1, "a/b#2", 2).unwrap());
        assert_eq!(u.record_fix(1, "a/b#1", "abc").unwrap(), 1);
        u.record_diagnosis(2).unwrap();
        let again = Usage::open(p).unwrap();
        assert_eq!(again.get(1).fixes, 1);
        assert_eq!(again.get(1).fix_log[0].sha, "abc");
        assert_eq!(again.get(2).diagnoses, 1);
        assert_eq!(again.get(3), InstallationUsage::default());
    }
}
