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

/// Directory names that are never part of a source snapshot, tracked or not:
/// version-control metadata, and throng's own per-project folder (its config
/// sets the sandbox policy, so no change may carry it).
pub const SKIP_DIRS: &[&str] = &[".git", ".throng", ".hg", ".svn"];

/// Build-output folders, each with the manifests that make it its
/// ecosystem's output: `target/` beside a `Cargo.toml` (Maven's `pom.xml`,
/// sbt's `build.sbt`), `node_modules/` beside a `package.json`. A folder of
/// that name with no such manifest beside it is source: Sphinx keeps the
/// fixture package its autodoc tests import in
/// `tests/roots/test-ext-autodoc/target/`. See [`is_build_output`].
pub const BUILD_OUTPUT_DIRS: &[(&str, &[&str])] = &[("target", &["Cargo.toml", "pom.xml", "build.sbt"]), ("node_modules", &["package.json"])];

/// Is `dir` the build output of the ecosystem whose manifest sits beside it
/// ([`BUILD_OUTPUT_DIRS`])? A snapshot leaves such a folder out, except the
/// files in it that git tracks ([`walk_files`]).
pub fn is_build_output(dir: &Path) -> bool {
    let (Some(name), Some(parent)) = (dir.file_name().and_then(|n| n.to_str()), dir.parent()) else { return false };
    BUILD_OUTPUT_DIRS.iter().any(|(n, manifests)| *n == name && manifests.iter().any(|m| parent.join(m).is_file()))
}

/// Is `name` one of the [`BUILD_OUTPUT_DIRS`] names, whatever sits beside it?
pub fn is_build_output_name(name: &str) -> bool {
    BUILD_OUTPUT_DIRS.iter().any(|(n, _)| *n == name)
}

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

/// The files a snapshot of `root` holds: [`walk_rules`], plus every file git
/// tracks under `root` that those rules leave out (a tracked file .gitignore
/// matches, a tracked fixture inside a `node_modules/` or `target/` folder).
/// Files git tracks are never dropped, except under [`SKIP_DIRS`]. Symbolic
/// links stay out, as in the walk. Sorted.
pub fn walk_files(root: &Path) -> Vec<PathBuf> {
    let mut v = walk_rules(root);
    let tracked = git_tracked(root);
    if tracked.is_empty() {
        return v;
    }
    // Windows and macOS name one file in any letter case; git may list the
    // case its index holds while the disk has another.
    let key = |rel: &str| if cfg!(any(windows, target_os = "macos")) { rel.to_lowercase() } else { rel.to_string() };
    let have: std::collections::HashSet<String> = v.iter().filter_map(|p| rel_string(root, p)).map(|r| key(&r)).collect();
    for rel in tracked {
        if rel.split('/').any(|c| SKIP_DIRS.contains(&c)) || have.contains(&key(&rel)) {
            continue;
        }
        let p = root.join(rel.replace('/', std::path::MAIN_SEPARATOR_STR));
        if std::fs::symlink_metadata(&p).map(|m| m.is_file()).unwrap_or(false) {
            v.push(p);
        }
    }
    v.sort();
    v.dedup();
    v
}

/// Files git tracks under `root`, as `/`-separated paths relative to it.
/// Empty when `root` is not inside a git work tree, or git is missing or
/// will not read the repository. The call runs no fsmonitor hook and ignores
/// `GIT_DIR`-style variables that would point it at another repository.
pub fn git_tracked(root: &Path) -> Vec<String> {
    if !root.ancestors().any(|a| a.join(".git").exists()) {
        return vec![];
    }
    let mut c = std::process::Command::new("git");
    c.args(["-c", "core.fsmonitor=false", "ls-files", "-z", "--cached"]).current_dir(root).env("GIT_TERMINAL_PROMPT", "0").stdin(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    for v in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_COMMON_DIR"] {
        c.env_remove(v);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000);
    }
    match c.output() {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).split('\0').filter(|s| !s.is_empty()).map(String::from).collect(),
        _ => vec![],
    }
}

/// Walk a directory by the snapshot rules alone, in parallel: honour
/// .gitignore, never enter [`SKIP_DIRS`], and leave out the build output of
/// the ecosystem whose manifest sits beside it ([`is_build_output`]). Files
/// git tracks are added by [`walk_files`], not here: a folder with no git
/// (a build slot) sees only these rules.
pub fn walk_rules(root: &Path) -> Vec<PathBuf> {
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
            !(e.file_type().map(|t| t.is_dir()).unwrap_or(false) && (SKIP_DIRS.contains(&name.as_ref()) || (is_build_output_name(&name) && is_build_output(e.path()))))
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

/// First field of a snapshot manifest ([`write_manifest`]).
const MANIFEST_MAGIC: &str = "throng-snapshot-files/1";

/// The file beside a snapshot folder that lists exactly the files the
/// snapshot holds: `<folder>.throng-files` next to `<folder>`.
pub fn manifest_path(root: &Path) -> Option<PathBuf> {
    let name = root.file_name()?.to_string_lossy().to_string();
    Some(root.with_file_name(format!("{name}.throng-files")))
}

/// The folder a manifest names, spelled one way for every spelling of it.
fn manifest_key(root: &Path) -> String {
    let r = root.canonicalize().map(|c| strip_verbatim(&c)).unwrap_or_else(|_| root.to_path_buf());
    r.to_string_lossy().replace('\\', "/").to_lowercase()
}

/// Record the files of the snapshot folder `root` (paths relative to it).
/// A snapshot has no `.git`, so a walk of it could not tell a tracked fixture
/// in a `target/` folder or a tracked file .gitignore matches from build
/// output; [`BaseTree::index`] reads this list instead of walking. The list
/// names its folder, so it never applies to another one.
pub fn write_manifest<'a>(root: &Path, files: impl IntoIterator<Item = &'a str>) -> std::io::Result<()> {
    let p = manifest_path(root).ok_or_else(|| std::io::Error::other("a snapshot folder needs a name"))?;
    let mut s = format!("{MANIFEST_MAGIC}\0{}\0", manifest_key(root));
    for f in files {
        s.push_str(f);
        s.push('\0');
    }
    let tmp = p.with_file_name(format!("{}.tmp", p.file_name().unwrap_or_default().to_string_lossy()));
    std::fs::write(&tmp, s)?;
    std::fs::rename(&tmp, &p)
}

/// Remove the manifest of `root`, so an update that stops part way leaves
/// the folder to be walked, never described by an old list.
pub fn remove_manifest(root: &Path) {
    if let Some(p) = manifest_path(root) {
        let _ = std::fs::remove_file(p);
    }
}

/// The files [`write_manifest`] recorded for `root`, when its manifest is
/// there and names this folder.
fn read_manifest(root: &Path) -> Option<Vec<String>> {
    let t = std::fs::read_to_string(manifest_path(root)?).ok()?;
    let mut it = t.split('\0');
    if it.next()? != MANIFEST_MAGIC || it.next()? != manifest_key(root) {
        return None;
    }
    Some(it.filter(|s| !s.is_empty()).map(String::from).collect())
}

impl BaseTree {
    /// Hash the files of `root`: the ones its manifest lists when it is a
    /// snapshot folder ([`write_manifest`]), else the ones [`walk_files`] finds.
    pub fn index(root: &Path, memo: &HashMemo) -> Result<Arc<BaseTree>> {
        let root = root.canonicalize().with_context(|| format!("canonicalize {}", root.display()))?;
        let root = strip_verbatim(&root);
        let paths = match read_manifest(&root) {
            Some(list) => list
                .into_iter()
                .filter(|rel| !rel.is_empty() && Path::new(rel).components().all(|c| matches!(c, std::path::Component::Normal(_))))
                .map(|rel| root.join(rel.replace('/', std::path::MAIN_SEPARATOR_STR)))
                .filter(|p| std::fs::symlink_metadata(p).map(|m| m.is_file()).unwrap_or(false))
                .collect(),
            None => walk_files(&root),
        };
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

    fn write(root: &Path, rel: &str, s: &str) {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, s).unwrap();
    }

    fn rels(root: &Path) -> Vec<String> {
        let root = strip_verbatim(&root.canonicalize().unwrap());
        walk_files(&root).iter().filter_map(|p| rel_string(&root, p)).collect()
    }

    #[test]
    fn overlay_edit_revert_and_ids() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), b"one").unwrap();
        std::fs::write(dir.path().join("Cargo.toml"), b"[package]\nname = \"x\"\n").unwrap();
        std::fs::create_dir_all(dir.path().join("target")).unwrap();
        std::fs::write(dir.path().join("target/junk"), b"x").unwrap();
        let memo = HashMemo::default();
        let base = BaseTree::index(dir.path(), &memo).unwrap();
        assert_eq!(base.files.keys().collect::<Vec<_>>(), ["Cargo.toml", "a.txt"], "target/ beside Cargo.toml must be skipped");
        let s0 = WorkspaceState::new(base.clone());
        let s1 = s0.with_file("a.txt", b"two".to_vec());
        assert_ne!(s0.id(), s1.id());
        assert_eq!(s1.read("a.txt").unwrap(), b"two");
        let s2 = s1.with_file("a.txt", b"one".to_vec());
        assert_eq!(s0.id(), s2.id(), "writing base content back is a revert");
        let s3 = s0.with_file("b.txt", b"new".to_vec()).with_deleted("a.txt");
        assert!(!s3.exists("a.txt"));
        assert_eq!(s3.files().len(), 2);
    }

    /// Sphinx keeps the package its autodoc tests import in
    /// `tests/roots/test-ext-autodoc/target/`. A Cargo-style "skip every
    /// target/" rule dropped it from the snapshot and every slot, and 16 of
    /// 17 autodoc tests failed with "No module named 'target'" (v1 dev task
    /// sphinx-8035). Build output is left out only beside its manifest.
    #[test]
    fn build_output_folders_are_left_out_only_beside_their_manifest() {
        let dir = tempfile::tempdir().unwrap();
        let r = dir.path();
        write(r, "setup.py", "from setuptools import setup\n");
        write(r, "tests/roots/test-ext-autodoc/conf.py", "extensions = ['sphinx.ext.autodoc']\n");
        write(r, "tests/roots/test-ext-autodoc/target/__init__.py", "FIXTURE = 1\n");
        write(r, "tests/js/fixtures/node_modules/dep/index.js", "module.exports = 1;\n");
        write(r, "tools/fast/Cargo.toml", "[package]\nname = \"fast\"\n");
        write(r, "tools/fast/src/lib.rs", "pub fn f() {}\n");
        write(r, "tools/fast/target/debug/junk.rlib", "build output");
        write(r, "web/package.json", "{}");
        write(r, "web/index.js", "1;\n");
        write(r, "web/node_modules/left/index.js", "installed");
        write(r, "java/pom.xml", "<project/>");
        write(r, "java/target/classes/A.class", "bytes");
        let got = rels(r);
        for keep in ["setup.py", "tests/roots/test-ext-autodoc/target/__init__.py", "tests/js/fixtures/node_modules/dep/index.js", "tools/fast/src/lib.rs", "web/index.js", "java/pom.xml"] {
            assert!(got.iter().any(|g| g == keep), "{keep} must be in the snapshot: {got:?}");
        }
        for out in ["tools/fast/target/", "web/node_modules/", "java/target/"] {
            assert!(!got.iter().any(|g| g.starts_with(out)), "{out} is build output: {got:?}");
        }
        assert!(is_build_output(&r.join("tools/fast/target")) && !is_build_output(&r.join("tests/roots/test-ext-autodoc/target")));
    }

    /// A file git tracks is part of the source even where .gitignore or the
    /// build-output rule would leave it out: a fixture force-added under an
    /// ignored pattern, a tracked file inside a Cargo `target/` folder.
    #[test]
    fn files_git_tracks_are_never_dropped() {
        let git = |dir: &Path, args: &[&str]| std::process::Command::new("git").args(args).current_dir(dir).output().map(|o| o.status.success()).unwrap_or(false);
        let dir = tempfile::tempdir().unwrap();
        let r = dir.path();
        if !git(r, &["init", "-q"]) {
            assert!(std::env::var_os("CI").is_none(), "CI must have git");
            return;
        }
        write(r, ".gitignore", "*.log\n/target/\n");
        write(r, "Cargo.toml", "[package]\nname = \"x\"\n");
        write(r, "src/lib.rs", "pub fn f() {}\n");
        write(r, "tests/data/expected.log", "tracked fixture\n");
        write(r, "target/pinned/schema.json", "{}\n");
        write(r, "debug.log", "untracked noise\n");
        write(r, "target/debug/junk.rlib", "build output");
        assert!(git(r, &["add", ".gitignore", "Cargo.toml", "src/lib.rs"]));
        assert!(git(r, &["add", "-f", "tests/data/expected.log", "target/pinned/schema.json"]));
        let got = rels(r);
        for keep in ["tests/data/expected.log", "target/pinned/schema.json", "src/lib.rs", "Cargo.toml", ".gitignore"] {
            assert!(got.iter().any(|g| g == keep), "{keep} is tracked: {got:?}");
        }
        assert!(!got.iter().any(|g| g == "debug.log" || g == "target/debug/junk.rlib"), "untracked ignored files stay out: {got:?}");
        assert!(!got.iter().any(|g| g.starts_with(".git/")), "{got:?}");
        // A folder without git sees only the rules.
        assert!(!walk_rules(r).iter().any(|p| p.ends_with("expected.log")));
    }

    /// A snapshot folder is indexed from its manifest: exactly the files it
    /// lists, even the ones a walk of a git-less copy would leave out. A
    /// manifest that names another folder is not used.
    #[test]
    fn a_snapshot_is_indexed_from_its_manifest() {
        let parent = tempfile::tempdir().unwrap();
        let snap = parent.path().join("repo");
        write(&snap, ".gitignore", "*.log\n");
        write(&snap, "tests/data/expected.log", "tracked fixture\n");
        write(&snap, "a.py", "x = 1\n");
        write(&snap, "stale.py", "left from an old copy\n");
        let memo = HashMemo::default();
        assert_eq!(BaseTree::index(&snap, &memo).unwrap().files.keys().collect::<Vec<_>>(), [".gitignore", "a.py", "stale.py"], "walked without a manifest");
        write_manifest(&snap, [".gitignore", "a.py", "tests/data/expected.log", "gone.py", "../outside.py"]).unwrap();
        let base = BaseTree::index(&snap, &memo).unwrap();
        assert_eq!(base.files.keys().collect::<Vec<_>>(), [".gitignore", "a.py", "tests/data/expected.log"], "the listed files that exist, inside the folder");
        // The same list under another folder's name is ignored.
        let other = parent.path().join("other");
        write(&other, "b.py", "y = 2\n");
        std::fs::copy(manifest_path(&snap).unwrap(), manifest_path(&other).unwrap()).unwrap();
        assert_eq!(BaseTree::index(&other, &memo).unwrap().files.keys().collect::<Vec<_>>(), ["b.py"]);
        remove_manifest(&snap);
        assert!(BaseTree::index(&snap, &memo).unwrap().files.contains_key("stale.py"));
    }
}
