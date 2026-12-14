//! Cargo project model built from a real build's dep-info.
//!
//! After the baseline build, every test binary's `.d` file tells us exactly
//! which source files went into it. That lets the engine key each test unit
//! (lib unit tests, each integration test, bin tests, doctests) on only the
//! files it actually depends on. Editing `tests/foo.rs` then re-runs just
//! `foo`; every other unit is served from the cache. This is sound test
//! impact analysis: we never guess, we read what the compiler recorded.

use crate::tree::{Hash, WorkspaceState};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::Path;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum UnitKind {
    Lib,
    Bin,
    Test,
    Doc,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UnitSpec {
    /// Stable id such as `lib`, `bin:app`, `test:providers_tests`, `doc`.
    pub id: String,
    pub kind: UnitKind,
    pub name: String,
    /// Relative path of the target's root source file (empty for doctests).
    #[serde(default)]
    pub src: String,
    /// Relative paths this unit's binary was compiled from.
    pub deps: BTreeSet<String>,
    /// Whether the unit links the package library (integration tests, bins, doctests).
    pub needs_lib: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct RustModel {
    /// Files every unit depends on (manifests, lockfile, build script, cargo config).
    pub common: BTreeSet<String>,
    /// Sources of the library crate.
    pub lib_deps: BTreeSet<String>,
    pub units: Vec<UnitSpec>,
    /// Crate and target names that belong to the workspace itself. Build
    /// artifacts with these prefixes are never shared between slots.
    pub local_names: BTreeSet<String>,
    /// String literals found in include_str!/include_bytes!/include! calls.
    pub include_literals: BTreeSet<String>,
    pub has_lib: bool,
    /// Workspace with several local packages (ids carry the package name).
    #[serde(default)]
    pub multi: bool,
    /// Package owning the root `tests/` directory.
    #[serde(default)]
    pub root_pkg: String,
    /// Workspace members under the root, as cargo reported them.
    #[serde(default)]
    pub members: Vec<Member>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Member {
    /// Relative directory with a trailing slash; empty for the root package.
    pub dir: String,
    pub package: String,
}

impl Member {
    fn tests_dir(&self) -> String {
        format!("{}tests/", self.dir)
    }
}

/// One compiler-artifact line from `cargo --message-format=json`.
#[derive(Debug, Deserialize)]
pub struct Artifact {
    pub reason: String,
    #[serde(default)]
    pub package_id: String,
    #[serde(default)]
    pub manifest_path: String,
    #[serde(default)]
    pub target: Option<ArtTarget>,
    #[serde(default)]
    pub profile: Option<ArtProfile>,
    #[serde(default)]
    pub filenames: Vec<String>,
    #[serde(default)]
    pub executable: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct ArtTarget {
    pub kind: Vec<String>,
    pub name: String,
    #[serde(default)]
    pub src_path: String,
}

#[derive(Debug, Deserialize)]
pub struct ArtProfile {
    #[serde(default)]
    pub test: bool,
}

pub fn parse_artifacts(lines: &[String]) -> Vec<Artifact> {
    lines.iter().filter_map(|l| serde_json::from_str::<Artifact>(l).ok()).filter(|a| a.reason == "compiler-artifact").collect()
}

pub fn is_local(a: &Artifact) -> bool {
    a.package_id.starts_with("path+file") || a.package_id.contains("(path+file")
}

/// Package name from a cargo `package_id` (any of the three formats).
pub fn package_name(package_id: &str) -> String {
    if let Some((url, frag)) = package_id.split_once('#') {
        if let Some((name, _)) = frag.split_once('@') {
            return name.to_string();
        }
        if !frag.is_empty() && !frag.starts_with(|c: char| c.is_ascii_digit()) {
            return frag.to_string();
        }
        let url = url.trim_end_matches('/');
        return url.rsplit('/').next().unwrap_or(url).to_string();
    }
    package_id.split_whitespace().next().unwrap_or(package_id).to_string()
}

/// True when the artifacts span more than one local package.
pub fn is_multi_package(arts: &[Artifact]) -> bool {
    arts.iter().filter(|a| is_local(a)).map(|a| package_name(&a.package_id)).collect::<BTreeSet<_>>().len() > 1
}

/// Unit id for a given package/kind/target. Single-package ids stay short.
pub fn make_unit_id(kind: &UnitKind, pkg: &str, target: &str, multi: bool) -> String {
    let prefix = match kind {
        UnitKind::Lib => "lib",
        UnitKind::Bin => "bin",
        UnitKind::Test => "test",
        UnitKind::Doc => return "doc".into(),
    };
    match (kind, multi) {
        (UnitKind::Lib, false) => "lib".into(),
        (UnitKind::Lib, true) => format!("lib:{pkg}"),
        (_, false) => format!("{prefix}:{target}"),
        (_, true) => format!("{prefix}:{pkg}:{target}"),
    }
}

fn read_manifest(state: &WorkspaceState, rel: &str) -> Option<toml::Value> {
    toml::from_str(&String::from_utf8_lossy(&state.read(rel).ok()?)).ok()
}

/// The workspace members among the local packages of a build. A package with
/// a test binary is one. In a virtual workspace without `default-members`,
/// which builds every member, so is any other local package under the root.
fn members_of(arts: &[Artifact], slot_root: &Path, state: &WorkspaceState) -> Vec<Member> {
    let root = read_manifest(state, "Cargo.toml");
    let workspace = root.as_ref().and_then(|v| v.get("workspace"));
    let builds_all = root.as_ref().map(|v| v.get("package").is_none()).unwrap_or(false) && workspace.map(|w| w.get("default-members").is_none()).unwrap_or(false);
    let excluded: Vec<String> = workspace.and_then(|w| w.get("exclude")?.as_array()).into_iter().flatten().filter_map(|e| e.as_str()).map(|e| format!("{}/", e.trim_end_matches('/'))).collect();
    let mut out: Vec<Member> = Vec::new();
    for a in arts.iter().filter(|a| is_local(a)) {
        let Some(dir) = rel_of(&a.manifest_path, slot_root).strip_suffix("Cargo.toml").map(str::to_string) else { continue };
        let tested = a.profile.as_ref().map(|p| p.test).unwrap_or(false);
        if (tested || (builds_all && !excluded.iter().any(|e| dir.starts_with(e.as_str())))) && !out.iter().any(|m| m.dir == dir) {
            out.push(Member { dir, package: package_name(&a.package_id) });
        }
    }
    out
}

/// Unit id for a test-profile artifact. `multi` = workspace with several local packages.
pub fn unit_id_for(a: &Artifact, multi: bool) -> Option<(String, UnitKind, String)> {
    let t = a.target.as_ref()?;
    let test = a.profile.as_ref().map(|p| p.test).unwrap_or(false);
    if !test || a.executable.is_none() {
        return None;
    }
    let k = t.kind.first().map(|s| s.as_str()).unwrap_or("");
    let kind = match k {
        "lib" | "rlib" | "dylib" | "cdylib" | "staticlib" | "proc-macro" => UnitKind::Lib,
        "bin" => UnitKind::Bin,
        "test" => UnitKind::Test,
        _ => return None,
    };
    let id = make_unit_id(&kind, &package_name(&a.package_id), &t.name, multi);
    Some((id, kind, t.name.clone()))
}

fn add_name(set: &mut BTreeSet<String>, n: &str) {
    if !n.is_empty() {
        set.insert(n.to_string());
        set.insert(n.replace('-', "_"));
    }
}

/// Which artifacts warm build slots may share: the external packages this
/// build reported, minus every name the workspace's own code uses (from its
/// artifacts and from its manifests and target files, so a local crate that
/// failed to compile is still recognised).
pub fn share_rule(arts: &[Artifact], state: &WorkspaceState) -> crate::slots::ShareRule {
    let mut rule = crate::slots::ShareRule::default();
    for a in arts {
        let set = if is_local(a) { &mut rule.local } else { &mut rule.external };
        add_name(set, &package_name(&a.package_id));
        if let Some(t) = &a.target {
            if !t.kind.iter().any(|k| k == "custom-build") {
                add_name(set, &t.name);
            }
        }
    }
    for n in workspace_names(state) {
        add_name(&mut rule.local, &n);
    }
    rule
}

/// Package and target names declared by the workspace's manifests, plus the
/// targets cargo discovers from file names (tests/, src/bin/, examples/, benches/).
pub fn workspace_names(state: &WorkspaceState) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for (p, _) in state.files() {
        let parts: Vec<&str> = p.split('/').collect();
        let file = parts.last().copied().unwrap_or("");
        if file == "Cargo.toml" {
            let Ok(b) = state.read(&p) else { continue };
            let Ok(v) = toml::from_str::<toml::Value>(&String::from_utf8_lossy(&b)) else { continue };
            for key in ["package", "lib"] {
                if let Some(n) = v.get(key).and_then(|t| t.get("name")).and_then(|n| n.as_str()) {
                    out.insert(n.to_string());
                }
            }
            for key in ["bin", "test", "bench", "example"] {
                for t in v.get(key).and_then(|a| a.as_array()).into_iter().flatten() {
                    if let Some(n) = t.get("name").and_then(|n| n.as_str()) {
                        out.insert(n.to_string());
                    }
                }
            }
            continue;
        }
        let n = parts.len();
        let stem = |f: &str| f.strip_suffix(".rs").map(str::to_string);
        // <dir>/x.rs and <dir>/x/main.rs for each auto-discovered target dir.
        for (i, d) in parts.iter().enumerate() {
            let target_dir = matches!(*d, "tests" | "examples" | "benches") || (*d == "bin" && i > 0 && parts[i - 1] == "src");
            if !target_dir {
                continue;
            }
            if i + 2 == n {
                if let Some(s) = stem(parts[n - 1]) {
                    out.insert(s);
                }
            } else if i + 3 == n && parts[n - 1] == "main.rs" {
                out.insert(parts[i + 1].to_string());
            }
        }
    }
    out
}

/// Parse a makefile-style dep-info file into paths relative to `root`.
pub fn parse_dep_info(text: &str, root: &Path) -> BTreeSet<String> {
    let root_s = norm(&root.to_string_lossy());
    let mut out = BTreeSet::new();
    for (i, line) in text.lines().enumerate() {
        if i == 0 {
            continue;
        }
        let line = line.trim_end();
        let Some(p) = line.strip_suffix(':') else { continue };
        if p.is_empty() || p.contains(": ") {
            continue;
        }
        let p = p.replace("\\ ", " ");
        let pn = norm(&p);
        let absolute = pn.starts_with('/') || pn.as_bytes().get(1) == Some(&b':');
        if !absolute {
            // cargo hands rustc package-relative paths for local crates
            if !pn.starts_with("../") && !pn.starts_with("target/") {
                out.insert(pn.trim_start_matches("./").to_string());
            }
            continue;
        }
        if let Some(rest) = strip_prefix_ci(&pn, &root_s) {
            let rest = rest.trim_start_matches('/');
            if !rest.is_empty() && !rest.starts_with("target/") {
                out.insert(rest.to_string());
            }
        }
    }
    out
}

/// Absolute path to a slash-separated path relative to `root` (empty if outside).
pub fn rel_of(abs: &str, root: &Path) -> String {
    let a = norm(abs);
    for r in root_spellings(root) {
        if let Some(x) = strip_prefix_ci(&a, &r) {
            return x.trim_start_matches('/').to_string();
        }
    }
    String::new()
}

/// Every way the compiler may spell `root`: as given, canonicalized, and with or
/// without macOS's `/private` prefix (`/var` and `/tmp` are symlinks into it, and
/// cargo reports the resolved path for files under a temp root).
fn root_spellings(root: &Path) -> Vec<String> {
    let mut out = vec![norm(&root.to_string_lossy())];
    if let Ok(c) = std::fs::canonicalize(root) {
        let c = norm(&c.to_string_lossy());
        let c = c.strip_prefix("//?/").map(str::to_string).unwrap_or(c);
        if !out.contains(&c) {
            out.push(c);
        }
    }
    for r in out.clone() {
        let alt = match r.strip_prefix("/private/") {
            Some(rest) => format!("/{rest}"),
            None if r.starts_with("/var/") || r.starts_with("/tmp/") => format!("/private{r}"),
            None => continue,
        };
        if !out.contains(&alt) {
            out.push(alt);
        }
    }
    out
}

fn norm(s: &str) -> String {
    s.replace('\\', "/")
}

fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.len() >= prefix.len() && s[..prefix.len()].eq_ignore_ascii_case(prefix) {
        Some(&s[prefix.len()..])
    } else {
        None
    }
}

pub fn dep_info_path(exe_or_lib: &str) -> std::path::PathBuf {
    // deps/foo-HASH.exe -> deps/foo-HASH.d ; deps/libfoo-HASH.rlib -> deps/foo-HASH.d
    let p = Path::new(exe_or_lib);
    let dir = p.parent().unwrap_or(Path::new("."));
    let stem = p.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    let stem = if p.extension().map(|e| e == "rlib" || e == "rmeta").unwrap_or(false) { stem.strip_prefix("lib").unwrap_or(&stem).to_string() } else { stem };
    dir.join(format!("{stem}.d"))
}

/// Collect include_str!/include_bytes!/include! string literals.
pub fn include_literals(src: &str) -> Vec<String> {
    let mut out = Vec::new();
    for mac in ["include_str!", "include_bytes!", "include!"] {
        let mut rest = src;
        while let Some(i) = rest.find(mac) {
            rest = &rest[i + mac.len()..];
            if let Some(q1) = rest.find('"') {
                if q1 < 64 {
                    if let Some(q2) = rest[q1 + 1..].find('"') {
                        let lit = &rest[q1 + 1..q1 + 1 + q2];
                        let clean = lit.replace('\\', "/");
                        let clean = clean.trim_start_matches("../").trim_start_matches("./").to_string();
                        if !clean.is_empty() {
                            out.push(clean);
                        }
                    }
                }
            }
        }
    }
    out
}

impl RustModel {
    /// Build the model from the artifacts of a `cargo test --no-run` in `slot_root`.
    pub fn from_build(arts: &[Artifact], slot_root: &Path, state: &WorkspaceState) -> RustModel {
        let mut m = RustModel::default();
        let multi = is_multi_package(arts);
        m.multi = multi;
        m.members = members_of(arts, slot_root, state);
        for f in state.files() {
            let p = f.0;
            let file = p.rsplit('/').next().unwrap_or(&p);
            if file == "Cargo.toml" || file == "Cargo.lock" || file == "build.rs" || p.starts_with(".cargo/") || file.starts_with("rust-toolchain") {
                m.common.insert(p.clone());
            }
            if p.ends_with(".rs") {
                if let Ok(b) = state.read(&p) {
                    for lit in include_literals(&String::from_utf8_lossy(&b)) {
                        m.include_literals.insert(lit);
                    }
                }
            }
        }
        // Packages `cargo test` builds test targets for. A local library
        // outside them (a path dependency that is not a workspace member) is
        // compiled but `cargo test --doc` does not test it; counting it made a
        // binary-only crate get a doc unit that fails with "no library targets".
        let tested: BTreeSet<&str> = arts.iter().filter(|a| a.profile.as_ref().is_some_and(|p| p.test)).map(|a| a.package_id.as_str()).collect();
        for a in arts.iter().filter(|a| is_local(a)) {
            let Some(t) = a.target.as_ref() else { continue };
            m.local_names.insert(t.name.replace('-', "_"));
            m.local_names.insert(t.name.clone());
            if let Some(pkg) = a.package_id.rsplit('#').next() {
                let name = pkg.split('@').next().unwrap_or(pkg);
                if !name.contains('/') && !name.contains(':') {
                    m.local_names.insert(name.to_string());
                    m.local_names.insert(name.replace('-', "_"));
                }
            }
            let is_test = a.profile.as_ref().map(|p| p.test).unwrap_or(false);
            let kind0 = t.kind.first().map(|s| s.as_str()).unwrap_or("");
            if kind0 == "custom-build" {
                if let Some(f) = a.filenames.first() {
                    if let Ok(txt) = std::fs::read_to_string(dep_info_path(f)) {
                        m.common.extend(parse_dep_info(&txt, slot_root));
                    }
                }
                continue;
            }
            if !is_test && matches!(kind0, "lib" | "rlib" | "dylib" | "cdylib" | "staticlib" | "proc-macro") {
                if tested.contains(a.package_id.as_str()) {
                    m.has_lib = true;
                }
                if let Some(f) = a.filenames.iter().find(|f| f.ends_with(".rlib") || f.ends_with(".rmeta")) {
                    if let Ok(txt) = std::fs::read_to_string(dep_info_path(f)) {
                        m.lib_deps.extend(parse_dep_info(&txt, slot_root));
                    }
                }
                continue;
            }
            if t.src_path.is_empty() || {
                let r = rel_of(&t.src_path, slot_root);
                r.starts_with("src/") || r.starts_with("tests/")
            } {
                if m.root_pkg.is_empty() {
                    m.root_pkg = package_name(&a.package_id);
                }
            }
            if let Some((id, kind, name)) = unit_id_for(a, multi) {
                let exe = a.executable.clone().unwrap_or_default();
                let deps = std::fs::read_to_string(dep_info_path(&exe)).map(|t| parse_dep_info(&t, slot_root)).unwrap_or_default();
                if kind == UnitKind::Lib {
                    m.has_lib = true;
                    m.lib_deps.extend(deps.iter().cloned());
                }
                let needs_lib = kind != UnitKind::Lib;
                let src = rel_of(&t.src_path, slot_root);
                if !m.units.iter().any(|u| u.id == id) {
                    m.units.push(UnitSpec { id, kind, name, src, deps, needs_lib });
                }
            }
        }
        if m.has_lib {
            m.units.push(UnitSpec { id: "doc".into(), kind: UnitKind::Doc, name: "doc".into(), src: String::new(), deps: BTreeSet::new(), needs_lib: true });
        }
        m.units.sort_by(|a, b| a.id.cmp(&b.id));
        m
    }

    fn known(&self, p: &str) -> bool {
        self.common.contains(p) || self.lib_deps.contains(p) || self.units.iter().any(|u| u.deps.contains(p))
    }

    /// Units present in this state: the model's units plus any new top-level
    /// integration test files (of the root package or a workspace member) the
    /// agent created, minus deleted ones.
    pub fn units_for(&self, state: &WorkspaceState) -> Vec<UnitSpec> {
        let mut units: Vec<UnitSpec> = self
            .units
            .iter()
            .filter(|u| match u.kind {
                UnitKind::Test => u.src.is_empty() || state.exists(&u.src),
                _ => true,
            })
            .cloned()
            .collect();
        for p in state.changed() {
            let Some((pkg, tests_dir, name)) = self.new_test_target(&p) else { continue };
            if !state.exists(&p) || !self.autotests(state, &tests_dir) {
                continue;
            }
            let id = make_unit_id(&UnitKind::Test, pkg, name, self.multi);
            if units.iter().any(|u| u.kind == UnitKind::Test && (u.src == p || u.id == id)) {
                continue;
            }
            // The compiler has not told us what a new test includes, so it
            // depends on every helper file below its tests directory.
            let mut deps: BTreeSet<String> = state.files().into_iter().map(|f| f.0).filter(|f| f.strip_prefix(&tests_dir).map(|r| r.contains('/')).unwrap_or(false)).collect();
            deps.insert(p.clone());
            units.push(UnitSpec { id, kind: UnitKind::Test, name: name.to_string(), src: p.clone(), deps, needs_lib: true });
        }
        units.sort_by(|a, b| a.id.cmp(&b.id));
        units
    }

    /// `(package, tests dir, target name)` when `p` is where cargo would
    /// discover an integration test: `<member>/tests/<name>.rs`.
    fn new_test_target<'a>(&'a self, p: &'a str) -> Option<(&'a str, String, &'a str)> {
        let stem = |dir: &str| p.strip_prefix(dir).and_then(|r| r.strip_suffix(".rs")).filter(|n| !n.contains('/'));
        for m in &self.members {
            let dir = m.tests_dir();
            if let Some(name) = stem(&dir) {
                return Some((&m.package, dir, name));
            }
        }
        // A model that knows no members: the top-level tests/ of the root.
        if self.members.is_empty() {
            return stem("tests/").map(|name| (self.root_pkg.as_str(), "tests/".to_string(), name));
        }
        None
    }

    fn autotests(&self, state: &WorkspaceState, tests_dir: &str) -> bool {
        let manifest = format!("{}Cargo.toml", tests_dir.trim_end_matches("tests/"));
        read_manifest(state, &manifest).and_then(|v| v.get("package")?.get("autotests")?.as_bool()).unwrap_or(true)
    }

    /// Changed files the dep-info does not account for, and which units they
    /// must be added to. Conservative: unknown Rust sources taint every unit.
    /// Test-only files come with the member directory whose test units they
    /// taint (empty: all test units).
    fn extras(&self, state: &WorkspaceState) -> (Vec<String>, Vec<(String, String)>) {
        let mut all_units = Vec::new();
        let mut test_units = Vec::new();
        let overlay_literals: BTreeSet<String> =
            state.changed().iter().filter(|p| p.ends_with(".rs")).filter_map(|p| state.read(p).ok()).flat_map(|b| include_literals(&String::from_utf8_lossy(&b))).collect();
        for p in state.changed() {
            if self.known(&p) {
                continue;
            }
            if p.ends_with(".rs") {
                let member = self.members.iter().filter(|m| !m.dir.is_empty()).find(|m| p.starts_with(&m.tests_dir()));
                if let Some(m) = member {
                    // top-level <member>/tests/*.rs are units of their own
                    if self.new_test_target(&p).is_none() || !self.autotests(state, &m.tests_dir()) {
                        test_units.push((m.dir.clone(), p.clone()));
                    }
                } else if let Some(rest) = p.strip_prefix("tests/") {
                    if rest.contains('/') {
                        test_units.push((String::new(), p.clone()));
                    }
                    // top-level tests/*.rs are units of their own
                } else if p.starts_with("examples/") || p.starts_with("benches/") {
                    // not part of any test unit we run
                } else {
                    all_units.push(p.clone());
                }
            } else {
                let referenced = self.include_literals.iter().chain(overlay_literals.iter()).any(|lit| p.ends_with(lit.as_str()) || lit.ends_with(p.rsplit('/').next().unwrap_or(&p)));
                if referenced {
                    all_units.push(p.clone());
                }
            }
        }
        (all_units, test_units)
    }

    /// Content keys of several units in one state.
    pub fn unit_keys(&self, units: &[UnitSpec], state: &WorkspaceState, salt: &[u8]) -> Vec<Hash> {
        let extras = self.extras(state);
        units.iter().map(|u| self.unit_key_with(u, state, salt, &extras)).collect()
    }

    fn unit_key_with(&self, unit: &UnitSpec, state: &WorkspaceState, salt: &[u8], extras: &(Vec<String>, Vec<(String, String)>)) -> Hash {
        let (all_extra, test_extra) = extras;
        let mut files: BTreeSet<String> = BTreeSet::new();
        files.extend(self.common.iter().cloned());
        files.extend(unit.deps.iter().cloned());
        if unit.needs_lib {
            files.extend(self.lib_deps.iter().cloned());
        }
        files.extend(all_extra.iter().cloned());
        if unit.kind == UnitKind::Test {
            files.extend(test_extra.iter().filter(|(dir, _)| unit.src.is_empty() || unit.src.starts_with(dir.as_str())).map(|(_, f)| f.clone()));
        }
        // Safety net: if dep-info was missing for anything this unit needs,
        // key on every Rust source rather than risk a stale cache hit.
        let blind = (unit.kind != UnitKind::Doc && unit.deps.is_empty()) || (unit.needs_lib && self.lib_deps.is_empty());
        if blind {
            for (p, _) in state.files() {
                if p.ends_with(".rs") {
                    files.insert(p);
                }
            }
        }
        let mut h = blake3::Hasher::new();
        h.update(RESULT_FORMAT);
        h.update(salt);
        h.update(unit.id.as_bytes());
        h.update(&[0]);
        for f in files.iter().map(|s| s.as_str()) {
            h.update(f.as_bytes());
            h.update(&[0]);
            match state.hash_of(f) {
                Some(x) => {
                    h.update(&[1]);
                    h.update(&x);
                }
                None => {
                    h.update(&[2]);
                }
            }
        }
        *h.finalize().as_bytes()
    }

    /// Key over every Rust input, for whole-crate profiles (check, clippy, fmt).
    pub fn whole_key(&self, state: &WorkspaceState, salt: &[u8], filter: impl Fn(&str) -> bool) -> Hash {
        let mut h = blake3::Hasher::new();
        h.update(salt);
        let (all_extra, test_extra) = self.extras(state);
        let mut files: BTreeSet<String> = BTreeSet::new();
        for (p, _) in state.files() {
            if p.ends_with(".rs") || self.common.contains(&p) {
                files.insert(p);
            }
        }
        files.extend(self.lib_deps.iter().cloned());
        for u in &self.units {
            files.extend(u.deps.iter().cloned());
        }
        files.extend(all_extra);
        files.extend(test_extra.into_iter().map(|(_, f)| f));
        for f in files.iter().filter(|f| filter(f)) {
            h.update(f.as_bytes());
            h.update(&[0]);
            match state.hash_of(f) {
                Some(x) => {
                    h.update(&[1]);
                    h.update(&x);
                }
                None => {
                    h.update(&[2]);
                }
            }
        }
        *h.finalize().as_bytes()
    }
}

/// Parsed `test result:` line.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct TestCounts {
    pub passed: u32,
    pub failed: u32,
    pub ignored: u32,
    pub filtered: u32,
}

pub fn parse_test_counts(out: &str) -> Option<TestCounts> {
    let mut total: Option<TestCounts> = None;
    for line in out.lines() {
        let Some(rest) = line.trim().strip_prefix("test result: ") else { continue };
        let mut c = TestCounts::default();
        for part in rest.split(';') {
            let part = part.trim().trim_start_matches("ok.").trim_start_matches("FAILED.").trim();
            let mut it = part.split_whitespace();
            let (Some(n), Some(label)) = (it.next(), it.next()) else { continue };
            let Ok(n) = n.parse::<u32>() else { continue };
            match label {
                "passed" => c.passed = n,
                "failed" => c.failed = n,
                "ignored" => c.ignored = n,
                "filtered" => c.filtered = n,
                _ => {}
            }
        }
        let t = total.get_or_insert_with(TestCounts::default);
        t.passed += c.passed;
        t.failed += c.failed;
        t.ignored += c.ignored;
        t.filtered += c.filtered;
    }
    total
}

/// Names of failing tests (`test a::b ... FAILED`).
/// Every failing test named in libtest output: the `test x ... FAILED`
/// progress lines, plus the closing `failures:` list, which survives when the
/// middle of a long output is clipped.
/// Bumped whenever what a cached unit result records changes, so results
/// recorded by an older engine are never served (v2: full failing list,
/// 1 MB of output).
const RESULT_FORMAT: &[u8] = b"unit-result-v2";

pub fn failing_tests(out: &str) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut names: Vec<String> = out
        .lines()
        .filter_map(|l| {
            let l = l.trim();
            let rest = l.strip_prefix("test ")?;
            let name = rest.strip_suffix(" ... FAILED")?;
            Some(name.to_string())
        })
        .filter(|n| seen.insert(n.clone()))
        .collect();
    let lines: Vec<&str> = out.lines().collect();
    if let Some(start) = lines.iter().rposition(|l| l.trim_end() == "failures:") {
        for l in &lines[start + 1..] {
            if l.trim().is_empty() {
                if names.is_empty() {
                    continue;
                }
                break;
            }
            if let Some(n) = l.strip_prefix("    ") {
                let n = n.trim().to_string();
                if !n.contains(' ') && seen.insert(n.clone()) {
                    names.push(n);
                }
            } else {
                break;
            }
        }
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dep_info_relative_paths_from_cargo() {
        let txt = "C:\\t\\deps\\a-1.d: tests\\a.rs\n\ntests\\a.rs:\ntests\\common\\mod.rs:\n";
        let s = parse_dep_info(txt, Path::new("C:\\s"));
        assert_eq!(s.into_iter().collect::<Vec<_>>(), vec!["tests/a.rs".to_string(), "tests/common/mod.rs".to_string()]);
    }

    #[test]
    fn dep_info_parsing_windows_paths() {
        let txt = "C:\\s\\target\\debug\\deps\\a-1.d: C:\\s\\src\\lib.rs C:\\s\\src\\x.rs\n\nC:\\s\\src\\lib.rs:\nC:\\s\\src\\x.rs:\nC:\\Users\\u\\.cargo\\registry\\foo.rs:\n";
        let s = parse_dep_info(txt, Path::new("C:\\s"));
        assert_eq!(s.into_iter().collect::<Vec<_>>(), vec!["src/lib.rs".to_string(), "src/x.rs".to_string()]);
    }

    #[test]
    fn dep_info_path_for_rlib_and_exe() {
        assert!(dep_info_path("/t/deps/libfoo-12.rlib").ends_with("foo-12.d"));
        assert!(dep_info_path("/t/deps/foo-12.exe").ends_with("foo-12.d"));
    }

    #[test]
    fn counts_and_failures() {
        let out = "test a::b ... ok\ntest a::c ... FAILED\ntest result: FAILED. 12 passed; 1 failed; 2 ignored; 0 measured; 0 filtered out; finished in 0.1s\ntest result: ok. 3 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out";
        let c = parse_test_counts(out).unwrap();
        assert_eq!(c, TestCounts { passed: 15, failed: 1, ignored: 2, filtered: 0 });
        assert_eq!(failing_tests(out), vec!["a::c".to_string()]);
        // Clipped output: only the closing list names most failures.
        let clipped = "test a ... FAILED
... [output clipped by throng] ...
failures:
    a
    b
    c

test result: FAILED. 0 passed; 3 failed
";
        assert_eq!(failing_tests(clipped), vec!["a", "b", "c"]);
    }

    #[test]
    fn include_literal_scan() {
        let l = include_literals("const X: &str = include_str!(\"../static/index.html\"); #![doc = include_str!(\"README.md\")]");
        assert_eq!(l, vec!["static/index.html".to_string(), "README.md".to_string()]);
    }
}
