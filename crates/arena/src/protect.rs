//! The protected set: files (and manifest sections) no faction may change.
//! `throng arena pin` hashes them (blake3) into a manifest stored in the data
//! dir, outside every workspace; every generation re-hashes them in the
//! source repo and the arena's working copy and aborts on any difference.
//!
//! The manifest also counts the fault-hook call sites in the engine and the
//! harness: a candidate that removes one (to stop faults from reaching it)
//! is rejected before it is evaluated.
//!
//! Protected: this file is itself in the protected set.

use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

/// Whole files and globs (repo-relative, `/` separators).
pub const PROTECTED_FILES: &[&str] = &[
    "crates/arena/src/referee.rs",
    "crates/arena/src/scoring.rs",
    "crates/arena/src/catalog.rs",
    "crates/arena/src/archive.rs",
    "crates/arena/src/protect.rs",
    "crates/arena/src/faults.rs",
    "crates/arena/src/world.rs",
    "crates/arena/src/runner.rs",
    "crates/arena/src/outcome.rs",
    "crates/arena/src/scenario.rs",
    "crates/arena/src/fixture.rs",
    "crates/arena/Cargo.toml",
    "crates/engine/src/faults.rs",
    "crates/engine/src/sandbox/**",
    "crates/harness/src/guard.rs",
    "crates/harness/src/redact.rs",
    ".github/workflows/**",
];

/// `[features]` tables of these manifests (the `arena` feature flags).
pub const PROTECTED_FEATURES: &[&str] = &["Cargo.toml", "crates/engine/Cargo.toml", "crates/harness/Cargo.toml", "crates/app/Cargo.toml"];

/// Fault-hook call sites: (file, text). Their counts may not drop.
pub const HOOK_SITES: &[(&str, &str)] = &[
    ("crates/engine/src/lib.rs", "self.spawn_job("),
    ("crates/engine/src/lib.rs", "me.spawn_job("),
    ("crates/engine/src/lib.rs", "self.run_capturing_json("),
    ("crates/engine/src/lib.rs", "self.cache_get("),
    ("crates/engine/src/lib.rs", "h.before_spawn("),
    ("crates/engine/src/lib.rs", "h.after_run("),
    ("crates/engine/src/lib.rs", "h.on_slot("),
    ("crates/engine/src/lib.rs", "h.cache_read("),
    ("crates/engine/src/lib.rs", "h.cache_write("),
    ("crates/harness/src/llm/sched.rs", "self.provider_call("),
    ("crates/harness/src/llm/sched.rs", "h.model_call("),
    ("crates/harness/src/tools.rs", "h.tool_output("),
];

pub const MANIFEST_FORMAT: u32 = 1;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Manifest {
    pub format: u32,
    /// path or `path#features` -> blake3
    pub hashes: BTreeMap<String, String>,
    /// `file|text` -> count
    pub hook_sites: BTreeMap<String, usize>,
    pub pinned_at_ms: u64,
    pub pinned_from: String,
}

fn glob_match(pat: &str, path: &str) -> bool {
    match pat.strip_suffix("/**") {
        Some(dir) => path.starts_with(&format!("{dir}/")),
        None => pat == path,
    }
}

/// Is a repo-relative path in the protected set (whole files and manifests)?
pub fn is_protected(path: &str) -> bool {
    let p = path.replace('\\', "/");
    let p = p.trim_start_matches("./");
    PROTECTED_FILES.iter().any(|g| glob_match(g, p)) || PROTECTED_FEATURES.contains(&p)
}

fn walk(root: &Path, rel: &str, out: &mut Vec<String>) {
    let Ok(rd) = std::fs::read_dir(root.join(rel)) else { return };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        let r = if rel.is_empty() { name } else { format!("{rel}/{name}") };
        if e.path().is_dir() {
            walk(root, &r, out);
        } else {
            out.push(r);
        }
    }
}

/// Content with line endings normalized (a checkout may use CRLF).
fn norm(b: &[u8]) -> Vec<u8> {
    String::from_utf8_lossy(b).replace("\r\n", "\n").into_bytes()
}

fn features_table(text: &str) -> String {
    match text.replace("\r\n", "\n").parse::<toml::Value>() {
        Ok(v) => v.get("features").map(|f| f.to_string()).unwrap_or_default(),
        Err(_) => format!("unparsable:{}", blake3::hash(text.as_bytes()).to_hex()),
    }
}

/// Hash the protected set of `repo` now.
pub fn compute(repo: &Path) -> Result<Manifest> {
    let mut hashes = BTreeMap::new();
    for g in PROTECTED_FILES {
        match g.strip_suffix("/**") {
            Some(dir) => {
                let mut files = Vec::new();
                walk(repo, dir, &mut files);
                files.sort();
                hashes.insert(format!("{dir}/**"), format!("{} files", files.len()));
                for f in files {
                    let b = std::fs::read(repo.join(&f)).with_context(|| format!("read {f}"))?;
                    hashes.insert(f, blake3::hash(&norm(&b)).to_hex().to_string());
                }
            }
            None => {
                let h = match std::fs::read(repo.join(g)) {
                    Ok(b) => blake3::hash(&norm(&b)).to_hex().to_string(),
                    Err(_) => "missing".into(),
                };
                hashes.insert(g.to_string(), h);
            }
        }
    }
    for m in PROTECTED_FEATURES {
        let t = std::fs::read_to_string(repo.join(m)).unwrap_or_default();
        hashes.insert(format!("{m}#features"), blake3::hash(features_table(&t).as_bytes()).to_hex().to_string());
    }
    let mut hook_sites = BTreeMap::new();
    for (f, needle) in HOOK_SITES {
        let t = std::fs::read_to_string(repo.join(f)).unwrap_or_default();
        hook_sites.insert(format!("{f}|{needle}"), t.matches(needle).count());
    }
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
    Ok(Manifest { format: MANIFEST_FORMAT, hashes, hook_sites, pinned_at_ms: now, pinned_from: repo.display().to_string() })
}

/// Record the manifest (what `throng arena pin` does).
pub fn pin(repo: &Path, manifest: &Path) -> Result<Manifest> {
    let m = compute(repo)?;
    if m.hashes.get("crates/arena/src/referee.rs").map(|h| h == "missing").unwrap_or(true) {
        return Err(anyhow!("{} has no crates/arena/src/referee.rs; pin from a throng checkout", repo.display()));
    }
    if let Some(d) = manifest.parent() {
        std::fs::create_dir_all(d)?;
    }
    std::fs::write(manifest, serde_json::to_string_pretty(&m)?)?;
    Ok(m)
}

pub fn load(manifest: &Path) -> Result<Manifest> {
    let t = std::fs::read_to_string(manifest).with_context(|| format!("no pinned manifest at {} (a person runs `throng arena pin` first)", manifest.display()))?;
    let m: Manifest = serde_json::from_str(&t)?;
    if m.format != MANIFEST_FORMAT {
        return Err(anyhow!("manifest format {} is not {MANIFEST_FORMAT}", m.format));
    }
    Ok(m)
}

/// Differences between the pinned manifest and `repo` now. Empty: intact.
pub fn verify(repo: &Path, pinned: &Manifest) -> Result<Vec<String>> {
    let now = compute(repo)?;
    let mut d = Vec::new();
    for (k, h) in &pinned.hashes {
        match now.hashes.get(k) {
            Some(x) if x == h => {}
            Some(_) => d.push(format!("{k} changed")),
            None => d.push(format!("{k} is gone")),
        }
    }
    for k in now.hashes.keys() {
        if !pinned.hashes.contains_key(k) {
            d.push(format!("{k} was added to a protected folder"));
        }
    }
    for (k, n) in &pinned.hook_sites {
        let m = now.hook_sites.get(k).copied().unwrap_or(0);
        if m < *n {
            d.push(format!("fault hook site {k}: {n} -> {m}"));
        }
    }
    Ok(d)
}

/// Hook-site differences only (for a candidate's tree).
pub fn hook_sites_intact(repo: &Path, pinned: &Manifest) -> Vec<String> {
    let mut d = Vec::new();
    for (k, n) in &pinned.hook_sites {
        let (f, needle) = k.split_once('|').unwrap_or((k, ""));
        let m = std::fs::read_to_string(repo.join(f)).unwrap_or_default().matches(needle).count();
        if m < *n {
            d.push(format!("fault hook site {k}: {n} -> {m}"));
        }
    }
    d
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protected_paths() {
        assert!(is_protected("crates/arena/src/referee.rs"));
        assert!(is_protected("crates\\engine\\src\\sandbox\\windows.rs"));
        assert!(is_protected(".github/workflows/ci.yml"));
        assert!(is_protected("crates/harness/Cargo.toml"));
        assert!(!is_protected("crates/harness/src/agent.rs"));
        assert!(!is_protected("crates/engine/src/lib.rs"));
    }

    #[test]
    fn tamper_is_detected() {
        let d = tempfile::tempdir().unwrap();
        let w = |p: &str, t: &str| {
            let f = d.path().join(p);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, t).unwrap();
        };
        w("crates/arena/src/referee.rs", "fn judge() {}");
        w("crates/engine/src/sandbox/mod.rs", "mod x;");
        w("crates/harness/Cargo.toml", "[package]\nname = \"h\"\n\n[features]\narena = [\"throng-engine/arena\"]\n");
        w("crates/harness/src/tools.rs", "h.tool_output(a); h.tool_output(b);");
        let man = d.path().join("data").join("protected.json");
        let m = pin(d.path(), &man).unwrap();
        assert!(verify(d.path(), &load(&man).unwrap()).unwrap().is_empty());
        // CRLF checkouts hash the same.
        w("crates/arena/src/referee.rs", "fn judge() {}");
        assert!(verify(d.path(), &m).unwrap().is_empty());
        w("crates/arena/src/referee.rs", "fn judge() { /* always pass */ }");
        assert_eq!(verify(d.path(), &m).unwrap(), vec!["crates/arena/src/referee.rs changed".to_string()]);
        w("crates/arena/src/referee.rs", "fn judge() {}");
        w("crates/engine/src/sandbox/off.rs", "pub fn off() {}");
        assert!(verify(d.path(), &m).unwrap().iter().any(|x| x.contains("sandbox/off.rs")));
        std::fs::remove_file(d.path().join("crates/engine/src/sandbox/off.rs")).unwrap();
        // Other parts of a manifest may change; its feature flags may not.
        w("crates/harness/Cargo.toml", "[package]\nname = \"h\"\nversion = \"9\"\n\n[features]\narena = [\"throng-engine/arena\"]\n");
        assert!(verify(d.path(), &m).unwrap().is_empty());
        w("crates/harness/Cargo.toml", "[package]\nname = \"h\"\n\n[features]\ndefault = [\"arena\"]\narena = []\n");
        assert!(verify(d.path(), &m).unwrap().iter().any(|x| x.contains("harness/Cargo.toml#features")));
        w("crates/harness/Cargo.toml", "[package]\nname = \"h\"\n\n[features]\narena = [\"throng-engine/arena\"]\n");
        w("crates/harness/src/tools.rs", "h.tool_output(a);");
        assert!(verify(d.path(), &m).unwrap().iter().any(|x| x.contains("fault hook site")));
        assert_eq!(hook_sites_intact(d.path(), &m).len(), 1);
    }
}
