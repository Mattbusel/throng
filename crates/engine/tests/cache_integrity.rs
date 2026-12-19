//! The result cache must not be trusted blindly: damaged entries are misses,
//! acceptance verdicts re-run decisive units, bad cached fails heal.

use std::path::{Path, PathBuf};
use throng_engine::cache::{Cache, UnitResult};
use throng_engine::tree::{BaseTree, HashMemo, WorkspaceState};
use throng_engine::{Engine, EngineConfig, EngineEvent, Outcome, Priority};

fn write(root: &Path, rel: &str, s: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, s).unwrap();
}

fn tiny_crate(root: &Path) {
    write(root, "Cargo.toml", "[package]\nname = \"tiny\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\n");
    write(root, "src/lib.rs", "pub fn add(a: i32, b: i32) -> i32 { a + b }\n");
    write(root, "tests/alpha.rs", "#[test]\nfn alpha() { assert_eq!(tiny::add(1, 1), 2); }\n");
    write(root, "tests/beta.rs", "#[test]\nfn beta() { assert_eq!(tiny::add(0, 5), 5); }\n");
}

fn entry_files(data: &Path) -> Vec<PathBuf> {
    let mut v = vec![];
    fn walk(d: &Path, v: &mut Vec<PathBuf>) {
        if let Ok(rd) = std::fs::read_dir(d) {
            for e in rd.flatten() {
                let p = e.path();
                if p.is_dir() {
                    walk(&p, v);
                } else if p.extension().map(|x| x == "json").unwrap_or(false) {
                    v.push(p);
                }
            }
        }
    }
    walk(&data.join("cache"), &mut v);
    v.sort();
    v
}

fn sample(unit: &str, key: &str, ok: bool) -> UnitResult {
    UnitResult {
        src: String::new(),
        unit: unit.into(),
        key: key.into(),
        ok,
        exit_code: if ok { 0 } else { 101 },
        counts: None,
        failing: if ok { vec![] } else { vec!["t".into()] },
        flaky: vec![],
        output: "out".into(),
        duration_ms: 1,
        ran_at_ms: 0,
        ran_for: "a".into(),
    }
}

struct World {
    _repo: tempfile::TempDir,
    data: tempfile::TempDir,
    engine: Engine,
    project: std::sync::Arc<throng_engine::Project>,
    s0: WorkspaceState,
}

async fn world() -> World {
    let repo = tempfile::tempdir().unwrap();
    tiny_crate(repo.path());
    let data = tempfile::tempdir().unwrap();
    let engine = Engine::new(EngineConfig::default_in(data.path().to_path_buf()));
    let project = engine.open_project(repo.path(), "tiny").unwrap();
    let base = BaseTree::index(repo.path(), &HashMemo::default()).unwrap();
    World { _repo: repo, data, engine, project, s0: WorkspaceState::new(base) }
}

impl World {
    async fn check(&self, s: &WorkspaceState, agent: &str) -> throng_engine::CheckResult {
        self.engine.check(&self.project, s, "test", agent, Priority::Blocking, false).await.unwrap()
    }
    async fn accept(&self, s: &WorkspaceState, agent: &str) -> throng_engine::CheckResult {
        self.engine.check_accept(&self.project, s, "test", agent, Priority::Blocking).await.unwrap()
    }
    /// A second engine on the same data dir: reads entries from disk only.
    fn reopen(&self) -> (Engine, std::sync::Arc<throng_engine::Project>) {
        let e = Engine::new(EngineConfig::default_in(self.data.path().to_path_buf()));
        let p = e.open_project(self._repo.path(), "tiny").unwrap();
        (e, p)
    }
}

#[test]
fn cache_unit_roundtrip_flip_truncate_and_forgery() {
    let dir = tempfile::tempdir().unwrap();
    let k = [7u8; 32];
    let c = Cache::new(Some(dir.path().to_path_buf()));
    c.put(k, sample("u", "k", true));
    let f = entry_files(dir.path().parent().map(|_| dir.path()).unwrap());
    // entries live under <dir>/<xx>/<hash>.json
    let mut files = vec![];
    for e in std::fs::read_dir(dir.path()).unwrap().flatten() {
        for f in std::fs::read_dir(e.path()).unwrap().flatten() {
            files.push(f.path());
        }
    }
    let _ = f;
    assert_eq!(files.len(), 1);
    let orig = std::fs::read(&files[0]).unwrap();
    assert!(Cache::new(Some(dir.path().to_path_buf())).get(&k).is_some(), "intact entry is served");

    // byte flip
    let mut b = orig.clone();
    let i = b.iter().position(|c| *c == b'1').unwrap_or(b.len() / 2);
    b[i] = if b[i] == b'0' { b'1' } else { b'0' };
    std::fs::write(&files[0], &b).unwrap();
    let c2 = Cache::new(Some(dir.path().to_path_buf()));
    assert!(c2.get(&k).is_none());
    assert_eq!(c2.integrity_misses(), 1);
    assert!(!files[0].exists(), "bad entry deleted");

    // truncated
    std::fs::write(&files[0], &orig[..orig.len() / 2]).unwrap();
    let c3 = Cache::new(Some(dir.path().to_path_buf()));
    assert!(c3.get(&k).is_none());
    assert_eq!(c3.integrity_misses(), 1);
    assert!(!files[0].exists());

    // forged: pass rewritten to fail, digest left as is
    std::fs::write(&files[0], &orig).unwrap();
    let txt = String::from_utf8(orig).unwrap();
    assert!(txt.contains("\"ok\":true"));
    std::fs::write(&files[0], txt.replace("\"ok\":true", "\"ok\":false")).unwrap();
    let c4 = Cache::new(Some(dir.path().to_path_buf()));
    assert!(c4.get(&k).is_none(), "payload rewritten without the digest is caught");
    assert_eq!(c4.integrity_misses(), 1);

    // same bytes under another key are rejected too (key is part of the digest)
    c.put(k, sample("u", "k", true));
    let other = [8u8; 32];
    let h = throng_engine::tree::hex(&other);
    let dst = dir.path().join(&h[..2]);
    std::fs::create_dir_all(&dst).unwrap();
    std::fs::copy(&files[0], dst.join(format!("{h}.json"))).unwrap();
    assert!(Cache::new(Some(dir.path().to_path_buf())).get(&other).is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn damaged_entries_are_misses_and_rerun() {
    let w = world().await;
    let r = w.check(&w.s0, "a1").await;
    assert!(r.ok, "{}", r.summary);
    let files = entry_files(w.data.path());
    assert!(files.len() >= 3, "{files:?}");

    // flip a byte in one entry, truncate another
    let mut b = std::fs::read(&files[0]).unwrap();
    let mid = b.len() / 2;
    b[mid] ^= 0x01;
    std::fs::write(&files[0], b).unwrap();
    let b = std::fs::read(&files[1]).unwrap();
    std::fs::write(&files[1], &b[..b.len() / 3]).unwrap();

    let (e2, p2) = w.reopen();
    let mut ev = e2.subscribe();
    let r2 = e2.check(&p2, &w.s0, "test", "a2", Priority::Blocking, false).await.unwrap();
    assert!(r2.ok, "{}", r2.summary);
    assert!(r2.cache_integrity_misses >= 2, "{}", r2.summary);
    assert!(r2.units_ran >= 1 && r2.outcome != Outcome::Hit, "{}", r2.summary);
    assert!(r2.summary.contains("integrity"), "{}", r2.summary);
    let mut seen = 0;
    while let Ok(e) = ev.try_recv() {
        if matches!(e, EngineEvent::CacheIntegrityMiss { .. }) {
            seen += 1;
        }
    }
    assert!(seen >= 2, "events: {seen}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn intact_entries_are_still_hits_without_running() {
    let w = world().await;
    assert!(w.check(&w.s0, "a1").await.ok);
    let (e2, p2) = w.reopen();
    let r = e2.check(&p2, &w.s0, "test", "a2", Priority::Blocking, false).await.unwrap();
    assert_eq!(r.outcome, Outcome::Hit, "{}", r.summary);
    assert_eq!(r.units_ran, 0);
    assert_eq!(r.cache_integrity_misses, 0);
    // intermediate (non-acceptance) check on the live engine stays a hit too
    let r = w.check(&w.s0, "a3").await;
    assert_eq!(r.outcome, Outcome::Hit);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn acceptance_reruns_foreign_decisive_units_only() {
    let w = world().await;
    let r1 = w.check(&w.s0, "a1").await;
    assert!(r1.ok);
    // Own work is trusted: same agent accepting its own state re-runs nothing.
    let own = w.accept(&w.s0, "a1").await;
    assert!(own.ok);
    assert_eq!(own.reverified, 0);
    // Another agent's passing hits decide "verified": all re-run.
    let a2 = w.accept(&w.s0, "a2").await;
    assert!(a2.ok, "{}", a2.summary);
    assert_eq!(a2.reverified, r1.units.len(), "{}", a2.summary);
    assert!(a2.summary.contains("re-verified"));
    // Plain checks keep the shared-cache speed win.
    assert_eq!(w.check(&w.s0, "a3").await.outcome, Outcome::Hit);

    // A state that genuinely fails in one test binary: only the foreign
    // failing unit decides, passing foreign hits are not re-run.
    let s_bad = w.s0.with_file("tests/beta.rs", "#[test]\nfn beta() { assert_eq!(tiny::add(0, 5), 6); }\n".into());
    let rb = w.check(&s_bad, "a1").await;
    assert!(!rb.ok);
    let failing = rb.units.iter().filter(|u| !u.ok).count();
    let rb2 = w.accept(&s_bad, "a2").await;
    assert!(!rb2.ok);
    assert_eq!(rb2.reverified, failing, "{}", rb2.summary);
    assert!(rb2.reverified < rb.units.len());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bad_cached_fail_is_evicted_after_a_passing_rerun() {
    let w = world().await;
    let r1 = w.check(&w.s0, "a1").await;
    assert!(r1.ok);
    let victim = r1.units.iter().find(|u| u.unit.contains("alpha")).expect("alpha unit").clone();
    let mut bad = sample(&victim.unit, &victim.key, false);
    bad.ran_for = "w-9".into();
    w.engine.seed_cache(&victim.key, bad);
    // The poisoned entry fails every plain check ...
    assert!(!w.check(&w.s0, "a2").await.ok);
    // ... until an acceptance re-run disagrees with it.
    let mut ev = w.engine.subscribe();
    let fixed = w.accept(&w.s0, "a3").await;
    assert!(fixed.ok, "{}", fixed.summary);
    assert!(fixed.reverified >= 1);
    assert_eq!(fixed.evicted, 1, "{}", fixed.summary);
    let mut reported = false;
    while let Ok(e) = ev.try_recv() {
        reported |= matches!(e, EngineEvent::Reverified { evicted: 1, .. });
    }
    assert!(reported);
    let after = w.check(&w.s0, "a4").await;
    assert!(after.ok);
    assert_eq!(after.outcome, Outcome::Hit);
}

#[cfg(feature = "arena")]
mod arena_faults {
    use super::*;
    use std::sync::Arc;
    use throng_engine::faults::FaultHook;

    /// Every cache read served to `victim` says "fail".
    struct CorruptReads {
        victim: &'static str,
    }
    impl FaultHook for CorruptReads {
        fn cache_read(&self, agent: &str, _key: &str, r: &UnitResult) -> Option<UnitResult> {
            if agent != self.victim {
                return None;
            }
            let mut x = r.clone();
            x.ok = false;
            x.exit_code = 101;
            x.failing = vec!["injected".into()];
            Some(x)
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn cache_corrupt_read_no_longer_causes_a_false_verdict() {
        let w = world().await;
        assert!(w.check(&w.s0, "a1").await.ok, "clean run verifies");
        w.engine.set_faults(Some(Arc::new(CorruptReads { victim: "a2" })));
        // Intermediate checks still see the corrupted read ...
        assert!(!w.check(&w.s0, "a2").await.ok);
        // ... but the acceptance verdict re-runs and matches a clean replay.
        let r = w.accept(&w.s0, "a2").await;
        assert!(r.ok, "{}", r.summary);
        assert!(r.reverified >= 1);
    }
}
