//! Warm build slots.
//!
//! Instead of one cold `target/` per agent worktree, the engine keeps a small
//! pool of slots per project. A slot is a source directory plus its own
//! target directory. To run a check for an agent, the engine syncs the slot to
//! that agent's state, rewriting only files whose content differs, so cargo
//! sees the smallest possible change and rebuilds incrementally.
//!
//! New slots are cloned from the first warm slot: dependency artifacts are
//! hard-linked (they are never rewritten because their fingerprints stay
//! fresh), workspace-local artifacts are left out so each slot builds its own.
//! Because each slot has its own target dir, cargo's target-dir lock never
//! serialises two agents.

use crate::tree::{rel_string, walk_files, Hash, HashMemo, WorkspaceState};
use anyhow::{Context, Result};
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

pub struct Slot {
    pub id: usize,
    pub root: PathBuf,
    pub src: PathBuf,
    pub target: PathBuf,
    /// Content hash of every file currently in `src`, as last observed.
    pub synced: HashMap<String, Hash>,
    pub last_agent: Option<String>,
    pub last_state: Option<Hash>,
    pub builds: u32,
}

impl Slot {
    pub fn create(id: usize, root: PathBuf, state: &WorkspaceState) -> Result<Slot> {
        let src = root.join("src");
        let target = root.join("target");
        std::fs::create_dir_all(&src).with_context(|| format!("create {}", src.display()))?;
        std::fs::create_dir_all(&target)?;
        let mut s = Slot { id, root, src, target, synced: HashMap::new(), last_agent: None, last_state: None, builds: 0 };
        s.refresh(&HashMemo::default());
        s.sync(state)?;
        Ok(s)
    }

    /// Re-read what is actually on disk (commands may have changed files).
    pub fn refresh(&mut self, memo: &HashMemo) {
        let mut m = HashMap::new();
        for p in walk_files(&self.src) {
            if let (Some(rel), Ok((h, _))) = (rel_string(&self.src, &p), memo.hash_file(&p)) {
                m.insert(rel, h);
            }
        }
        self.synced = m;
    }

    /// Make `src` match `state`, touching only files whose content differs.
    /// Returns the number of files written or removed.
    pub fn sync(&mut self, state: &WorkspaceState) -> Result<usize> {
        let desired = state.files();
        let want: BTreeSet<&str> = desired.iter().map(|(p, _)| p.as_str()).collect();
        let mut touched = 0;
        for (rel, hash) in &desired {
            if self.synced.get(rel) == Some(hash) {
                continue;
            }
            let data = state.read(rel).with_context(|| format!("read {rel}"))?;
            let dst = self.src.join(rel);
            if let Some(parent) = dst.parent() {
                std::fs::create_dir_all(parent)?;
            }
            // Unlink first so a hard-linked file is never written through.
            let _ = std::fs::remove_file(&dst);
            std::fs::write(&dst, &data).with_context(|| format!("write {}", dst.display()))?;
            self.synced.insert(rel.clone(), *hash);
            touched += 1;
        }
        let stale: Vec<String> = self.synced.keys().filter(|k| !want.contains(k.as_str())).cloned().collect();
        for rel in stale {
            let _ = std::fs::remove_file(self.src.join(&rel));
            self.synced.remove(&rel);
            touched += 1;
        }
        self.last_state = Some(state.id());
        Ok(touched)
    }

    /// Files whose on-disk content differs from `state` (after a command ran).
    pub fn diff_against(&self, state: &WorkspaceState) -> Vec<(String, Option<Hash>)> {
        let mut out = Vec::new();
        for (rel, h) in &self.synced {
            if state.hash_of(rel) != Some(*h) {
                out.push((rel.clone(), Some(*h)));
            }
        }
        for (rel, _) in state.files() {
            if !self.synced.contains_key(&rel) {
                out.push((rel, None));
            }
        }
        out.sort();
        out
    }
}

/// Clone a warm target dir: hard-link every non-local artifact, skip local
/// ones and incremental state. Returns (files linked, files copied).
pub fn clone_warm_target(template: &Path, dest: &Path, local_names: &BTreeSet<String>) -> Result<(u64, u64)> {
    let mut linked = 0;
    let mut copied = 0;
    let Ok(profiles) = std::fs::read_dir(template) else { return Ok((0, 0)) };
    for prof in profiles.flatten() {
        if !prof.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            continue;
        }
        let pname = prof.file_name().to_string_lossy().to_string();
        for sub in ["deps", "build", ".fingerprint"] {
            let sdir = prof.path().join(sub);
            let Ok(entries) = std::fs::read_dir(&sdir) else { continue };
            let ddir = dest.join(&pname).join(sub);
            std::fs::create_dir_all(&ddir)?;
            for e in entries.flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                if is_local_artifact(&name, local_names) {
                    continue;
                }
                let (l, c) = link_tree(&e.path(), &ddir.join(&name))?;
                linked += l;
                copied += c;
            }
        }
    }
    Ok((linked, copied))
}

fn is_local_artifact(name: &str, local: &BTreeSet<String>) -> bool {
    let bare = name.strip_prefix("lib").unwrap_or(name);
    local.iter().any(|l| {
        (name.starts_with(l.as_str()) || bare.starts_with(l.as_str()))
            && matches!(
                name.as_bytes().get(if name.starts_with(l.as_str()) { l.len() } else { l.len() + 3 }),
                Some(b'-') | Some(b'.')
            )
    })
}

fn link_tree(src: &Path, dst: &Path) -> Result<(u64, u64)> {
    let md = std::fs::symlink_metadata(src)?;
    if md.is_dir() {
        std::fs::create_dir_all(dst)?;
        let mut l = 0;
        let mut c = 0;
        for e in std::fs::read_dir(src)?.flatten() {
            let (a, b) = link_tree(&e.path(), &dst.join(e.file_name()))?;
            l += a;
            c += b;
        }
        return Ok((l, c));
    }
    if dst.exists() {
        return Ok((0, 0));
    }
    match std::fs::hard_link(src, dst) {
        Ok(()) => Ok((1, 0)),
        Err(_) => {
            std::fs::copy(src, dst)?;
            Ok((0, 1))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tree::BaseTree;

    #[test]
    fn local_artifact_names() {
        let local: BTreeSet<String> = ["every_other_token".to_string(), "collab_tests".to_string()].into();
        assert!(is_local_artifact("every_other_token-abc.d", &local));
        assert!(is_local_artifact("libevery_other_token-abc.rlib", &local));
        assert!(is_local_artifact("collab_tests-1.exe", &local));
        assert!(!is_local_artifact("tokio-1.rlib", &local));
        assert!(!is_local_artifact("every_other_tokenizer-1.rlib", &local));
    }

    #[test]
    fn sync_writes_only_changes() {
        let base_dir = tempfile::tempdir().unwrap();
        std::fs::write(base_dir.path().join("a.rs"), b"a").unwrap();
        std::fs::write(base_dir.path().join("b.rs"), b"b").unwrap();
        let memo = HashMemo::default();
        let base = BaseTree::index(base_dir.path(), &memo).unwrap();
        let st = WorkspaceState::new(base);
        let slot_dir = tempfile::tempdir().unwrap();
        let mut slot = Slot::create(0, slot_dir.path().to_path_buf(), &st).unwrap();
        assert_eq!(std::fs::read(slot.src.join("a.rs")).unwrap(), b"a");
        let st2 = st.with_file("a.rs", b"A".to_vec()).with_file("c.rs", b"c".to_vec()).with_deleted("b.rs");
        assert_eq!(slot.sync(&st2).unwrap(), 3);
        assert_eq!(slot.sync(&st2).unwrap(), 0);
        assert!(!slot.src.join("b.rs").exists());
        std::fs::write(slot.src.join("a.rs"), b"changed by a command").unwrap();
        slot.refresh(&memo);
        let d = slot.diff_against(&st2);
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].0, "a.rs");
    }
}
