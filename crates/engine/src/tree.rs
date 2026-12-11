//! Content hashing of source trees and copy-on-write workspace states.
//!
//! A [`BaseTree`] is an immutable, fully hashed snapshot of a directory.
//! A [`WorkspaceState`] is a base plus an overlay of edits. Agents only ever
//! hold states; the engine materialises a state into a build slot when (and
//! only when) something actually has to run.

use anyhow::{Context, Result};
use parking_lot::Mutex;
use rayon::prelude::*;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

pub type Hash = [u8; 32];

pub fn hex(h: &Hash) -> String {
    let mut s = String::with_capacity(64);
    for b in h {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

pub fn hash_bytes(b: &[u8]) -> Hash {
    *blake3::hash(b).as_bytes()
}

/// Directory names that are never part of a source snapshot.
pub const SKIP_DIRS: &[&str] = &[".git", "target", "node_modules", ".throng", ".hg", ".svn"];

/// Remembers file hashes keyed by (path, size, mtime) so re-indexing an
/// unchanged tree costs a stat per file instead of a read per file.
#[derive(Default)]
pub struct HashMemo {
    map: Mutex<HashMap<PathBuf, (u64, SystemTime, Hash)>>,
}

impl HashMemo {
    pub fn hash_file(&self, path: &Path) -> std::io::Result<(Hash, u64)> {
        let md = std::fs::metadata(path)?;
        let size = md.len();
        let mtime = md.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        if let Some((s, m, h)) = self.map.lock().get(path) {
            if *s == size && *m == mtime {
                return Ok((*h, size));
            }
        }
        let data = std::fs::read(path)?;
        let h = hash_bytes(&data);
        self.map.lock().insert(path.to_path_buf(), (size, mtime, h));
        Ok((h, size))
    }
}

#[derive(Clone, Debug)]
pub struct FileRec {
    pub hash: Hash,
    pub size: u64,
}

/// Immutable hashed snapshot of a directory tree.
#[derive(Debug)]
pub struct BaseTree {
    pub root: PathBuf,
    pub files: BTreeMap<String, FileRec>,
    /// Hash over every (path, content hash) pair.
    pub id: Hash,
    /// The git commit this snapshot was taken from, when known.
    pub origin: Mutex<Option<GitOrigin>>,
}

/// Where a snapshot came from: HEAD at snapshot time and whether the tree
/// had uncommitted changes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitOrigin {
    pub commit: Option<String>,
    pub dirty: bool,
}

impl BaseTree {
    pub fn set_origin(&self, o: GitOrigin) {
        *self.origin.lock() = Some(o);
    }
    pub fn origin(&self) -> Option<GitOrigin> {
        self.origin.lock().clone()
    }
}

/// Whether a repo-relative path is (inside) git metadata: `.git` is a
/// directory in a normal clone and a file in a linked worktree.
pub fn is_git_path(rel: &str) -> bool {
    rel.replace('\\', "/").split('/').any(|c| c == ".git")
}

pub fn rel_string(root: &Path, p: &Path) -> Option<String> {
    let rel = p.strip_prefix(root).ok()?;
    let s = rel.to_string_lossy().replace('\\', "/");
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

/// Walk a directory honouring .gitignore and skipping build output, in parallel.
pub fn walk_files(root: &Path) -> Vec<PathBuf> {
    let out = Arc::new(Mutex::new(Vec::new()));
    let walker = ignore::WalkBuilder::new(root)
        .hidden(false)
        .git_ignore(true)
        .git_exclude(true)
        .git_global(false)
        .require_git(false)
        .parents(false)
        .filter_entry(|e| {
            let name = e.file_name().to_string_lossy();
            if name == ".git" {
                return false; // a directory, or a file in a linked worktree
            }
            !(e.file_type().map(|t| t.is_dir()).unwrap_or(false) && SKIP_DIRS.contains(&name.as_ref()))
        })
        .threads(std::thread::available_parallelism().map(|n| n.get().min(12)).unwrap_or(4))
        .build_parallel();
    walker.run(|| {
        let out = out.clone();
        Box::new(move |res| {
            if let Ok(e) = res {
                if e.file_type().map(|t| t.is_file()).unwrap_or(false) {
                    out.lock().push(e.into_path());
                }
            }
            ignore::WalkState::Continue
        })
    });
    let mut v = std::mem::take(&mut *out.lock());
    v.sort();
    v
}

impl BaseTree {
    pub fn index(root: &Path, memo: &HashMemo) -> Result<Arc<BaseTree>> {
        let root = root.canonicalize().with_context(|| format!("canonicalize {}", root.display()))?;
        let root = strip_verbatim(&root);
        let paths = walk_files(&root);
        let recs: Vec<(String, FileRec)> = paths
            .par_iter()
            .filter_map(|p| {
                let rel = rel_string(&root, p)?;
                let (hash, size) = memo.hash_file(p).ok()?;
                Some((rel, FileRec { hash, size }))
            })
            .collect();
        let files: BTreeMap<String, FileRec> = recs.into_iter().collect();
        let id = tree_id(files.iter().map(|(k, v)| (k.as_str(), &v.hash)));
        Ok(Arc::new(BaseTree { root, files, id, origin: Mutex::new(None) }))
    }

    pub fn read(&self, rel: &str) -> std::io::Result<Vec<u8>> {
        std::fs::read(self.root.join(rel))
    }
}

pub fn tree_id<'a>(it: impl Iterator<Item = (&'a str, &'a Hash)>) -> Hash {
    let mut h = blake3::Hasher::new();
    for (k, v) in it {
        h.update(k.as_bytes());
        h.update(&[0]);
        h.update(v);
    }
    *h.finalize().as_bytes()
}

/// Remove the `\\?\` prefix Windows canonicalize adds; tools such as cargo
/// and many test suites choke on verbatim paths.
pub fn strip_verbatim(p: &Path) -> PathBuf {
    let s = p.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        p.to_path_buf()
    }
}

#[derive(Clone, Debug)]
pub enum OverlayEntry {
    File { data: Arc<Vec<u8>>, hash: Hash },
    Deleted,
}

impl OverlayEntry {
    pub fn file(data: Vec<u8>) -> OverlayEntry {
        let hash = hash_bytes(&data);
        OverlayEntry::File { data: Arc::new(data), hash }
    }
}

/// A base tree plus an agent's edits. Cheap to clone and to compare.
#[derive(Clone, Debug)]
pub struct WorkspaceState {
    pub base: Arc<BaseTree>,
    pub overlay: Arc<BTreeMap<String, OverlayEntry>>,
}

impl WorkspaceState {
    pub fn new(base: Arc<BaseTree>) -> WorkspaceState {
        WorkspaceState { base, overlay: Arc::new(BTreeMap::new()) }
    }

    pub fn with_file(&self, rel: &str, data: Vec<u8>) -> WorkspaceState {
        let mut o = (*self.overlay).clone();
        let entry = OverlayEntry::file(data);
        // Writing back the base content is a revert, not an edit.
        if let (OverlayEntry::File { hash, .. }, Some(b)) = (&entry, self.base.files.get(rel)) {
            if *hash == b.hash {
                o.remove(rel);
                return WorkspaceState { base: self.base.clone(), overlay: Arc::new(o) };
            }
        }
        o.insert(rel.to_string(), entry);
        WorkspaceState { base: self.base.clone(), overlay: Arc::new(o) }
    }

    pub fn with_deleted(&self, rel: &str) -> WorkspaceState {
        let mut o = (*self.overlay).clone();
        if self.base.files.contains_key(rel) {
            o.insert(rel.to_string(), OverlayEntry::Deleted);
        } else {
            o.remove(rel);
        }
        WorkspaceState { base: self.base.clone(), overlay: Arc::new(o) }
    }

    pub fn hash_of(&self, rel: &str) -> Option<Hash> {
        match self.overlay.get(rel) {
            Some(OverlayEntry::File { hash, .. }) => Some(*hash),
            Some(OverlayEntry::Deleted) => None,
            None => self.base.files.get(rel).map(|f| f.hash),
        }
    }

    pub fn exists(&self, rel: &str) -> bool {
        self.hash_of(rel).is_some()
    }

    pub fn read(&self, rel: &str) -> std::io::Result<Vec<u8>> {
        match self.overlay.get(rel) {
            Some(OverlayEntry::File { data, .. }) => Ok((**data).clone()),
            Some(OverlayEntry::Deleted) => Err(std::io::Error::new(std::io::ErrorKind::NotFound, "deleted in overlay")),
            None => {
                if self.base.files.contains_key(rel) {
                    self.base.read(rel)
                } else {
                    Err(std::io::Error::new(std::io::ErrorKind::NotFound, format!("{rel} not found")))
                }
            }
        }
    }

    /// Every live path with its content hash, in sorted order.
    pub fn files(&self) -> Vec<(String, Hash)> {
        let mut out: Vec<(String, Hash)> = Vec::with_capacity(self.base.files.len() + self.overlay.len());
        for (k, v) in self.base.files.iter() {
            if !self.overlay.contains_key(k) {
                out.push((k.clone(), v.hash));
            }
        }
        for (k, v) in self.overlay.iter() {
            if let OverlayEntry::File { hash, .. } = v {
                out.push((k.clone(), *hash));
            }
        }
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    /// Paths whose content differs from the base.
    pub fn changed(&self) -> Vec<String> {
        self.overlay.keys().cloned().collect()
    }

    /// Identity of the full state (base id + overlay).
    pub fn id(&self) -> Hash {
        let mut h = blake3::Hasher::new();
        h.update(&self.base.id);
        for (k, v) in self.overlay.iter() {
            h.update(k.as_bytes());
            match v {
                OverlayEntry::File { hash, .. } => {
                    h.update(&[1]);
                    h.update(hash);
                }
                OverlayEntry::Deleted => {
                    h.update(&[2]);
                }
            }
        }
        *h.finalize().as_bytes()
    }

    /// The overlay's bytes for a path, if the agent wrote it.
    pub fn overlay_bytes(&self, rel: &str) -> Option<Arc<Vec<u8>>> {
        match self.overlay.get(rel) {
            Some(OverlayEntry::File { data, .. }) => Some(data.clone()),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlay_edit_revert_and_ids() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), b"one").unwrap();
        std::fs::create_dir_all(dir.path().join("target")).unwrap();
        std::fs::write(dir.path().join("target/junk"), b"x").unwrap();
        let memo = HashMemo::default();
        let base = BaseTree::index(dir.path(), &memo).unwrap();
        assert_eq!(base.files.len(), 1, "target/ must be skipped");
        let s0 = WorkspaceState::new(base.clone());
        let s1 = s0.with_file("a.txt", b"two".to_vec());
        assert_ne!(s0.id(), s1.id());
        assert_eq!(s1.read("a.txt").unwrap(), b"two");
        let s2 = s1.with_file("a.txt", b"one".to_vec());
        assert_eq!(s0.id(), s2.id(), "writing base content back is a revert");
        let s3 = s0.with_file("b.txt", b"new".to_vec()).with_deleted("a.txt");
        assert!(!s3.exists("a.txt"));
        assert_eq!(s3.files().len(), 1);
    }
}
