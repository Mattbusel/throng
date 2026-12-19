//! `throng gc`: free disk space in the data folder.
//!
//! Deletes build-slot folders under `<data>/projects/` that no running throng
//! holds, least recently used first, until projects/ is at or under the cap
//! (`--max-gb`, else THRONG_GC_MAX_GB, else `[gc] max_gb` in the user config,
//! else 50). Sessions, knowledge, the vault, run results and the result
//! cache are never touched, and neither is a folder in projects/ that throng
//! did not name. The same eviction runs by itself when a session
//! or run opens a project (at most every 30 minutes, at most 20 s; THRONG_GC=off
//! turns that off). See crates/engine/src/gc.rs.

use anyhow::Result;
use std::path::PathBuf;
use throng_engine::gc;

pub fn run(data_dir: Option<PathBuf>, dry_run: bool, max_gb: Option<f64>, json: bool) -> Result<i32> {
    let data = data_dir.unwrap_or_else(throng_engine::default_data_dir);
    let gb = match max_gb {
        Some(g) if !g.is_finite() || g < 0.0 => anyhow::bail!("--max-gb must be a number of GB, 0 or more"),
        Some(g) => g,
        None => gc::configured_max_gb(),
    };
    let opts = gc::Options { max_bytes: gc::gb_to_bytes(gb), dry_run, deadline: None, own_instance: None };
    let r = gc::collect(&data, &opts)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&r)?);
        return Ok(0);
    }
    let gbs = |b: u64| format!("{:.2} GB", b as f64 / gc::GB);
    let verb = if dry_run { "would delete" } else { "deleted" };
    for e in r.evicted() {
        println!("{verb} {} ({})", e.name, gbs(e.bytes));
    }
    for e in r.entries.iter().filter(|e| e.error.is_some()) {
        println!("kept {}: {}", e.name, e.error.as_deref().unwrap_or(""));
    }
    let held = r.entries.iter().filter(|e| e.held).count();
    println!(
        "{}: projects/ {} -> {} (cap {}), {} folder(s) {}, {held} in use by a running throng{}{}",
        r.projects_dir.display(),
        gbs(r.before_bytes),
        gbs(r.after_bytes),
        gbs(r.cap_bytes),
        r.evicted().count(),
        if dry_run { "to delete" } else { "deleted" },
        if r.trash_bytes > 0 { format!(", {} left to delete next run", gbs(r.trash_bytes)) } else { String::new() },
        if dry_run { " (dry run: nothing deleted)" } else { "" },
    );
    if r.after_bytes > r.cap_bytes {
        eprintln!("throng gc: projects/ is still over the cap: the rest is in use by running throng processes");
    }
    Ok(0)
}
