//! `throng scout`: discovery, screening and integration planning of
//! open-source components. See docs/scout.md.
//!
//! * `discover` reproducible API queries into the catalog
//! * `license`  SPDX expression classes
//! * `probe`    measured license and install screens
//! * `plan`     integration goals and status
//!
//! Storage: `<root>/.throng/scout/{catalog.jsonl, probes/, goals/}`.

pub mod discover;
pub mod license;
pub mod plan;
pub mod probe;

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::decide;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Kind {
    RustCrate,
    PythonPkg,
    Binary,
    LeanLib,
    Model,
    Dataset,
    Other,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::RustCrate => "rust-crate",
            Kind::PythonPkg => "python-pkg",
            Kind::Binary => "binary",
            Kind::LeanLib => "lean-lib",
            Kind::Model => "model",
            Kind::Dataset => "dataset",
            Kind::Other => "other",
        }
    }
}

impl std::str::FromStr for Kind {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Kind> {
        serde_json::from_value(Value::String(s.into())).map_err(|_| anyhow!("kind must be rust-crate, python-pkg, binary, lean-lib, model, dataset or other"))
    }
}

/// Who wrote an entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Origin {
    Api,
    Llm,
    Human,
}

/// One API response an entry's facts came from.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Provenance {
    pub query: String,
    pub url: String,
    /// Unix seconds.
    pub fetched_at: u64,
    pub response_blake3: String,
}

/// A string, a list of strings or null.
fn strings<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum S {
        One(String),
        Many(Vec<String>),
    }
    Ok(match Option::<S>::deserialize(d)? {
        None => Vec::new(),
        Some(S::One(s)) => vec![s],
        Some(S::Many(v)) => v,
    })
}

fn list<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<Provenance>, D::Error> {
    Ok(Option::<Vec<Provenance>>::deserialize(d)?.unwrap_or_default())
}

/// One line of `catalog.jsonl`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub id: String,
    pub name: String,
    pub url: String,
    pub kind: Kind,
    #[serde(default)]
    pub package: Option<String>,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub license: Option<String>,
    #[serde(default)]
    pub license_source: Option<String>,
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub domain: Option<String>,
    #[serde(default)]
    pub stars: Option<u64>,
    #[serde(default)]
    pub downloads: Option<u64>,
    #[serde(default)]
    pub last_activity: Option<String>,
    #[serde(default)]
    pub capability: Option<String>,
    #[serde(default)]
    pub integration_point: Option<String>,
    #[serde(default)]
    pub measurable_test: Option<String>,
    #[serde(default)]
    pub windows_install: Option<Value>,
    #[serde(default, deserialize_with = "strings")]
    pub facts_sources: Vec<String>,
    pub origin: Origin,
    #[serde(default, deserialize_with = "list")]
    pub provenance: Vec<Provenance>,
    /// python-pkg: the module to import, when it is not the package name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub module: Option<String>,
    /// A local source folder to install from instead of the registry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Fields throng does not know, kept as written.
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

impl Entry {
    pub fn new(id: &str, name: &str, url: &str, kind: Kind, origin: Origin) -> Entry {
        Entry {
            id: id.into(),
            name: name.into(),
            url: url.into(),
            kind,
            package: None,
            version: None,
            license: None,
            license_source: None,
            language: None,
            domain: None,
            stars: None,
            downloads: None,
            last_activity: None,
            capability: None,
            integration_point: None,
            measurable_test: None,
            windows_install: None,
            facts_sources: Vec::new(),
            origin,
            provenance: Vec::new(),
            module: None,
            path: None,
            extra: BTreeMap::new(),
        }
    }

    fn check(&self) -> Result<()> {
        check_id(&self.id)?;
        if self.name.trim().is_empty() {
            bail!("name is empty");
        }
        if self.url.trim().is_empty() || self.url.chars().any(char::is_whitespace) {
            bail!("url is empty or has spaces");
        }
        Ok(())
    }
}

/// Registry prefixes a package field may carry ("pypi:aideml").
pub const REGISTRY_PREFIXES: [&str; 6] = ["pypi:", "crates:", "crates.io:", "cargo:", "npm:", "hf:"];

/// The package name without a registry prefix.
pub fn strip_registry(package: &str) -> &str {
    let p = package.trim();
    for pre in REGISTRY_PREFIXES {
        if p.len() >= pre.len() && p[..pre.len()].eq_ignore_ascii_case(pre) {
            return p[pre.len()..].trim();
        }
    }
    p
}

/// Ids are path segments and part of the decide slug `scout-<id>`.
pub fn check_id(id: &str) -> Result<()> {
    decide::check_name("id", id)?;
    if id.len() > 90 {
        bail!("id '{id}' is longer than 90 characters");
    }
    Ok(())
}

pub fn dir(root: &Path) -> PathBuf {
    root.join(".throng").join("scout")
}

pub fn catalog_path(root: &Path) -> PathBuf {
    dir(root).join("catalog.jsonl")
}

fn parse_lines(text: &str, shown: &str) -> Result<Vec<(usize, Entry)>> {
    let mut out = Vec::new();
    for (i, line) in text.trim_start_matches('\u{feff}').lines().enumerate().filter(|(_, l)| !l.trim().is_empty()) {
        let at = format!("{shown} line {}", i + 1);
        let e: Entry = serde_json::from_str(line).map_err(|e| anyhow!("{at}: {e}"))?;
        let mut e = e;
        e.package = e.package.map(|p| strip_registry(&p).to_string());
        e.check().map_err(|e| anyhow!("{at}: {e}"))?;
        out.push((i + 1, e));
    }
    Ok(out)
}

/// The catalog, empty when there is none.
pub fn load(root: &Path) -> Result<Vec<Entry>> {
    let p = catalog_path(root);
    match std::fs::read_to_string(&p) {
        Ok(t) => Ok(parse_lines(&t, &p.display().to_string())?.into_iter().map(|x| x.1).collect()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e).with_context(|| format!("read {}", p.display())),
    }
}

fn save(root: &Path, entries: &[Entry]) -> Result<()> {
    let p = catalog_path(root);
    let mut text = String::new();
    for e in entries {
        text.push_str(&serde_json::to_string(e)?);
        text.push('\n');
    }
    let tmp = p.with_extension(format!("{}.tmp", std::process::id()));
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, &p)?;
    Ok(())
}

/// Change the catalog under its lock. Nothing is written if `f` fails.
fn update<T>(root: &Path, f: impl FnOnce(&mut Vec<Entry>) -> Result<T>) -> Result<T> {
    std::fs::create_dir_all(dir(root))?;
    let _lock = decide::Lock::take(&dir(root))?;
    let mut entries = load(root)?;
    let out = f(&mut entries)?;
    save(root, &entries)?;
    Ok(out)
}

/// Urls that name the same thing compare equal.
pub fn url_key(url: &str) -> String {
    let u = url.trim().trim_end_matches('/');
    let u = u.strip_suffix(".git").unwrap_or(u);
    let rest = u.strip_prefix("https://").or_else(|| u.strip_prefix("http://")).unwrap_or(u);
    let rest = rest.strip_prefix("www.").unwrap_or(rest);
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    let host = host.to_ascii_lowercase();
    // These hosts ignore case in paths.
    if ["github.com", "crates.io", "huggingface.co", "pypi.org"].contains(&host.as_str()) {
        format!("{host}/{}", path.to_ascii_lowercase())
    } else {
        format!("{host}/{path}")
    }
}

fn set<T>(old: &mut Option<T>, new: Option<T>, over: bool) {
    if new.is_some() && (over || old.is_none()) {
        *old = new;
    }
}

/// Merge `new` into `old` (same url). API facts beat written ones; written
/// descriptions beat API descriptions. The id stays.
fn merge(old: &mut Entry, new: Entry) {
    let new_api = new.origin == Origin::Api;
    let facts = new_api || (old.origin != Origin::Api && old.provenance.is_empty());
    let desc = !new_api || old.origin == Origin::Api;
    let blank = |s: Option<String>| s.filter(|s| !s.trim().is_empty());
    if desc {
        old.name = new.name;
        old.kind = new.kind;
    }
    if new.license.as_deref().is_some_and(|s| !s.is_empty()) && (facts || old.license.as_deref().is_none_or(str::is_empty)) {
        old.license = new.license;
        old.license_source = new.license_source;
    }
    set(&mut old.package, blank(new.package), facts);
    set(&mut old.version, blank(new.version), facts);
    set(&mut old.language, blank(new.language), facts);
    set(&mut old.last_activity, blank(new.last_activity), facts);
    set(&mut old.stars, new.stars, facts);
    set(&mut old.downloads, new.downloads, facts);
    set(&mut old.domain, blank(new.domain), desc);
    set(&mut old.capability, blank(new.capability), desc);
    set(&mut old.integration_point, blank(new.integration_point), desc);
    set(&mut old.measurable_test, blank(new.measurable_test), desc);
    set(&mut old.windows_install, new.windows_install.filter(|v| !v.is_null()), desc);
    set(&mut old.module, blank(new.module), desc);
    set(&mut old.path, blank(new.path), desc);
    for s in new.facts_sources {
        if !old.facts_sources.contains(&s) {
            old.facts_sources.push(s);
        }
    }
    for p in new.provenance {
        if !old.provenance.contains(&p) {
            old.provenance.push(p);
        }
    }
    old.extra.extend(new.extra);
    if !new_api {
        old.origin = new.origin;
    }
}

/// Add or merge one entry. True if it was new.
fn upsert(entries: &mut Vec<Entry>, mut new: Entry) -> Result<bool> {
    let key = url_key(&new.url);
    if let Some(old) = entries.iter_mut().find(|e| url_key(&e.url) == key) {
        merge(old, new);
        return Ok(false);
    }
    if entries.iter().any(|e| e.id.eq_ignore_ascii_case(&new.id)) {
        if new.origin != Origin::Api {
            bail!("id '{}' already belongs to another url", new.id);
        }
        let h = blake3::hash(key.as_bytes()).to_hex();
        new.id.truncate(81);
        new.id = format!("{}-{}", new.id, &h[..8]);
    }
    entries.push(new);
    Ok(true)
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Merged {
    pub added: usize,
    pub merged: usize,
}

/// Merge entries written elsewhere. One bad line refuses the whole file.
pub fn import(root: &Path, file: &Path) -> Result<Merged> {
    let text = std::fs::read_to_string(file).with_context(|| format!("read {}", file.display()))?;
    let rows = parse_lines(&text, &file.display().to_string())?;
    update(root, |entries| {
        let mut m = Merged::default();
        for (line, e) in rows {
            if upsert(entries, e).map_err(|e| anyhow!("{} line {line}: {e}", file.display()))? {
                m.added += 1;
            } else {
                m.merged += 1;
            }
        }
        Ok(m)
    })
}
