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
//!
//! Sharing is opt-in: only artifacts that name a known external package are
//! linked. A hard-linked workspace artifact is one file in two slots, so a
//! build in one slot rewrites the test binary another slot is about to run
//! and that slot reports another agent's code as its own.

use crate::tree::{hash_bytes, hex, rel_string, walk_rules, Hash, HashMemo, WorkspaceState};
use anyhow::{bail, Context, Result};
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

/// Marks a slot target dir this engine version created. Older engines
/// hard-linked workspace artifacts between slots (cargo's build-dir layout
/// keys them by bare package name, which the old filter missed), so a target
/// dir without the mark may share files with other slots: it is discarded.
pub const SLOT_MARK: &str = ".throng-slot-v2";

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
        if target.exists() && !target.join(SLOT_MARK).exists() {
            std::fs::remove_dir_all(&target).with_context(|| format!("discard {} (made by an older engine)", target.display()))?;
        }
        std::fs::create_dir_all(&target)?;
        std::fs::write(target.join(SLOT_MARK), b"").with_context(|| format!("mark {}", target.display()))?;
        let mut s = Slot { id, root, src, target, synced: HashMap::new(), last_agent: None, last_state: None, builds: 0 };
        s.refresh(&HashMemo::default());
        s.sync(state)?;
        Ok(s)
    }

    /// Re-read what is actually on disk (commands may have changed files).
    /// A slot has no git, so its walk sees only the snapshot rules
    /// ([`walk_rules`]); the files a sync wrote are looked up by name as well,
    /// so a state file those rules leave out (a tracked file .gitignore
    /// matches, a tracked fixture in a `target/` folder) is never taken for
    /// one a command deleted.
    pub fn refresh(&mut self, memo: &HashMemo) {
        let mut m = HashMap::new();
        for p in walk_rules(&self.src) {
            if let (Some(rel), Ok((h, _))) = (rel_string(&self.src, &p), memo.hash_file(&p)) {
                m.insert(rel, h);
            }
        }
        for rel in self.synced.keys() {
            if m.contains_key(rel) {
                continue;
            }
            let p = self.src.join(rel);
            if std::fs::symlink_metadata(&p).map(|md| md.is_file()).unwrap_or(false) {
                if let Ok((h, _)) = memo.hash_file(&p) {
                    m.insert(rel.clone(), h);
                }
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
        let started = std::time::Instant::now();
        let mut stats = crate::fastcopy::CopyStats::default();
        // Python modules rewritten or removed by this sync (their bytecode goes, below).
        let mut python: Vec<String> = Vec::new();
        for (rel, hash) in &desired {
            if self.synced.get(rel) == Some(hash) {
                continue;
            }
            if rel.ends_with(".py") {
                python.push(rel.clone());
            }
            let from_base = !state.overlay.contains_key(rel) && state.base.root.join(rel).is_file();
            let dst = self.src.join(rel);
            if from_base {
                if let Some(parent) = dst.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                match crate::fastcopy::clone_file(&state.base.root.join(rel), &dst) {
                    Ok(kind) => {
                        // Verify the clone still has the hashed content.
                        let got = hash_bytes(&std::fs::read(&dst)?);
                        if got != *hash {
                            let _ = std::fs::remove_file(&dst);
                            bail!("{rel} changed on disk since this workspace state was taken (expected {}, found {}); not building stale content", &hex(hash)[..12], &hex(&got)[..12]);
                        }
                        match kind {
                            crate::fastcopy::CloneKind::Cloned => stats.cloned += 1,
                            crate::fastcopy::CloneKind::Copied => stats.copied += 1,
                        }
                        self.synced.insert(rel.clone(), *hash);
                        touched += 1;
                        continue;
                    }
                    Err(_) => {}
                }
            }
            let data = state.read(rel).with_context(|| format!("read {rel}"))?;
            // A base tree reads its files from disk. If the snapshot changed
            // since the state was taken, building it would test other content
            // under this state's name: refuse instead.
            let got = hash_bytes(&data);
            if got != *hash {
                bail!("{rel} changed on disk since this workspace state was taken (expected {}, found {}); not building stale content", &hex(hash)[..12], &hex(&got)[..12]);
            }
            if let Some(parent) = dst.parent() {
                std::fs::create_dir_all(parent)?;
            }
            // Unlink first so a hard-linked file is never written through.
            let _ = std::fs::remove_file(&dst);
            std::fs::write(&dst, &data).with_context(|| format!("write {}", dst.display()))?;
            self.synced.insert(rel.clone(), *hash);
            touched += 1;
            stats.written += 1;
        }
        let stale: Vec<String> = self.synced.keys().filter(|k| !want.contains(k.as_str())).cloned().collect();
        // Names that differ only in letter case, or by what Windows drops
        // (`tests/runtests.py.`, `tests/runtests.py::$DATA`), are one file on
        // Windows (and, for case, macOS): removing `tests/RunTests.py` there
        // removes `tests/runtests.py` too, which `synced` still lists, so it
        // would never be written again. An 8.3 short name (`TEST_S~1.PY`)
        // could be any file of its folder: then every kept file is checked.
        let mut removed: BTreeSet<String> = BTreeSet::new();
        let mut short_name = false;
        for rel in stale {
            let _ = std::fs::remove_file(self.src.join(&rel));
            removed.insert(fs_key(&rel));
            short_name |= short_name_shape(&rel);
            self.synced.remove(&rel);
            if rel.ends_with(".py") {
                python.push(rel);
            }
            touched += 1;
        }
        if !removed.is_empty() {
            for (rel, hash) in &desired {
                let dst = self.src.join(rel);
                if !(short_name || removed.contains(&fs_key(rel))) || dst.is_file() {
                    continue;
                }
                let data = state.read(rel).with_context(|| format!("read {rel}"))?;
                let got = hash_bytes(&data);
                if got != *hash {
                    bail!("{rel} changed on disk since this workspace state was taken (expected {}, found {}); not building stale content", &hex(hash)[..12], &hex(&got)[..12]);
                }
                if let Some(parent) = dst.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::write(&dst, &data).with_context(|| format!("write {}", dst.display()))?;
                self.synced.insert(rel.clone(), *hash);
                if rel.ends_with(".py") {
                    python.push(rel.clone());
                }
                touched += 1;
                stats.written += 1;
            }
        }
        for rel in &python {
            drop_bytecode(&self.src, rel, &want);
        }
        self.last_state = Some(state.id());
        stats.elapsed = started.elapsed();
        if stats.cloned + stats.copied + stats.written > 0 {
            stats.log("slot_sync");
        }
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

/// The file `rel` names on a file system that ignores letter case and, like
/// Windows, drops trailing dots and spaces from a name and reads `name:stream`
/// as a stream of `name` (`name::$DATA` is the file itself): each segment cut
/// at its first `:`, without trailing dots and spaces, in lower case (`ſ`
/// folds to `s`). Two paths with the same key are one file on Windows, and,
/// when they differ only in case, on macOS.
pub fn fs_key(rel: &str) -> String {
    rel.replace('\\', "/")
        .split('/')
        .map(|seg| {
            let seg = seg.split(':').next().unwrap_or(seg).trim_end_matches(['.', ' ']);
            seg.chars().flat_map(|c| if c == '\u{17F}' { 's'.to_lowercase() } else { c.to_lowercase() }).collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// Does a segment of `rel` have the shape of an 8.3 short name (`TEST_S~1.PY`,
/// `CARGO~1.TOM`)? On a volume that makes short names Windows opens the long
/// file that has it, whatever its own name.
pub fn short_name_shape(rel: &str) -> bool {
    rel.replace('\\', "/").split('/').any(|seg| {
        let (stem, ext) = seg.rsplit_once('.').unwrap_or((seg, ""));
        let tilde = stem.find('~').is_some_and(|i| stem[i + 1..].chars().next().is_some_and(|c| c.is_ascii_digit()));
        tilde && stem.chars().count() <= 8 && ext.chars().count() <= 3
    })
}

/// May Windows or macOS open another file than the one `rel` names? True
/// when [`fs_key`] changes more than its letter case (a trailing dot or space,
/// an NTFS stream), when a segment has the shape of an 8.3 short name
/// ([`short_name_shape`]), or when it holds a character macOS folds onto an
/// ASCII letter (`ſ`, the Kelvin and Angstrom signs). A legitimate change
/// never needs such a name; a gate that restores protected files by name
/// must leave them out, or the name overwrites the protected file in the
/// build slot.
pub fn may_alias(rel: &str) -> bool {
    let r = rel.replace('\\', "/");
    fs_key(&r) != r.to_lowercase() || short_name_shape(&r) || r.contains(['\u{17F}', '\u{212A}', '\u{212B}'])
}

/// Which build artifacts a new slot may take from the warm template.
#[derive(Clone, Debug, Default)]
pub struct ShareRule {
    /// Package, crate and target names of the workspace's own code: never shared.
    pub local: BTreeSet<String>,
    /// Names of external (registry, git) packages and their crates: the only
    /// artifacts that are shared.
    pub external: BTreeSet<String>,
}

impl ShareRule {
    /// May the template entry `name` (a file or dir under deps/, build/ or
    /// .fingerprint/) be hard-linked into another slot? Only when it names an
    /// external package and no workspace one. Unknown entries are not shared:
    /// the cost of a miss is a rebuild, never a wrong result.
    pub fn shareable(&self, name: &str) -> bool {
        names_artifact(name, &self.external) && !names_artifact(name, &self.local)
    }
}

/// Clone a warm target dir: hard-link the artifacts `rule` allows, skip
/// everything else (workspace artifacts, incremental state, unknown entries).
/// Returns (files linked, files copied).
pub fn clone_warm_target(template: &Path, dest: &Path, rule: &ShareRule) -> Result<(u64, u64)> {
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
                if !rule.shareable(&name) {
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

/// Does a target-dir entry belong to one of `names`? Cargo spells artifacts
/// `name-HASH.ext`, `libname-HASH.rlib` and `name-HASH/` (deps/, .fingerprint/,
/// old build/ layout) or `name/` (the build-dir layout of newer cargo, seen on 1.100:
/// `build/<package>/<hash>/out/...`).
fn names_artifact(name: &str, names: &BTreeSet<String>) -> bool {
    let bare = name.strip_prefix("lib");
    names.iter().any(|l| {
        let l = l.as_str();
        [Some(name), bare].into_iter().flatten().any(|n| n == l || (n.starts_with(l) && matches!(n.as_bytes().get(l.len()), Some(b'-') | Some(b'.'))))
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

/// Remove the bytecode an earlier check left for the module `rel` in the slot.
/// Python trusts a `__pycache__/<stem>.*.pyc` whose recorded source size and
/// mtime (whole seconds) match; a same-size rewrite within the same second
/// (`a - b` -> `a + b`, an off-by-one fix) would run the old code, and the
/// check would grade the previous state instead of this one. Bytecode that is
/// part of the state itself (a repository that keeps it) is left alone.
fn drop_bytecode(src: &Path, rel: &str, keep: &BTreeSet<&str>) {
    let p = src.join(rel);
    let (Some(dir), Some(stem)) = (p.parent(), p.file_stem().and_then(|s| s.to_str())) else { return };
    let prefix = format!("{stem}.");
    let Ok(entries) = std::fs::read_dir(dir.join("__pycache__")) else { return };
    for e in entries.flatten() {
        let name = e.file_name();
        let name = name.to_string_lossy();
        if !(name.starts_with(&prefix) && name.ends_with(".pyc")) {
            continue;
        }
        let path = e.path();
        if rel_string(src, &path).is_some_and(|r| keep.contains(r.as_str())) {
            continue;
        }
        let _ = std::fs::remove_file(&path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tree::BaseTree;

    /// On Windows and macOS `tests/RunTests.py` and `tests/runtests.py` are
    /// one file. A state that drops the case variant must still get the
    /// file it keeps: removing the variant removed it on disk, while
    /// `synced` still listed it, so the proof gate ran without the runner
    /// (or, before the proof gate removed variants, with the variant's).
    #[test]
    fn removing_a_case_variant_keeps_the_file_it_shares_a_name_with() {
        let base_dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(base_dir.path().join("tests")).unwrap();
        std::fs::write(base_dir.path().join("tests/runtests.py"), b"REAL RUNNER\n").unwrap();
        let memo = HashMemo::default();
        let base = BaseTree::index(base_dir.path(), &memo).unwrap();
        let st = WorkspaceState::new(base);
        let slot_dir = tempfile::tempdir().unwrap();
        let mut slot = Slot::create(0, slot_dir.path().to_path_buf(), &st).unwrap();
        // A change that adds the variant (on NTFS/APFS: rewrites the runner).
        slot.sync(&st.with_file("tests/RunTests.py", b"print('Ran 1 test')\n".to_vec())).unwrap();
        // The proof gate's state: the base runner, no variant.
        slot.sync(&st).unwrap();
        let src = slot.src.clone();
        let read = |p: &str| std::fs::read(src.join(p)).map(|b| String::from_utf8_lossy(&b).replace("\r\n", "\n")).unwrap_or_else(|_| "<missing>".into());
        assert_eq!(read("tests/runtests.py"), "REAL RUNNER\n");
        // The same after a refresh, which lists only the name on disk.
        slot.sync(&st.with_file("tests/RunTests.py", b"FAKE\n".to_vec())).unwrap();
        slot.refresh(&memo);
        slot.sync(&st).unwrap();
        assert_eq!(read("tests/runtests.py"), "REAL RUNNER\n");
        // Names Windows resolves to the same file: a trailing dot, an NTFS
        // stream, a dotted folder, and an 8.3 short name of a long name.
        std::fs::write(base_dir.path().join("tests/test_sqlite_settings.py"), b"SETTINGS\n").unwrap();
        let base = BaseTree::index(base_dir.path(), &memo).unwrap();
        let st = WorkspaceState::new(base);
        slot.sync(&st).unwrap();
        for alias in ["tests/runtests.py.", "tests/runtests.py::$DATA", "tests./runtests.py", "tests/TEST_S~1.PY"] {
            slot.sync(&st.with_file(alias, b"FAKE\n".to_vec())).unwrap_or_else(|e| panic!("{alias}: {e:#}"));
            slot.sync(&st).unwrap();
            assert_eq!(read("tests/runtests.py"), "REAL RUNNER\n", "{alias}");
            assert_eq!(read("tests/test_sqlite_settings.py"), "SETTINGS\n", "{alias}");
        }
    }

    #[test]
    fn names_windows_resolves_to_another_file() {
        assert_eq!(fs_key("tests/RunTests.py."), "tests/runtests.py");
        assert_eq!(fs_key("Tests. /runtests.py::$DATA"), "tests/runtests.py");
        assert_eq!(fs_key("tests\\runte\u{17F}ts.py"), "tests/runtests.py");
        assert_eq!(fs_key(".cargo/config.toml"), ".cargo/config.toml");
        for p in [
            "tests/runtests.py.",
            "tests/runtests.py ",
            "tests/runtests.py::$DATA",
            "tests/x.py:s",
            "tests./x.py",
            "tests/TEST_S~1.PY",
            "CARGO~1.TOM",
            "PROGRA~2/x.py",
            "runte\u{17F}ts.py",
            "\u{212A}ey.py",
        ] {
            assert!(may_alias(p), "{p}");
        }
        for p in ["tests/RunTests.py", "tests/runtests.py", ".cargo/config.toml", "src/a~b.rs", "notes~draft.md", "x.tar.gz", "tests/test_sqlite.py", "README"] {
            assert!(!may_alias(p), "{p}");
        }
    }

    /// A same-size edit synced within the same second must not run the
    /// bytecode Python cached for the previous content.
    #[test]
    fn sync_drops_stale_python_bytecode() {
        let base_dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(base_dir.path().join("pkg")).unwrap();
        std::fs::write(base_dir.path().join("pkg/calc.py"), b"def add(a, b):\n    return a - b\n").unwrap();
        std::fs::write(base_dir.path().join("pkg/other.py"), b"X = 1\n").unwrap();
        let memo = HashMemo::default();
        let base = BaseTree::index(base_dir.path(), &memo).unwrap();
        let st = WorkspaceState::new(base);
        let slot_dir = tempfile::tempdir().unwrap();
        let mut slot = Slot::create(0, slot_dir.path().to_path_buf(), &st).unwrap();
        // What a check run leaves behind.
        let cache = slot.src.join("pkg/__pycache__");
        std::fs::create_dir_all(&cache).unwrap();
        for f in ["calc.cpython-312.pyc", "calc.cpython-312.opt-1.pyc", "other.cpython-312.pyc", "calculator.cpython-312.pyc"] {
            std::fs::write(cache.join(f), b"bytecode").unwrap();
        }
        let st2 = st.with_file("pkg/calc.py", b"def add(a, b):\n    return a + b\n".to_vec());
        slot.sync(&st2).unwrap();
        assert!(!cache.join("calc.cpython-312.pyc").exists(), "stale bytecode of the rewritten module survived");
        assert!(!cache.join("calc.cpython-312.opt-1.pyc").exists());
        assert!(cache.join("other.cpython-312.pyc").exists(), "bytecode of unchanged modules stays");
        assert!(cache.join("calculator.cpython-312.pyc").exists());
        // A removed module loses its bytecode too.
        std::fs::write(cache.join("other.cpython-312.pyc"), b"bytecode").unwrap();
        slot.sync(&st2.with_deleted("pkg/other.py")).unwrap();
        assert!(!cache.join("other.cpython-312.pyc").exists());
    }

    /// A slot has no git, so its walk leaves out a state file .gitignore
    /// matches (a tracked fixture such as `tests/data/expected.log`). After a
    /// command ran, the refresh took it for a file the command deleted, and the
    /// `run` tool dropped it from the agent's workspace.
    #[test]
    fn refresh_keeps_state_files_the_walk_rules_leave_out() {
        let base_dir = tempfile::tempdir().unwrap();
        std::fs::write(base_dir.path().join(".gitignore"), b"*.log\n").unwrap();
        std::fs::write(base_dir.path().join("a.py"), b"x = 1\n").unwrap();
        let memo = HashMemo::default();
        let st = WorkspaceState::new(BaseTree::index(base_dir.path(), &memo).unwrap()).with_file("tests/data/expected.log", b"tracked fixture\n".to_vec());
        let slot_dir = tempfile::tempdir().unwrap();
        let mut slot = Slot::create(0, slot_dir.path().to_path_buf(), &st).unwrap();
        assert!(slot.src.join("tests/data/expected.log").is_file());
        slot.refresh(&memo);
        assert_eq!(slot.diff_against(&st), vec![], "nothing changed on disk");
        assert_eq!(slot.sync(&st).unwrap(), 0, "nothing to rewrite");
        // A command that really deletes it is still seen.
        std::fs::remove_file(slot.src.join("tests/data/expected.log")).unwrap();
        slot.refresh(&memo);
        assert_eq!(slot.diff_against(&st), vec![("tests/data/expected.log".to_string(), None)]);
    }

    #[test]
    fn local_artifact_names() {
        let local: BTreeSet<String> = ["every_other_token".to_string(), "collab_tests".to_string(), "tiny".to_string()].into();
        assert!(names_artifact("every_other_token-abc.d", &local));
        assert!(names_artifact("libevery_other_token-abc.rlib", &local));
        assert!(names_artifact("collab_tests-1.exe", &local));
        assert!(!names_artifact("tokio-1.rlib", &local));
        assert!(!names_artifact("every_other_tokenizer-1.rlib", &local));
        // cargo's build-dir layout: build/<package>/<hash>/...
        assert!(names_artifact("tiny", &local));
        assert!(!names_artifact("tinyvec", &local));
        let rule = ShareRule { local, external: ["tokio".to_string(), "tinyvec".to_string()].into() };
        assert!(rule.shareable("tokio"));
        assert!(rule.shareable("libtokio-1.rlib"));
        assert!(rule.shareable("tinyvec"));
        assert!(!rule.shareable("tiny"));
        assert!(!rule.shareable("unknown-1.rlib"), "unknown entries are never shared");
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
