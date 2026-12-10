//! Fast workspace materialisation: copy-on-write clones of unchanged base
//! files (APFS clonefile, btrfs/XFS FICLONE, ReFS block cloning), with a plain
//! copy fallback. Never hard-links: an edit in a workspace must not write
//! through to the source repo.

use crate::tree::{OverlayEntry, WorkspaceState};
use std::io;
use std::path::Path;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloneKind {
    /// Copy-on-write clone: no data was duplicated.
    Cloned,
    /// Filesystem cannot clone; bytes were copied.
    Copied,
}

/// Clone `src` to `dst` (replacing `dst`), falling back to a normal copy.
pub fn clone_file(src: &Path, dst: &Path) -> io::Result<CloneKind> {
    // reflink_copy refuses to overwrite on some platforms; remove first. This
    // also guarantees a pre-existing link at dst is never written through.
    match std::fs::remove_file(dst) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let kind = match reflink_copy::reflink(src, dst) {
        Ok(()) => CloneKind::Cloned,
        Err(_) => {
            let _ = std::fs::remove_file(dst);
            std::fs::copy(src, dst)?;
            CloneKind::Copied
        }
    };
    // A copy may carry the source's old mtime; build tools (cargo) trust
    // mtimes, so a changed file with an old stamp would look up to date.
    if let Ok(f) = std::fs::OpenOptions::new().write(true).open(dst) {
        let _ = f.set_modified(std::time::SystemTime::now());
    }
    Ok(kind)
}

#[derive(Clone, Copy, Debug, Default)]
pub struct CopyStats {
    pub cloned: usize,
    pub copied: usize,
    pub written: usize,
    pub elapsed: Duration,
}

impl CopyStats {
    pub fn log(&self, what: &str) {
        tracing::info!(
            target: "throng::fastcopy",
            what,
            cloned = self.cloned,
            copied = self.copied,
            written = self.written,
            elapsed_ms = self.elapsed.as_millis() as u64,
            "workspace materialized"
        );
    }
}

/// Materialise `files` (relative paths) under `dst`. Files unchanged from the
/// base tree at `base_root` are cloned from it; overlay files are written from
/// memory. Paths absent from `files` or deleted in the overlay are skipped.
pub fn clone_tree(base_root: &Path, dst: &Path, state: &WorkspaceState, files: &[String]) -> io::Result<CopyStats> {
    let t = Instant::now();
    let mut st = CopyStats::default();
    for rel in files {
        let out = dst.join(rel);
        if let Some(p) = out.parent() {
            std::fs::create_dir_all(p)?;
        }
        match state.overlay.get(rel) {
            Some(OverlayEntry::Deleted) => continue,
            Some(OverlayEntry::File { data, .. }) => {
                let _ = std::fs::remove_file(&out);
                std::fs::write(&out, data.as_slice())?;
                st.written += 1;
            }
            None => match clone_file(&base_root.join(rel), &out)? {
                CloneKind::Cloned => st.cloned += 1,
                CloneKind::Copied => st.copied += 1,
            },
        }
    }
    st.elapsed = t.elapsed();
    Ok(st)
}
