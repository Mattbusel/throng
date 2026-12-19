//! Disk GC for the data folder's build slots.
//!
//! Every project the engine verifies gets a folder under `<data>/projects/`
//! (`<id>` for engine instance 0, `<id>-i<N>` for instance N) with its warm
//! build slots: a source copy and a cargo target dir each, often gigabytes.
//! `collect` evicts those folders, least recently used first, until
//! projects/ fits under a cap. It never touches anything outside projects/
//! (sessions, knowledge, vault, runs, cache, instances), and never a project
//! a live engine holds:
//!
//! - an engine holds `projects/<name>.lock` (an exclusive OS lock) for every
//!   project it opened, for the life of its process;
//! - a project folder without a lock file was made by an older throng that
//!   took no project locks: it counts as held while its owner instance
//!   (`<data>/instances/<N>.lock`) is held by a live process.
//!
//! An evicted folder is first renamed into `projects/.trash/` (so no engine
//! ever sees half of it), then deleted. Deleting stops at the deadline; the
//! rest of the trash goes on the next run.

use anyhow::{Context, Result};
use serde::Serialize;
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Default cap on projects/, in GB (10^9 bytes).
pub const DEFAULT_MAX_GB: f64 = 50.0;
/// Bytes in one GB as `--max-gb` and `[gc] max_gb` count them.
pub const GB: f64 = 1e9;
/// Automatic GC measures projects/ at most this often per data folder.
pub const AUTO_INTERVAL: Duration = Duration::from_secs(30 * 60);
/// Default time bound of one automatic GC.
pub const AUTO_SECONDS: u64 = 20;
const TRASH: &str = ".trash";
const STAMP: &str = ".gc-stamp";

/// What to do.
#[derive(Clone, Debug)]
pub struct Options {
    /// Evict until projects/ is at or under this many bytes.
    pub max_bytes: u64,
    /// Report what would be evicted; delete nothing.
    pub dry_run: bool,
    /// Stop measuring and deleting at this instant.
    pub deadline: Option<Instant>,
    /// The engine instance of the calling process. Its own projects are held
    /// through their lock files; the instance lock says nothing about them.
    pub own_instance: Option<usize>,
}

/// One project folder.
#[derive(Clone, Debug, Serialize)]
pub struct Entry {
    pub name: String,
    pub bytes: u64,
    /// Last use, in seconds since the Unix epoch.
    pub last_used: u64,
    /// A live engine holds it: never evicted.
    pub held: bool,
    /// Evicted (or, in a dry run, would be).
    pub evicted: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Report {
    pub projects_dir: PathBuf,
    pub cap_bytes: u64,
    /// projects/ before, including leftover trash.
    pub before_bytes: u64,
    /// projects/ after (in a dry run: after the evictions it lists).
    pub after_bytes: u64,
    pub freed_bytes: u64,
    pub dry_run: bool,
    /// The deadline cut measuring or deleting short.
    pub timed_out: bool,
    /// Trash not yet deleted (the deadline came first).
    pub trash_bytes: u64,
    /// Oldest first.
    pub entries: Vec<Entry>,
}

impl Report {
    pub fn evicted(&self) -> impl Iterator<Item = &Entry> {
        self.entries.iter().filter(|e| e.evicted)
    }
}

/// The cap: THRONG_GC_MAX_GB, else `[gc] max_gb` in the user config, else 50 GB.
pub fn configured_max_gb() -> f64 {
    let env = std::env::var("THRONG_GC_MAX_GB").ok().and_then(|v| v.trim().parse::<f64>().ok());
    env.or_else(|| user_gc_value("max_gb").and_then(|v| v.as_float().or_else(|| v.as_integer().map(|i| i as f64)))).filter(|g| g.is_finite() && *g >= 0.0).unwrap_or(DEFAULT_MAX_GB)
}

/// Automatic GC at session and run start: on unless THRONG_GC is `off` (or
/// `0`, `false`) or the user config says `[gc] auto = false`.
pub fn auto_enabled() -> bool {
    if let Ok(v) = std::env::var("THRONG_GC") {
        let v = v.trim().to_ascii_lowercase();
        if matches!(v.as_str(), "off" | "0" | "false" | "no") {
            return false;
        }
        if !v.is_empty() {
            return true;
        }
    }
    user_gc_value("auto").and_then(|v| v.as_bool()).unwrap_or(true)
}

fn user_gc_value(key: &str) -> Option<toml::Value> {
    let txt = std::fs::read_to_string(crate::remote_cache::user_config_path()).ok()?;
    let v = txt.parse::<toml::Value>().ok()?;
    v.get("gc")?.get(key).cloned()
}

pub fn gb_to_bytes(gb: f64) -> u64 {
    (gb.max(0.0) * GB).round() as u64
}

/// Evict idle project folders, least recently used first, until projects/
/// is at or under `opts.max_bytes`.
pub fn collect(data_dir: &Path, opts: &Options) -> Result<Report> {
    let projects = data_dir.join("projects");
    let mut rep = Report {
        projects_dir: projects.clone(),
        cap_bytes: opts.max_bytes,
        before_bytes: 0,
        after_bytes: 0,
        freed_bytes: 0,
        dry_run: opts.dry_run,
        timed_out: false,
        trash_bytes: 0,
        entries: Vec::new(),
    };
    let rd = match std::fs::read_dir(&projects) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(rep),
        Err(e) => return Err(e).with_context(|| format!("read {}", projects.display())),
    };
    let late = |d: Option<Instant>| d.is_some_and(|d| Instant::now() >= d);
    let mut dirs = Vec::new();
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        // Never follow a link out of projects/, and skip files (lock files,
        // the stamp) and our own dot folders.
        let Ok(ft) = e.file_type() else { continue };
        if !ft.is_dir() || ft.is_symlink() || name.starts_with('.') {
            continue;
        }
        dirs.push(name);
    }
    // Earlier trash first: it is already evicted.
    let trash = projects.join(TRASH);
    let (tb, done) = dir_size(&trash, opts.deadline);
    rep.timed_out |= !done;
    let mut total = tb;
    rep.trash_bytes = tb;
    for name in dirs {
        let dir = projects.join(&name);
        let (bytes, done) = if late(opts.deadline) { (0, false) } else { dir_size(&dir, opts.deadline) };
        rep.timed_out |= !done;
        total += bytes;
        let held = is_held(data_dir, &projects, &name, opts.own_instance);
        rep.entries.push(Entry { last_used: last_used(&projects, &name), name, bytes, held, evicted: false, error: None });
    }
    rep.entries.sort_by(|a, b| a.last_used.cmp(&b.last_used).then_with(|| a.name.cmp(&b.name)));
    rep.before_bytes = total;
    if !opts.dry_run && tb > 0 {
        if remove_bounded(&trash, opts.deadline) {
            total -= tb;
            rep.freed_bytes += tb;
            rep.trash_bytes = 0;
        } else {
            rep.timed_out = true;
            let (left, _) = dir_size(&trash, None);
            rep.freed_bytes += tb.saturating_sub(left);
            total -= tb.saturating_sub(left);
            rep.trash_bytes = left;
        }
    }
    for i in 0..rep.entries.len() {
        if total <= opts.max_bytes {
            break;
        }
        if late(opts.deadline) {
            rep.timed_out = true;
            break;
        }
        let e = &mut rep.entries[i];
        if e.held {
            continue;
        }
        if opts.dry_run {
            e.evicted = true;
            total = total.saturating_sub(e.bytes);
            rep.freed_bytes += e.bytes;
            continue;
        }
        match evict(&projects, &e.name, data_dir, opts.own_instance) {
            Ok(dest) => {
                e.evicted = true;
                if remove_bounded(&dest, opts.deadline) {
                    total = total.saturating_sub(e.bytes);
                    rep.freed_bytes += e.bytes;
                } else {
                    rep.timed_out = true;
                    let (left, _) = dir_size(&dest, None);
                    total = total.saturating_sub(e.bytes.saturating_sub(left));
                    rep.freed_bytes += e.bytes.saturating_sub(left);
                    rep.trash_bytes += left;
                }
            }
            Err(err) => {
                e.held = err.starts_with("in use");
                e.error = Some(err);
            }
        }
    }
    if !opts.dry_run {
        remove_stale_locks(&projects);
    }
    rep.after_bytes = total;
    Ok(rep)
}

/// Automatic GC for an engine about to use `data_dir`: at most once per
/// `AUTO_INTERVAL`, bounded by THRONG_GC_SECONDS (default 20 s). `None` when
/// it is off or not due.
pub fn auto(data_dir: &Path, own_instance: Option<usize>) -> Option<Report> {
    if !auto_enabled() {
        return None;
    }
    let projects = data_dir.join("projects");
    let stamp = projects.join(STAMP);
    if let Ok(m) = std::fs::metadata(&stamp).and_then(|m| m.modified()) {
        if SystemTime::now().duration_since(m).map(|d| d < AUTO_INTERVAL).unwrap_or(true) {
            return None;
        }
    }
    if !projects.is_dir() {
        return None;
    }
    let _ = std::fs::write(&stamp, b"");
    let secs = std::env::var("THRONG_GC_SECONDS").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(AUTO_SECONDS);
    let opts = Options { max_bytes: gb_to_bytes(configured_max_gb()), dry_run: false, deadline: Some(Instant::now() + Duration::from_secs(secs)), own_instance };
    match collect(data_dir, &opts) {
        Ok(r) => {
            let n = r.evicted().count();
            if n > 0 || r.timed_out {
                tracing::info!(
                    "throng gc: evicted {n} idle project folder(s), freed {} bytes; projects/ now {} bytes (cap {}){}",
                    r.freed_bytes,
                    r.after_bytes,
                    r.cap_bytes,
                    if r.timed_out { "; stopped at the time bound" } else { "" }
                );
            }
            Some(r)
        }
        Err(e) => {
            tracing::warn!("throng gc: {e:#}");
            None
        }
    }
}

/// The state of a lock file.
pub enum Lock {
    /// No such file.
    Missing,
    /// Another process (or another handle in this one) holds it.
    Held,
    /// We hold it now, until the file is dropped.
    Free(File),
}

/// Take the exclusive lock at `path` without waiting. With `create`, make
/// the file if it is missing.
pub fn try_lock(path: &Path, create: bool) -> Lock {
    let mut o = OpenOptions::new();
    o.read(true).write(true);
    if create {
        o.create(true).truncate(false);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        o.share_mode(0);
    }
    match o.open(path) {
        Ok(f) => {
            #[cfg(not(windows))]
            {
                use std::os::unix::fs::MetadataExt;
                use std::os::unix::io::AsRawFd;
                if unsafe { crate::libc_flock(f.as_raw_fd()) } != 0 {
                    return Lock::Held;
                }
                // The file may have been unlinked (evicted) between open and
                // lock: then this lock guards nothing.
                match (std::fs::metadata(path), f.metadata()) {
                    (Ok(a), Ok(b)) if a.ino() == b.ino() && a.dev() == b.dev() => {}
                    (Err(_), _) if !create => return Lock::Missing,
                    _ => return Lock::Held,
                }
            }
            Lock::Free(f)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Lock::Missing,
        Err(_) => Lock::Held,
    }
}

/// Lock file of a project folder.
pub fn lock_path(projects: &Path, name: &str) -> PathBuf {
    projects.join(format!("{name}.lock"))
}

/// Hold `projects/<name>.lock` for an engine that uses that project folder.
/// Waits up to 5 s while a GC holds it; `None` if it never frees (the engine
/// then works without it, as with its instance lock).
pub fn hold_project(projects: &Path, name: &str) -> Option<File> {
    let path = lock_path(projects, name);
    let t0 = Instant::now();
    loop {
        let _ = std::fs::create_dir_all(projects);
        if let Lock::Free(f) = try_lock(&path, true) {
            // The lock file's time is the project's last use.
            let _ = f.set_modified(SystemTime::now());
            return Some(f);
        }
        if t0.elapsed() > Duration::from_secs(5) {
            return None;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Owner instance from a folder name: `<id>` is instance 0, `<id>-i<N>` is N.
pub fn owner_instance(name: &str) -> usize {
    name.rsplit_once("-i").and_then(|(_, n)| n.parse::<usize>().ok()).unwrap_or(0)
}

fn instance_live(data_dir: &Path, n: usize) -> bool {
    matches!(try_lock(&data_dir.join("instances").join(format!("{n}.lock")), false), Lock::Held)
}

fn is_held(data_dir: &Path, projects: &Path, name: &str, own: Option<usize>) -> bool {
    match try_lock(&lock_path(projects, name), false) {
        Lock::Held => true,
        Lock::Free(_) => false,
        // An older throng's folder: held while its instance is alive.
        Lock::Missing => {
            let n = owner_instance(name);
            own != Some(n) && instance_live(data_dir, n)
        }
    }
}

/// Move `projects/<name>` into the trash under its lock. Returns where it went.
fn evict(projects: &Path, name: &str, data_dir: &Path, own: Option<usize>) -> std::result::Result<PathBuf, String> {
    let lp = lock_path(projects, name);
    let legacy = matches!(try_lock(&lp, false), Lock::Missing);
    if legacy && own != Some(owner_instance(name)) && instance_live(data_dir, owner_instance(name)) {
        return Err("in use by a running throng".into());
    }
    let lock = match try_lock(&lp, true) {
        Lock::Free(f) => f,
        _ => return Err("in use by a running throng".into()),
    };
    let trash = projects.join(TRASH);
    std::fs::create_dir_all(&trash).map_err(|e| format!("create {}: {e}", trash.display()))?;
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let dest = trash.join(format!("{name}-{nanos}"));
    let moved = std::fs::rename(projects.join(name), &dest);
    // Unix: unlink the lock file while holding it, so a waiting engine makes
    // a fresh one. Windows cannot delete an open file: drop it first.
    #[cfg(not(windows))]
    let _ = std::fs::remove_file(&lp);
    drop(lock);
    #[cfg(windows)]
    let _ = std::fs::remove_file(&lp);
    // Windows refuses to rename a folder with a file open in it: in use.
    moved.map_err(|e| format!("in use or not movable: {e}"))?;
    Ok(dest)
}

/// Lock files whose project folder is gone and that nobody holds.
fn remove_stale_locks(projects: &Path) {
    let Ok(rd) = std::fs::read_dir(projects) else { return };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        let Some(stem) = name.strip_suffix(".lock") else { continue };
        if !e.file_type().map(|t| t.is_file()).unwrap_or(false) || projects.join(stem).exists() {
            continue;
        }
        if let Lock::Free(f) = try_lock(&e.path(), false) {
            #[cfg(not(windows))]
            let _ = std::fs::remove_file(e.path());
            drop(f);
            #[cfg(windows)]
            let _ = std::fs::remove_file(e.path());
        }
    }
}

fn mtime_secs(p: &Path) -> u64 {
    std::fs::symlink_metadata(p).and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs()).unwrap_or(0)
}

/// Last use of a project folder: its lock file's time (an engine sets it when
/// it opens the project and whenever a job takes a slot), else, for an older
/// throng's folder, the newest of its top-level entries and slots.
fn last_used(projects: &Path, name: &str) -> u64 {
    let lock = mtime_secs(&lock_path(projects, name));
    if lock > 0 {
        return lock;
    }
    let dir = projects.join(name);
    let mut t = mtime_secs(&dir);
    for f in ["model.json", "warmup.log", "slots"] {
        t = t.max(mtime_secs(&dir.join(f)));
    }
    if let Ok(rd) = std::fs::read_dir(dir.join("slots")) {
        for e in rd.flatten() {
            t = t.max(mtime_secs(&e.path())).max(mtime_secs(&e.path().join("target")));
        }
    }
    t
}

/// Bytes under `dir` (links are not followed; on Unix a hard-linked file
/// counts once). The bool is false when the deadline cut the walk short.
pub fn dir_size(dir: &Path, deadline: Option<Instant>) -> (u64, bool) {
    let mut total = 0u64;
    let mut stack = vec![dir.to_path_buf()];
    #[cfg(not(windows))]
    let mut seen = std::collections::HashSet::new();
    let mut n = 0u64;
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            n += 1;
            if n.is_multiple_of(512) && deadline.is_some_and(|dl| Instant::now() >= dl) {
                return (total, false);
            }
            let Ok(m) = e.metadata() else { continue };
            if m.file_type().is_symlink() {
                continue;
            }
            if m.is_dir() {
                stack.push(e.path());
                continue;
            }
            #[cfg(not(windows))]
            {
                use std::os::unix::fs::MetadataExt;
                if m.nlink() > 1 && !seen.insert((m.dev(), m.ino())) {
                    continue;
                }
            }
            total += m.len();
        }
    }
    (total, true)
}

/// Delete `dir` and everything in it, never following links, until the
/// deadline. True when it is gone.
pub fn remove_bounded(dir: &Path, deadline: Option<Instant>) -> bool {
    if deadline.is_none() && (std::fs::remove_dir_all(dir).is_ok() || !dir.exists()) {
        return true;
    }
    let mut n = 0u64;
    fn walk(d: &Path, deadline: Option<Instant>, n: &mut u64) -> bool {
        let Ok(rd) = std::fs::read_dir(d) else { return !d.exists() };
        for e in rd.flatten() {
            *n += 1;
            if n.is_multiple_of(256) && deadline.is_some_and(|dl| Instant::now() >= dl) {
                return false;
            }
            let p = e.path();
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_dir() && !ft.is_symlink() {
                if !walk(&p, deadline, n) {
                    return false;
                }
                let _ = std::fs::remove_dir(&p);
            } else if std::fs::remove_file(&p).is_err() {
                // A directory link (Windows junction or symlink) or a read-only file.
                if std::fs::remove_dir(&p).is_err() {
                    if let Ok(m) = std::fs::symlink_metadata(&p) {
                        let mut perm = m.permissions();
                        #[allow(clippy::permissions_set_readonly_false)]
                        perm.set_readonly(false);
                        let _ = std::fs::set_permissions(&p, perm);
                        let _ = std::fs::remove_file(&p);
                    }
                }
            }
        }
        true
    }
    if !walk(dir, deadline, &mut n) {
        return false;
    }
    let _ = std::fs::remove_dir(dir);
    !dir.exists()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put(p: &Path, bytes: usize) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, vec![7u8; bytes]).unwrap();
    }

    fn age(p: &Path, secs_ago: u64) {
        let f = OpenOptions::new().write(true).open(p).unwrap();
        f.set_modified(SystemTime::now() - Duration::from_secs(secs_ago)).unwrap();
    }

    #[test]
    fn owner_from_name() {
        assert_eq!(owner_instance("0123456789abcdef"), 0);
        assert_eq!(owner_instance("0123456789abcdef-i3"), 3);
        assert_eq!(owner_instance("weird-ifoo"), 0);
    }

    #[test]
    fn evicts_lru_idle_only_and_skips_held() {
        let t = tempfile::tempdir().unwrap();
        let data = t.path();
        let pr = data.join("projects");
        for (name, ago) in [("aaaa", 300), ("bbbb", 200), ("cccc", 100), ("held", 400)] {
            put(&pr.join(name).join("slots/0/target/x.bin"), 1000);
            std::fs::write(lock_path(&pr, name), b"").unwrap();
            age(&lock_path(&pr, name), ago);
        }
        put(&data.join("sessions/s.jsonl"), 10);
        let _h = hold_project(&pr, "held").unwrap();
        // Dry run: the oldest idle one only, nothing deleted.
        let r = collect(data, &Options { max_bytes: 2500, dry_run: true, deadline: None, own_instance: None }).unwrap();
        assert_eq!(r.before_bytes, 4000);
        assert_eq!(r.evicted().map(|e| e.name.as_str()).collect::<Vec<_>>(), vec!["aaaa", "bbbb"]);
        assert!(pr.join("aaaa").exists() && pr.join("bbbb").exists());
        let r = collect(data, &Options { max_bytes: 0, dry_run: false, deadline: None, own_instance: None }).unwrap();
        assert_eq!(r.evicted().count(), 3);
        assert_eq!(r.after_bytes, 1000);
        assert!(pr.join("held").exists());
        assert!(!pr.join("aaaa").exists() && !pr.join("bbbb").exists() && !pr.join("cccc").exists());
        assert!(!lock_path(&pr, "aaaa").exists());
        assert!(data.join("sessions/s.jsonl").exists());
        assert!(!pr.join(TRASH).exists() || std::fs::read_dir(pr.join(TRASH)).unwrap().next().is_none());
    }

    #[test]
    fn legacy_folder_held_while_its_instance_lives() {
        let t = tempfile::tempdir().unwrap();
        let data = t.path();
        let pr = data.join("projects");
        put(&pr.join("abcd-i2/slots/0/f"), 100);
        put(&pr.join("abcd-i5/slots/0/f"), 100);
        std::fs::create_dir_all(data.join("instances")).unwrap();
        std::fs::write(data.join("instances/5.lock"), b"").unwrap();
        let live = match try_lock(&data.join("instances/2.lock"), true) {
            Lock::Free(f) => f,
            _ => panic!("instance lock"),
        };
        let r = collect(data, &Options { max_bytes: 0, dry_run: false, deadline: None, own_instance: None }).unwrap();
        assert!(pr.join("abcd-i2").exists(), "instance 2 is alive");
        assert!(!pr.join("abcd-i5").exists(), "instance 5 is not");
        assert_eq!(r.evicted().count(), 1);
        // The caller's own instance does not hold its legacy folders.
        let r = collect(data, &Options { max_bytes: 0, dry_run: false, deadline: None, own_instance: Some(2) }).unwrap();
        assert_eq!(r.evicted().count(), 1);
        drop(live);
    }

    #[test]
    fn deadline_in_the_past_deletes_nothing_new() {
        let t = tempfile::tempdir().unwrap();
        let pr = t.path().join("projects");
        put(&pr.join("aaaa/slots/0/f"), 100);
        let r = collect(t.path(), &Options { max_bytes: 0, dry_run: false, deadline: Some(Instant::now()), own_instance: None }).unwrap();
        assert!(r.timed_out);
        assert!(pr.join("aaaa").exists());
    }
}
