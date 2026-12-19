//! Disk GC for the data folder's build slots.
//!
//! Every project the engine verifies gets a folder under `<data>/projects/`
//! (`<id>` for engine instance 0, `<id>-i<N>` for instance N) with its warm
//! build slots: a source copy and a cargo target dir each, often gigabytes.
//! `collect` evicts those folders, least recently used first, until
//! projects/ fits under a cap. It never touches anything outside projects/
//! (sessions, knowledge, vault, runs, cache, instances), nothing in projects/
//! that the engine did not name (`is_project_folder`), and never a project
//! a live engine holds:
//!
//! - an engine holds `projects/<name>.lock` (an exclusive OS lock) for every
//!   project it opened, for the life of its process;
//! - an engine also holds `instances/<N>.projects.lock` next to its instance
//!   lock `instances/<N>.lock`. An instance held without that marker belongs
//!   to an older throng (0.5.x) that takes no project locks: every folder of
//!   that instance counts as held while it runs, lock file or not.
//!
//! An evicted folder is first renamed into `projects/.trash/` (so no engine
//! ever sees half of it), then deleted. Deleting stops at the deadline; the
//! rest of the trash goes on the next run.
//!
//! A time-bounded run (automatic GC) always makes progress, however long a
//! full walk of projects/ would take: folders are sorted by last use first
//! (cheap: a lock file's time), then measured and evicted oldest first.
//! Measuring stops at three quarters of the time bound, so eviction always
//! gets time; each run measures at least one folder and evicts at least one
//! when projects/ is known to be over the cap. Sizes are kept in
//! `projects/.gc-sizes.json`, and each run measures first the folders the
//! last runs did not, so a folder not measured this time still counts at its
//! last measured size.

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
const SIZES: &str = ".gc-sizes.json";

/// Folder sizes from earlier runs: name -> (bytes, measured at, Unix seconds).
type Sizes = std::collections::BTreeMap<String, (u64, u64)>;

fn load_sizes(projects: &Path) -> Sizes {
    std::fs::read_to_string(projects.join(SIZES)).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

/// Replace the sizes file in one step (a reader never sees half of it), or
/// remove it when no folder is left to remember.
fn save_sizes(projects: &Path, sizes: &Sizes) {
    use std::io::Write;
    if sizes.is_empty() {
        let _ = std::fs::remove_file(projects.join(SIZES));
        return;
    }
    let Ok(text) = serde_json::to_string(sizes) else { return };
    if let Ok(mut f) = tempfile::NamedTempFile::new_in(projects) {
        if f.write_all(text.as_bytes()).is_ok() {
            let _ = f.persist(projects.join(SIZES));
        }
    }
}

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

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
        // the stamp, the sizes), our own dot folders and every folder the
        // engine did not name: those are not build slots.
        let Ok(ft) = e.file_type() else { continue };
        if !ft.is_dir() || ft.is_symlink() || !is_project_folder(&name) {
            continue;
        }
        dirs.push(name);
    }
    // The cheap facts first (last use is a lock file's time), so the time
    // bound is spent measuring and evicting the oldest folders, never on
    // walking everything before the first eviction.
    for name in dirs {
        let held = is_held(data_dir, &projects, &name, opts.own_instance);
        rep.entries.push(Entry { last_used: last_used(&projects, &name), name, bytes: 0, held, evicted: false, error: None });
    }
    rep.entries.sort_by(|a, b| a.last_used.cmp(&b.last_used).then_with(|| a.name.cmp(&b.name)));
    // Earlier trash first: it is already evicted.
    let trash = projects.join(TRASH);
    let mut total = 0u64;
    let mut freed = 0u64;
    if opts.deadline.is_some() && !opts.dry_run {
        // A time-bounded run deletes the trash without walking it to measure
        // it first: on a big trash (a deletion cut short leaves the rest
        // there) that walk alone could use the whole bound and leave no time
        // to delete. The bytes are counted as they go. What is left is
        // deleted next run and does not count against the cap here: it is
        // already evicted, so it never makes this run evict another folder.
        let (gone, bytes) = remove_counted(&trash, opts.deadline);
        total += bytes;
        freed += bytes;
        rep.timed_out |= !gone;
    } else {
        let (tb, done) = dir_size(&trash, opts.deadline);
        rep.timed_out |= !done;
        total += tb;
        rep.trash_bytes = tb;
        if !opts.dry_run && tb > 0 {
            if remove_bounded(&trash, opts.deadline) {
                freed += tb;
                rep.trash_bytes = 0;
            } else {
                rep.timed_out = true;
            }
        }
    }
    // Measure, oldest-measured first (never measured comes first), least
    // recently used first among equals, until three quarters of the time is
    // used: eviction gets the rest. At least one folder per run.
    let mut sizes = load_sizes(&projects);
    sizes.retain(|name, _| rep.entries.iter().any(|e| &e.name == name));
    let measure_by = opts.deadline.map(|d| {
        let now = Instant::now();
        if d > now {
            now + (d - now) * 3 / 4
        } else {
            d
        }
    });
    let mut order: Vec<usize> = (0..rep.entries.len()).collect();
    order.sort_by_key(|&i| (sizes.get(&rep.entries[i].name).map_or(0, |s| s.1), i));
    let mut measured = vec![false; rep.entries.len()];
    for (n, &i) in order.iter().enumerate() {
        if n > 0 && late(measure_by) {
            rep.timed_out = true;
            break;
        }
        let name = rep.entries[i].name.clone();
        let (bytes, done) = dir_size(&projects.join(&name), measure_by);
        rep.timed_out |= !done;
        // A walk cut short is a lower bound: keep the larger of it and the last size.
        let bytes = if done { bytes } else { bytes.max(sizes.get(&name).map_or(0, |s| s.0)) };
        sizes.insert(name, (bytes, now_secs()));
        measured[i] = true;
    }
    // A folder not measured this run counts at its last measured size (build
    // folders grow), or 0 when it was never measured: the total is a lower
    // bound, so eviction never goes past what a full measurement would evict.
    for e in rep.entries.iter_mut() {
        e.bytes = sizes.get(&e.name).map_or(0, |s| s.0);
        total += e.bytes;
    }
    rep.before_bytes = total;
    rep.freed_bytes = freed;
    total -= freed;
    let mut evicted_one = false;
    for i in 0..rep.entries.len() {
        if total <= opts.max_bytes {
            break;
        }
        // Past the bound, a run still evicts one folder (a rename; deleting
        // it is bounded and goes on next run), so every run makes progress.
        if evicted_one && late(opts.deadline) {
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
                evicted_one = true;
                sizes.remove(&e.name);
                if remove_bounded(&dest, opts.deadline) {
                    total = total.saturating_sub(e.bytes);
                    rep.freed_bytes += e.bytes;
                } else {
                    // The rest of it is deleted next run, first thing.
                    rep.timed_out = true;
                    rep.trash_bytes += e.bytes;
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
        if measured.iter().any(|m| *m) {
            save_sizes(&projects, &sizes);
        }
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

/// Is `name` a folder the engine makes under projects/: the project id (16
/// lowercase hex digits), then `-i<N>` for engine instance N > 0? Nothing
/// else there is a build slot, so nothing else is measured or touched: the
/// data folder may be one the user points THRONG_HOME or --data-dir at.
pub fn is_project_folder(name: &str) -> bool {
    let (id, instance) = match name.split_once("-i") {
        Some((id, n)) => (id, Some(n)),
        None => (name, None),
    };
    id.len() == 16 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) && instance.is_none_or(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// Owner instance from a folder name: `<id>` is instance 0, `<id>-i<N>` is N.
pub fn owner_instance(name: &str) -> usize {
    name.rsplit_once("-i").and_then(|(_, n)| n.parse::<usize>().ok()).unwrap_or(0)
}

/// The marker an engine of this version holds next to its instance lock
/// (`instances/<N>.projects.lock`): it takes a project lock for every folder
/// it uses, so its unlocked folders are idle. An instance held without the
/// marker belongs to an older throng (0.5.x) that takes no project locks.
pub fn marker_path(data_dir: &Path, n: usize) -> PathBuf {
    data_dir.join("instances").join(format!("{n}.projects.lock"))
}

/// Hold the marker of engine instance `n` (see `marker_path`) for the life
/// of the returned file.
pub fn hold_marker(data_dir: &Path, n: usize) -> Option<File> {
    match try_lock(&marker_path(data_dir, n), true) {
        Lock::Free(f) => Some(f),
        _ => None,
    }
}

fn instance_live(data_dir: &Path, n: usize) -> bool {
    matches!(try_lock(&data_dir.join("instances").join(format!("{n}.lock")), false), Lock::Held)
}

/// Is `name`'s owner instance alive in a throng that takes no project locks
/// (0.5.x)? Then that throng may be using the folder, lock file or not.
fn held_by_older_owner(data_dir: &Path, name: &str, own: Option<usize>) -> bool {
    let n = owner_instance(name);
    own != Some(n) && instance_live(data_dir, n) && !matches!(try_lock(&marker_path(data_dir, n), false), Lock::Held)
}

fn is_held(data_dir: &Path, projects: &Path, name: &str, own: Option<usize>) -> bool {
    matches!(try_lock(&lock_path(projects, name), false), Lock::Held) || held_by_older_owner(data_dir, name, own)
}

/// Move `projects/<name>` into the trash under its lock. Returns where it went.
fn evict(projects: &Path, name: &str, data_dir: &Path, own: Option<usize>) -> std::result::Result<PathBuf, String> {
    if held_by_older_owner(data_dir, name, own) {
        return Err("in use by a running throng".into());
    }
    let lp = lock_path(projects, name);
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
        if !is_project_folder(stem) || !e.file_type().map(|t| t.is_file()).unwrap_or(false) || projects.join(stem).exists() {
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
    remove_counted(dir, deadline).0
}

/// [`remove_bounded`], also counting the bytes of the files it deletes (on
/// Unix a hard-linked file counts only when its last link goes, like
/// [`dir_size`]).
pub fn remove_counted(dir: &Path, deadline: Option<Instant>) -> (bool, u64) {
    let mut n = 0u64;
    let mut bytes = 0u64;
    fn file_bytes(e: &std::fs::DirEntry) -> u64 {
        let Ok(m) = e.metadata() else { return 0 };
        #[cfg(not(windows))]
        {
            use std::os::unix::fs::MetadataExt;
            if m.nlink() > 1 {
                return 0;
            }
        }
        if m.is_file() {
            m.len()
        } else {
            0
        }
    }
    fn walk(d: &Path, deadline: Option<Instant>, n: &mut u64, bytes: &mut u64) -> bool {
        let Ok(rd) = std::fs::read_dir(d) else { return !d.exists() };
        for e in rd.flatten() {
            *n += 1;
            if n.is_multiple_of(256) && deadline.is_some_and(|dl| Instant::now() >= dl) {
                return false;
            }
            let p = e.path();
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_dir() && !ft.is_symlink() {
                if !walk(&p, deadline, n, bytes) {
                    return false;
                }
                let _ = std::fs::remove_dir(&p);
            } else {
                // A file's bytes count once it is gone (a link's never do).
                let b = file_bytes(&e);
                if std::fs::remove_file(&p).is_ok() {
                    *bytes += b;
                } else if std::fs::remove_dir(&p).is_err() {
                    // A directory link (Windows junction or symlink) or a read-only file.
                    if let Ok(m) = std::fs::symlink_metadata(&p) {
                        let mut perm = m.permissions();
                        #[allow(clippy::permissions_set_readonly_false)]
                        perm.set_readonly(false);
                        let _ = std::fs::set_permissions(&p, perm);
                        if std::fs::remove_file(&p).is_ok() {
                            *bytes += b;
                        }
                    }
                }
            }
        }
        true
    }
    if !walk(dir, deadline, &mut n, &mut bytes) {
        return (false, bytes);
    }
    let _ = std::fs::remove_dir(dir);
    (!dir.exists(), bytes)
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

    const A: &str = "aaaaaaaaaaaaaaaa";
    const B: &str = "bbbbbbbbbbbbbbbb";
    const C: &str = "cccccccccccccccc";
    const H: &str = "dddddddddddddddd";

    #[test]
    fn owner_from_name() {
        assert_eq!(owner_instance("0123456789abcdef"), 0);
        assert_eq!(owner_instance("0123456789abcdef-i3"), 3);
        assert_eq!(owner_instance("weird-ifoo"), 0);
    }

    #[test]
    fn project_folder_names() {
        assert!(is_project_folder("0123456789abcdef"));
        assert!(is_project_folder("0123456789abcdef-i3"));
        assert!(is_project_folder("0123456789abcdef-i1064"));
        for n in ["my-code", "0123456789ABCDEF", "0123456789abcde", "0123456789abcdef0", "0123456789abcdef-i", "0123456789abcdef-ix", "0123456789abcdef-3", ".trash", "", "0123456789abcdef-i3-i4"] {
            assert!(!is_project_folder(n), "{n}");
        }
    }

    #[test]
    fn evicts_lru_idle_only_and_skips_held() {
        let t = tempfile::tempdir().unwrap();
        let data = t.path();
        let pr = data.join("projects");
        for (name, ago) in [(A, 300), (B, 200), (C, 100), (H, 400)] {
            put(&pr.join(name).join("slots/0/target/x.bin"), 1000);
            std::fs::write(lock_path(&pr, name), b"").unwrap();
            age(&lock_path(&pr, name), ago);
        }
        put(&data.join("sessions/s.jsonl"), 10);
        let _h = hold_project(&pr, H).unwrap();
        // Dry run: the oldest idle ones only, nothing deleted.
        let r = collect(data, &Options { max_bytes: 2500, dry_run: true, deadline: None, own_instance: None }).unwrap();
        assert_eq!(r.before_bytes, 4000);
        assert_eq!(r.evicted().map(|e| e.name.as_str()).collect::<Vec<_>>(), vec![A, B]);
        assert!(pr.join(A).exists() && pr.join(B).exists());
        let r = collect(data, &Options { max_bytes: 0, dry_run: false, deadline: None, own_instance: None }).unwrap();
        assert_eq!(r.evicted().count(), 3);
        assert_eq!(r.after_bytes, 1000);
        assert!(pr.join(H).exists());
        assert!(!pr.join(A).exists() && !pr.join(B).exists() && !pr.join(C).exists());
        assert!(!lock_path(&pr, A).exists());
        assert!(data.join("sessions/s.jsonl").exists());
        assert!(!pr.join(TRASH).exists() || std::fs::read_dir(pr.join(TRASH)).unwrap().next().is_none());
    }

    #[test]
    fn legacy_folder_held_while_its_instance_lives() {
        let t = tempfile::tempdir().unwrap();
        let data = t.path();
        let pr = data.join("projects");
        let (i2, i5) = (format!("{A}-i2"), format!("{A}-i5"));
        put(&pr.join(&i2).join("slots/0/f"), 100);
        put(&pr.join(&i5).join("slots/0/f"), 100);
        std::fs::create_dir_all(data.join("instances")).unwrap();
        std::fs::write(data.join("instances/5.lock"), b"").unwrap();
        let live = match try_lock(&data.join("instances/2.lock"), true) {
            Lock::Free(f) => f,
            _ => panic!("instance lock"),
        };
        let r = collect(data, &Options { max_bytes: 0, dry_run: false, deadline: None, own_instance: None }).unwrap();
        assert!(pr.join(&i2).exists(), "instance 2 is alive");
        assert!(!pr.join(&i5).exists(), "instance 5 is not");
        assert_eq!(r.evicted().count(), 1);
        // The caller's own instance does not hold its legacy folders.
        let r = collect(data, &Options { max_bytes: 0, dry_run: false, deadline: None, own_instance: Some(2) }).unwrap();
        assert_eq!(r.evicted().count(), 1);
        drop(live);
    }

    /// throng 0.5.x takes no project locks. Every folder of an instance it
    /// holds is in use, even one with a free lock file left by an earlier
    /// run of this version. An instance this version holds (its marker held)
    /// uses only the folders it locked.
    #[test]
    fn older_owner_holds_its_folders_despite_a_stale_lock_file() {
        let t = tempfile::tempdir().unwrap();
        let data = t.path();
        let pr = data.join("projects");
        let (stale, bare) = (format!("{A}-i2"), format!("{B}-i2"));
        put(&pr.join(&stale).join("slots/0/f"), 100);
        put(&pr.join(&bare).join("slots/0/f"), 100);
        std::fs::write(lock_path(&pr, &stale), b"").unwrap();
        std::fs::create_dir_all(data.join("instances")).unwrap();
        let live = match try_lock(&data.join("instances/2.lock"), true) {
            Lock::Free(f) => f,
            _ => panic!("instance lock"),
        };
        let opts = Options { max_bytes: 0, dry_run: false, deadline: None, own_instance: None };
        let r = collect(data, &opts).unwrap();
        assert_eq!(r.evicted().map(|e| e.name.as_str()).collect::<Vec<_>>(), Vec::<&str>::new(), "a 0.5.x instance is using these");
        assert!(pr.join(&stale).exists() && pr.join(&bare).exists());
        // The same instance held by this version: it locks what it uses.
        let marker = hold_marker(data, 2).unwrap();
        let r = collect(data, &opts).unwrap();
        assert_eq!(r.evicted().count(), 2);
        assert!(!pr.join(&stale).exists() && !pr.join(&bare).exists());
        drop((marker, live));
    }

    /// F3: measuring all of projects/ takes longer than the time bound. The
    /// run still frees space: folders are sorted by last use first, then
    /// measured and evicted oldest first, and a run always does at least one
    /// unit of work. Before, every folder was measured first, the bound ran
    /// out, and nothing was ever evicted.
    #[test]
    fn a_deadline_shorter_than_measuring_still_evicts_the_oldest() {
        let t = tempfile::tempdir().unwrap();
        let data = t.path();
        let pr = data.join("projects");
        for (name, ago) in [(A, 300), (B, 200), (C, 100)] {
            put(&pr.join(name).join("slots/0/target/x.bin"), 1000);
            std::fs::write(lock_path(&pr, name), b"").unwrap();
            age(&lock_path(&pr, name), ago);
        }
        let r = collect(data, &Options { max_bytes: 500, dry_run: false, deadline: Some(Instant::now()), own_instance: None }).unwrap();
        assert!(r.timed_out);
        assert_eq!(r.evicted().map(|e| e.name.as_str()).collect::<Vec<_>>(), vec![A], "the least recently used folder goes first");
        assert!(!pr.join(A).exists() && pr.join(B).exists() && pr.join(C).exists());
        assert!(r.freed_bytes >= 1000, "{}", r.freed_bytes);
    }

    /// Every run makes progress: a bound too short to measure more than one
    /// folder per run still converges on the same result as an unbounded run
    /// (A and B go, C and H stay under a 2,500-byte cap), because each run
    /// measures folders the last one did not and remembers their sizes.
    #[test]
    fn short_runs_converge_on_the_lru_result() {
        let t = tempfile::tempdir().unwrap();
        let data = t.path();
        let pr = data.join("projects");
        for (name, ago) in [(A, 400), (B, 300), (C, 200), (H, 100)] {
            put(&pr.join(name).join("slots/0/target/x.bin"), 1000);
            std::fs::write(lock_path(&pr, name), b"").unwrap();
            age(&lock_path(&pr, name), ago);
        }
        let opts = || Options { max_bytes: 2500, dry_run: false, deadline: Some(Instant::now()), own_instance: None };
        let mut evicted = Vec::new();
        for _ in 0..8 {
            let r = collect(data, &opts()).unwrap();
            evicted.extend(r.evicted().map(|e| e.name.clone()));
        }
        assert_eq!(evicted, vec![A.to_string(), B.to_string()]);
        assert!(!pr.join(A).exists() && !pr.join(B).exists() && pr.join(C).exists() && pr.join(H).exists());
        // Under the cap now: nothing more goes.
        let r = collect(data, &Options { deadline: None, ..opts() }).unwrap();
        assert_eq!(r.evicted().count(), 0);
        assert_eq!(r.before_bytes, 2000);
    }

    /// F3, a variant: an earlier run's deletion was cut short, so the trash is
    /// big (an evicted build folder can take longer than the bound to delete).
    /// A time-bounded run spends its time deleting the trash, not walking it to
    /// measure it (that walk alone could use the whole bound), and what is left
    /// of it never makes the run evict a folder the cap does not call for: the
    /// trash is already evicted. Before, the trash was measured first and
    /// counted against the cap, so a run evicted a warm folder (B here) while
    /// the folders left were well under the cap.
    #[test]
    fn leftover_trash_never_evicts_a_folder_under_the_cap() {
        let t = tempfile::tempdir().unwrap();
        let data = t.path();
        let pr = data.join("projects");
        for i in 0..2000 {
            put(&pr.join(TRASH).join(format!("{A}-1")).join(format!("f{i}")), 1000);
        }
        for (name, ago) in [(B, 200), (C, 100)] {
            put(&pr.join(name).join("slots/0/target/x.bin"), 1000);
            std::fs::write(lock_path(&pr, name), b"").unwrap();
            age(&lock_path(&pr, name), ago);
        }
        let opts = || Options { max_bytes: 2500, dry_run: false, deadline: Some(Instant::now()), own_instance: None };
        let r = collect(data, &opts()).unwrap();
        assert_eq!(r.evicted().count(), 0, "evicted {:?} with 2,000 bytes of folders under a 2,500-byte cap", r.evicted().map(|e| &e.name).collect::<Vec<_>>());
        assert!(r.freed_bytes > 0, "the run deleted part of the trash first");
        assert!(r.timed_out && pr.join(TRASH).exists());
        let mut runs = 1;
        while pr.join(TRASH).exists() && runs < 30 {
            let r = collect(data, &opts()).unwrap();
            assert_eq!(r.evicted().count(), 0, "run {runs}");
            runs += 1;
        }
        assert!(!pr.join(TRASH).exists(), "the trash is gone after {runs} short runs");
        assert!(pr.join(B).exists() && pr.join(C).exists());
    }

    /// THRONG_HOME or --data-dir pointed at a folder that has a projects/ of
    /// its own: only folders named the way the engine names them are build
    /// slots. Everything else there, and its lock-like files, stays.
    #[test]
    fn folders_throng_did_not_make_are_never_touched() {
        let t = tempfile::tempdir().unwrap();
        let data = t.path();
        let pr = data.join("projects");
        put(&pr.join(A).join("slots/0/f"), 100);
        let foreign = ["my-code", "0123456789ABCDEF", "0123456789abcdef-x", "0123456789abcde", "0123456789abcdef-i"];
        for name in foreign {
            put(&pr.join(name).join("src/main.rs"), 100);
        }
        put(&pr.join("notes.lock"), 3);
        let r = collect(data, &Options { max_bytes: 0, dry_run: false, deadline: None, own_instance: None }).unwrap();
        assert_eq!(r.evicted().map(|e| e.name.as_str()).collect::<Vec<_>>(), vec![A]);
        assert_eq!(r.before_bytes, 100);
        assert!(!pr.join(A).exists());
        for name in foreign {
            assert_eq!(std::fs::read(pr.join(name).join("src/main.rs")).map(|b| b.len()).ok(), Some(100), "{name} was touched");
        }
        assert!(pr.join("notes.lock").is_file());
    }

    /// A slot links the repository's node_modules (a junction on Windows, a
    /// symlink elsewhere). Measuring skips the link, and evicting the slot
    /// removes the link, never what it points to: on the time-bounded path
    /// (automatic GC) and the unbounded one (`throng gc`).
    #[test]
    fn links_out_of_a_slot_are_never_followed() {
        for deadline in [None, Some(Instant::now() + Duration::from_secs(600))] {
            let t = tempfile::tempdir().unwrap();
            let data = t.path().join("data");
            let pr = data.join("projects");
            let deps = t.path().join("repo/node_modules");
            put(&deps.join("pkg/index.js"), 50);
            let src = pr.join(A).join("slots/0/src");
            put(&src.join("package.json"), 2);
            assert!(crate::link_dir(&deps, &src.join("node_modules")), "could not link node_modules");
            assert!(src.join("node_modules/pkg/index.js").is_file());
            let r = collect(&data, &Options { max_bytes: 0, dry_run: false, deadline, own_instance: None }).unwrap();
            assert_eq!(r.before_bytes, 2, "the link was followed while measuring ({deadline:?})");
            assert_eq!(r.evicted().count(), 1);
            assert!(!pr.join(A).exists());
            assert_eq!(std::fs::read(deps.join("pkg/index.js")).map(|b| b.len()).ok(), Some(50), "the link was followed while deleting ({deadline:?})");
        }
    }
}
