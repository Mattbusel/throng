//! `throng gc` on a synthetic data folder over its cap: three idle project
//! folders, one held by a second process through its project lock, one
//! older-format folder whose engine instance that process holds, and files
//! in sessions/, knowledge/, vault/, runs/, cache/ and instances/, plus a
//! folder in projects/ that throng did not make. Only the idle folders go;
//! nothing else changes by a byte.

use std::collections::BTreeMap;
use std::hash::{Hash, Hasher};
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, SystemTime};

const HOLD_ENV: &str = "THRONG_GC_TEST_HOLD";
const KB: usize = 1000;
const HELD: &str = "THRONG-GC-TEST-LOCKS-HELD";

/// Not a test of its own: the second process. With THRONG_GC_TEST_HOLD set it
/// takes the locks listed there (project folder names, or a path to an
/// instance lock file) the way a running engine does, prints a marker line, and keeps
/// them until its stdin closes.
#[test]
fn lock_holder() {
    let Ok(spec) = std::env::var(HOLD_ENV) else { return };
    let mut held = Vec::new();
    for item in spec.split('|') {
        let (kind, path) = item.split_once('=').unwrap();
        let p = Path::new(path);
        let f = match kind {
            "project" => throng_engine::gc::hold_project(p.parent().unwrap(), &p.file_name().unwrap().to_string_lossy()).expect("project lock"),
            _ => match throng_engine::gc::try_lock(p, true) {
                throng_engine::gc::Lock::Free(f) => f,
                _ => panic!("instance lock {path} is taken"),
            },
        };
        held.push(f);
    }
    println!("\n{HELD}");
    let mut s = String::new();
    let _ = std::io::stdin().read_to_string(&mut s);
    drop(held);
}

struct Holder(Child);

impl Drop for Holder {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn hold(spec: &str) -> Holder {
    let mut c = Command::new(std::env::current_exe().unwrap())
        .args(["lock_holder", "--exact", "--nocapture", "--test-threads=1"])
        .env(HOLD_ENV, spec)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let out = c.stdout.take().unwrap();
    let h = Holder(c);
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(out).lines() {
            if line.map(|l| l.contains(HELD)).unwrap_or(false) {
                let _ = tx.send(());
                return;
            }
        }
    });
    // Never wait forever on a child that waits on us.
    rx.recv_timeout(Duration::from_secs(60)).expect("the lock holder did not take its locks");
    h
}

fn put(p: &Path, bytes: usize) {
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, (0..bytes).map(|i| (i % 251) as u8).collect::<Vec<_>>()).unwrap();
}

/// A project folder of exactly `bytes`, the way the engine lays one out.
fn project(projects: &Path, name: &str, bytes: usize) {
    let d = projects.join(name);
    put(&d.join("model.json"), KB);
    put(&d.join("slots/0/src/lib.rs"), 9 * KB);
    put(&d.join("slots/0/target/.throng-slot-v2"), 0);
    put(&d.join("slots/0/target/debug/deps/libx.rlib"), bytes - 30 * KB);
    put(&d.join("slots/1/target/debug/build.log"), 20 * KB);
}

fn set_age(p: &Path, secs_ago: u64) {
    let f = std::fs::OpenOptions::new().write(true).open(p).unwrap();
    f.set_modified(SystemTime::now() - Duration::from_secs(secs_ago)).unwrap();
}

fn files(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap().flatten() {
            let ft = e.file_type().unwrap();
            if ft.is_dir() {
                stack.push(e.path());
            } else {
                out.push(e.path());
            }
        }
    }
    out.sort();
    out
}

/// Content hash of every file under `root`, skipping `skip` (a top-level folder).
fn hashes(root: &Path, skip: Option<&str>) -> BTreeMap<String, u64> {
    files(root)
        .into_iter()
        .filter(|p| skip.is_none_or(|s| !p.strip_prefix(root).unwrap().starts_with(s)))
        .map(|p| {
            let mut h = std::collections::hash_map::DefaultHasher::new();
            std::fs::read(&p).unwrap().hash(&mut h);
            (p.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/"), h.finish())
        })
        .collect()
}

fn size(root: &Path) -> u64 {
    files(root).iter().map(|p| std::fs::metadata(p).unwrap().len()).sum()
}

fn gc(data: &Path, args: &[&str]) -> (i32, String) {
    let o =
        Command::new(env!("CARGO_BIN_EXE_throng")).arg("--data-dir").arg(data).arg("gc").args(args).env_remove("THRONG_GC_MAX_GB").env("THRONG_CONFIG", data.join("no-config.toml")).output().unwrap();
    let err = String::from_utf8_lossy(&o.stderr).to_string();
    assert!(o.status.success(), "throng gc {args:?}: {err}");
    (o.status.code().unwrap_or(-1), String::from_utf8_lossy(&o.stdout).to_string() + &err)
}

fn evicted(json: &str) -> Vec<String> {
    let v: serde_json::Value = serde_json::from_str(json.lines().take_while(|l| !l.starts_with("throng gc:")).collect::<Vec<_>>().join("\n").as_str()).unwrap();
    v["entries"].as_array().unwrap().iter().filter(|e| e["evicted"] == true).map(|e| e["name"].as_str().unwrap().to_string()).collect()
}

#[test]
fn gc_evicts_only_idle_projects_and_touches_nothing_else() {
    let t = tempfile::tempdir().unwrap();
    let data = t.path().join("data");
    let projects = data.join("projects");
    // Three idle folders: two from a 0.6 engine (a lock file, free), one older-format
    // folder of a dead instance (no lock file). Oldest first: idle-1, idle-2, idle-3.
    project(&projects, "1111111111111111", 300 * KB);
    project(&projects, "2222222222222222", 300 * KB);
    project(&projects, "3333333333333333-i4", 300 * KB);
    std::fs::write(projects.join("1111111111111111.lock"), b"").unwrap();
    std::fs::write(projects.join("2222222222222222.lock"), b"").unwrap();
    set_age(&projects.join("1111111111111111.lock"), 3000);
    set_age(&projects.join("2222222222222222.lock"), 2000);
    // Held: one through its project lock, one older-format folder of a live instance.
    project(&projects, "4444444444444444", 300 * KB);
    project(&projects, "5555555555555555-i2", 300 * KB);
    // Everything outside projects/ that must survive byte for byte.
    put(&data.join("sessions/s-1.jsonl"), 5 * KB);
    put(&data.join("knowledge/abc/lessons.json"), 2 * KB);
    put(&data.join("vault/notes/plan.md"), KB);
    put(&data.join("runs/r-1/result.json"), 3 * KB);
    put(&data.join("runs/r-1/patch.diff"), 4 * KB);
    put(&data.join("cache/results.bin"), 6 * KB);
    put(&data.join("instances/2.lock"), 0);
    put(&data.join("limits.json"), 100);
    // A folder in projects/ that throng did not make (a data folder the user
    // pointed somewhere shared): never measured, never deleted.
    let foreign = projects.join("my-code");
    put(&foreign.join("src/main.rs"), KB);
    let foreign_before = hashes(&foreign, None);
    let outside = hashes(&data, Some("projects"));
    assert_eq!(outside.len(), 8);
    let held_before = (hashes(&projects.join("4444444444444444"), None), hashes(&projects.join("5555555555555555-i2"), None));
    assert_eq!(size(&projects), 1501 * KB as u64);

    let holder = hold(&format!("project={}|instance={}", projects.join("4444444444444444").display(), data.join("instances/2.lock").display()));

    // Dry run at 1.3 MB: only the least recently used idle folder would go.
    let (_, out) = gc(&data, &["--dry-run", "--max-gb", "0.0013", "--json"]);
    assert_eq!(evicted(&out), vec!["1111111111111111"]);
    // Dry run at 0.7 MB: all three idle folders would go, nothing is deleted.
    let (_, out) = gc(&data, &["--dry-run", "--max-gb", "0.0007"]);
    assert_eq!(out.matches("would delete").count(), 3, "{out}");
    assert!(out.contains("(dry run: nothing deleted)"), "{out}");
    assert_eq!(size(&projects), 1501 * KB as u64);
    for n in ["1111111111111111", "2222222222222222", "3333333333333333-i4", "4444444444444444", "5555555555555555-i2"] {
        assert!(projects.join(n).is_dir(), "dry run deleted {n}");
    }

    // The real run at 0.7 MB.
    let (_, out) = gc(&data, &["--max-gb", "0.0007", "--json"]);
    let mut gone = evicted(&out);
    gone.sort();
    assert_eq!(gone, vec!["1111111111111111", "2222222222222222", "3333333333333333-i4"], "{out}");
    for n in ["1111111111111111", "2222222222222222", "3333333333333333-i4"] {
        assert!(!projects.join(n).exists(), "{n} is still there");
    }
    assert_eq!((hashes(&projects.join("4444444444444444"), None), hashes(&projects.join("5555555555555555-i2"), None)), held_before);
    assert!(size(&projects) <= 700 * KB as u64, "projects/ is {} bytes", size(&projects));

    drop(holder);
    assert_eq!(hashes(&data, Some("projects")), outside, "a file outside projects/ changed");

    // With the second process gone, nothing holds the other two.
    let (_, out) = gc(&data, &["--max-gb", "0", "--json"]);
    assert_eq!(evicted(&out).len(), 2, "{out}");
    assert!(!out.contains("my-code"), "{out}");
    assert_eq!(size(&projects), KB as u64);
    assert_eq!(hashes(&foreign, None), foreign_before, "a folder throng did not make changed");
    assert_eq!(hashes(&data, Some("projects")), outside, "a file outside projects/ changed");
}
