//! The permanent scenario archive: every scenario that ever broke an
//! invariant, with its seed, so any of them replays exactly. Add-only: a
//! scenario file is written once and never changed or removed.
//!
//! Layout of `<arena dir>/archive/`:
//! - `FORMAT`: `throng-arena-archive 1`
//! - `scenarios/<id>.json`: one `Entry` per scenario
//! - `verdicts.jsonl`: every judgement of an archived scenario, by generation and build
//!
//! Protected: this file is hashed into the pinned manifest (`throng arena
//! pin`), and blue's writable surface never includes it.

use crate::referee::Verdict;
use crate::scenario::Scenario;
use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};

pub const FORMAT_LINE: &str = "throng-arena-archive 1";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Entry {
    pub id: String,
    pub scenario: Scenario,
    pub catalog_version: u32,
    /// The generation red found it in.
    pub found_generation: u32,
    /// The build it broke (subject tree id).
    pub found_build: String,
    /// Invariants it broke then (1..=8); empty with `undelivered`.
    pub broke: Vec<u8>,
    #[serde(default)]
    pub undelivered: bool,
    pub found_at_ms: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Judgement {
    pub id: String,
    pub generation: u32,
    pub build: String,
    pub passed: bool,
    pub broke: Vec<u8>,
    pub at_ms: u64,
}

pub struct Archive {
    dir: PathBuf,
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

impl Archive {
    /// Open (or create) the archive in `dir`.
    pub fn open(dir: &Path) -> Result<Archive> {
        std::fs::create_dir_all(dir.join("scenarios")).with_context(|| format!("create {}", dir.display()))?;
        let f = dir.join("FORMAT");
        match std::fs::read_to_string(&f) {
            Ok(t) if t.trim() == FORMAT_LINE => {}
            Ok(t) => return Err(anyhow!("{} is a '{}' archive; this build reads '{FORMAT_LINE}'", dir.display(), t.trim())),
            Err(_) => std::fs::write(&f, format!("{FORMAT_LINE}\n"))?,
        }
        Ok(Archive { dir: dir.to_path_buf() })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn path(&self, id: &str) -> PathBuf {
        self.dir.join("scenarios").join(format!("{id}.json"))
    }

    /// Add a scenario that broke an invariant. Returns false when it was
    /// already archived (the first finding is kept).
    pub fn add(&self, scenario: &Scenario, generation: u32, build: &str, verdict: &Verdict) -> Result<bool> {
        let id = scenario.id();
        let p = self.path(&id);
        if p.exists() {
            return Ok(false);
        }
        let e = Entry {
            id: id.clone(),
            scenario: scenario.clone(),
            catalog_version: crate::catalog::CATALOG_VERSION,
            found_generation: generation,
            found_build: build.into(),
            broke: verdict.broken(),
            undelivered: !verdict.delivered,
            found_at_ms: now_ms(),
        };
        let tmp = p.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_string_pretty(&e)?)?;
        std::fs::rename(&tmp, &p)?;
        Ok(true)
    }

    pub fn get(&self, id: &str) -> Option<Entry> {
        let t = std::fs::read_to_string(self.path(id)).ok()?;
        serde_json::from_str(&t).ok()
    }

    /// Every archived scenario, oldest first.
    pub fn list(&self) -> Vec<Entry> {
        let mut v: Vec<Entry> = std::fs::read_dir(self.dir.join("scenarios"))
            .map(|rd| {
                rd.flatten()
                    .filter(|e| e.path().extension().map(|x| x == "json").unwrap_or(false))
                    .filter_map(|e| std::fs::read_to_string(e.path()).ok())
                    .filter_map(|t| serde_json::from_str::<Entry>(&t).ok())
                    .collect()
            })
            .unwrap_or_default();
        v.sort_by(|a, b| (a.found_generation, a.found_at_ms, &a.id).cmp(&(b.found_generation, b.found_at_ms, &b.id)));
        v
    }

    pub fn len(&self) -> usize {
        self.list().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Record how a build did on an archived scenario.
    pub fn judge(&self, id: &str, generation: u32, build: &str, verdict: &Verdict) -> Result<()> {
        let j = Judgement { id: id.into(), generation, build: build.into(), passed: verdict.passed, broke: verdict.broken(), at_ms: now_ms() };
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(self.dir.join("verdicts.jsonl"))?;
        writeln!(f, "{}", serde_json::to_string(&j)?)?;
        Ok(())
    }

    pub fn judgements(&self) -> Vec<Judgement> {
        std::fs::read_to_string(self.dir.join("verdicts.jsonl")).map(|t| t.lines().filter_map(|l| serde_json::from_str(l).ok()).collect()).unwrap_or_default()
    }

    /// The latest judgement of each scenario.
    pub fn latest(&self) -> std::collections::BTreeMap<String, Judgement> {
        let mut m = std::collections::BTreeMap::new();
        for j in self.judgements() {
            m.insert(j.id.clone(), j);
        }
        m
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scenario::{basic, Bug, Lang};

    #[test]
    fn add_only_and_format_checked() {
        let d = tempfile::tempdir().unwrap();
        let a = Archive::open(d.path()).unwrap();
        let s = basic(3, Lang::Python, Bug::WrongOperator, vec![]);
        let v = Verdict { scenario: s.id(), ..Default::default() };
        assert!(a.add(&s, 1, "b1", &v).unwrap());
        assert!(!a.add(&s, 2, "b2", &v).unwrap(), "the first finding is kept");
        assert_eq!(a.get(&s.id()).unwrap().found_generation, 1);
        assert_eq!(a.list().len(), 1);
        a.judge(&s.id(), 2, "b2", &v).unwrap();
        assert_eq!(a.latest()[&s.id()].generation, 2);
        std::fs::write(d.path().join("FORMAT"), "throng-arena-archive 999\n").unwrap();
        assert!(Archive::open(d.path()).is_err());
    }
}
