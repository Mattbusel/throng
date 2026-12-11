//! AG3xx: newly added dependencies that do not exist on their registry
//! (AG301) or were first published very recently (AG302).

use crate::finding::{Finding, Severity};
use crate::registry::{Ecosystem, PackageStatus, Registry};
use crate::scan::ScanContext;
use crate::text::find_line_where;
use regex::Regex;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

/// Number of concurrent registry lookups.
const CONCURRENCY: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Manifest {
    PackageJson,
    Requirements,
    Pyproject,
    CargoToml,
}

impl Manifest {
    pub fn ecosystem(self) -> Ecosystem {
        match self {
            Manifest::PackageJson => Ecosystem::Npm,
            Manifest::Requirements | Manifest::Pyproject => Ecosystem::PyPI,
            Manifest::CargoToml => Ecosystem::Crates,
        }
    }
}

pub fn manifest_kind(rel: &str) -> Option<Manifest> {
    let name = rel.rsplit('/').next().unwrap_or(rel);
    match name {
        "package.json" => Some(Manifest::PackageJson),
        "pyproject.toml" => Some(Manifest::Pyproject),
        "Cargo.toml" => Some(Manifest::CargoToml),
        n if n.starts_with("requirements") && n.ends_with(".txt") => Some(Manifest::Requirements),
        _ => None,
    }
}

static NPM_NAME_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?:@[A-Za-z0-9][\w.\-]*/)?[A-Za-z0-9][\w.\-]*$").unwrap());
static PY_NAME_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*([A-Za-z0-9][A-Za-z0-9._\-]*)").unwrap());
static CRATE_NAME_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z][A-Za-z0-9_\-]*$").unwrap());

/// Normalize a PyPI project name (PEP 503).
pub fn normalize_py(name: &str) -> String {
    let lower = name.to_ascii_lowercase();
    let mut out = String::new();
    let mut prev_sep = false;
    for c in lower.chars() {
        if matches!(c, '-' | '_' | '.') {
            if !prev_sep {
                out.push('-');
            }
            prev_sep = true;
        } else {
            out.push(c);
            prev_sep = false;
        }
    }
    out
}

/// Dependency names declared in a manifest (registry deps only).
pub fn parse(kind: Manifest, text: &str) -> BTreeSet<String> {
    match kind {
        Manifest::PackageJson => parse_package_json(text),
        Manifest::Requirements => parse_requirements(text),
        Manifest::Pyproject => parse_pyproject(text),
        Manifest::CargoToml => parse_cargo(text),
    }
}

pub fn parse_package_json(text: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let Ok(json) = serde_json::from_str::<serde_json::Value>(text) else {
        return out;
    };
    for sec in [
        "dependencies",
        "devDependencies",
        "optionalDependencies",
        "peerDependencies",
    ] {
        let Some(obj) = json.get(sec).and_then(|v| v.as_object()) else {
            continue;
        };
        for (name, spec) in obj {
            let spec = spec.as_str().unwrap_or("");
            let non_registry = [
                "file:",
                "link:",
                "workspace:",
                "portal:",
                "git",
                "http:",
                "https:",
                "github:",
            ]
            .iter()
            .any(|p| spec.starts_with(p))
                || (spec.contains('/') && !spec.starts_with("npm:"));
            if non_registry {
                continue;
            }
            let real = match spec.strip_prefix("npm:") {
                Some(alias) => {
                    let at = if let Some(r) = alias.strip_prefix('@') {
                        r.find('@').map(|i| i + 1)
                    } else {
                        alias.find('@')
                    };
                    at.map(|i| alias[..i].to_string())
                        .unwrap_or_else(|| alias.to_string())
                }
                None => name.clone(),
            };
            if NPM_NAME_RE.is_match(&real) {
                out.insert(real);
            }
        }
    }
    out
}

/// Extract the project name from a PEP 508 requirement string.
fn pep508_name(req: &str) -> Option<String> {
    let r = req.trim();
    if r.is_empty()
        || r.starts_with('#')
        || r.starts_with('-')
        || r.contains("://")
        || r.starts_with('.')
        || r.starts_with('/')
    {
        return None;
    }
    // `name @ url` direct references are not registry packages.
    if let Some((_, after)) = r.split_once('@') {
        if after.trim_start().contains("://") || after.trim_start().starts_with("file:") {
            return None;
        }
    }
    PY_NAME_RE
        .captures(r)
        .map(|c| normalize_py(c.get(1).unwrap().as_str()))
}

pub fn parse_requirements(text: &str) -> BTreeSet<String> {
    text.lines()
        .map(|l| l.split(" #").next().unwrap_or(l))
        .filter_map(pep508_name)
        .collect()
}

pub fn parse_pyproject(text: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let Ok(doc) = text.parse::<toml::Table>() else {
        return out;
    };
    let strs = |v: Option<&toml::Value>| -> Vec<String> {
        v.and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default()
    };
    if let Some(project) = doc.get("project").and_then(|v| v.as_table()) {
        out.extend(
            strs(project.get("dependencies"))
                .iter()
                .filter_map(|s| pep508_name(s)),
        );
        if let Some(opt) = project
            .get("optional-dependencies")
            .and_then(|v| v.as_table())
        {
            for v in opt.values() {
                out.extend(strs(Some(v)).iter().filter_map(|s| pep508_name(s)));
            }
        }
    }
    if let Some(groups) = doc.get("dependency-groups").and_then(|v| v.as_table()) {
        for v in groups.values() {
            out.extend(strs(Some(v)).iter().filter_map(|s| pep508_name(s)));
        }
    }
    if let Some(poetry) = doc
        .get("tool")
        .and_then(|t| t.get("poetry"))
        .and_then(|v| v.as_table())
    {
        let mut tables: Vec<&toml::Table> = Vec::new();
        for k in ["dependencies", "dev-dependencies"] {
            if let Some(t) = poetry.get(k).and_then(|v| v.as_table()) {
                tables.push(t);
            }
        }
        if let Some(groups) = poetry.get("group").and_then(|v| v.as_table()) {
            for g in groups.values() {
                if let Some(t) = g.get("dependencies").and_then(|v| v.as_table()) {
                    tables.push(t);
                }
            }
        }
        for t in tables {
            for (name, spec) in t {
                if name == "python" {
                    continue;
                }
                if let Some(st) = spec.as_table() {
                    if st.contains_key("path") || st.contains_key("git") || st.contains_key("url") {
                        continue;
                    }
                }
                out.insert(normalize_py(name));
            }
        }
    }
    out
}

pub fn parse_cargo(text: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let Ok(doc) = text.parse::<toml::Table>() else {
        return out;
    };
    let mut tables: Vec<&toml::Table> = Vec::new();
    for k in ["dependencies", "dev-dependencies", "build-dependencies"] {
        if let Some(t) = doc.get(k).and_then(|v| v.as_table()) {
            tables.push(t);
        }
    }
    if let Some(t) = doc
        .get("workspace")
        .and_then(|w| w.get("dependencies"))
        .and_then(|v| v.as_table())
    {
        tables.push(t);
    }
    if let Some(targets) = doc.get("target").and_then(|v| v.as_table()) {
        for tt in targets.values() {
            for k in ["dependencies", "dev-dependencies", "build-dependencies"] {
                if let Some(t) = tt.get(k).and_then(|v| v.as_table()) {
                    tables.push(t);
                }
            }
        }
    }
    for t in tables {
        for (name, spec) in t {
            let mut real = name.clone();
            if let Some(st) = spec.as_table() {
                if st.contains_key("path")
                    || st.contains_key("git")
                    || st.get("workspace").and_then(|v| v.as_bool()) == Some(true)
                {
                    continue;
                }
                if let Some(r) = st.get("registry").and_then(|v| v.as_str()) {
                    if r != "crates-io" {
                        continue;
                    }
                }
                if let Some(p) = st.get("package").and_then(|v| v.as_str()) {
                    real = p.to_string();
                }
            }
            if CRATE_NAME_RE.is_match(&real) {
                out.insert(real);
            }
        }
    }
    out
}

/// Find the line declaring `name` in a manifest.
fn dep_line(kind: Manifest, text: &str, name: &str) -> usize {
    let lname = name.to_ascii_lowercase();
    let found = match kind {
        Manifest::PackageJson => {
            let n = format!("\"{name}\"");
            find_line_where(text, 1, |l| {
                l.contains(&n) && l.contains(':') && !l.trim_start().starts_with("\"name\"")
            })
        }
        Manifest::Requirements | Manifest::Pyproject => find_line_where(text, 1, |l| {
            let t = l.trim_start().trim_start_matches(['"', '\'']);
            let tl = t.to_ascii_lowercase();
            pep508_name(&tl).is_some_and(|n| n == lname)
                || tl.starts_with(&lname)
                    && tl[lname.len()..].starts_with([' ', '=', '"', '<', '>', '~', '!', '[', ';'])
        }),
        Manifest::CargoToml => find_line_where(text, 1, |l| {
            let t = l.trim_start();
            (t.starts_with(name) && t[name.len()..].trim_start().starts_with(['=', '.']))
                || t.contains(&format!("dependencies.{name}]"))
                || t.contains(&format!("package = \"{name}\""))
        }),
    };
    found.unwrap_or(1)
}

struct Added {
    eco: Ecosystem,
    name: String,
    manifest: String,
    line: usize,
}

pub fn check(ctx: &ScanContext) -> Vec<Finding> {
    let manifests: Vec<(&String, Manifest)> = ctx
        .files
        .iter()
        .filter_map(|r| manifest_kind(r).map(|k| (r, k)))
        .collect();
    if manifests.is_empty() {
        return Vec::new();
    }

    // Choose the baseline revision.
    let base: Option<String> = ctx.git.as_ref().and_then(|g| match &ctx.opts.base {
        Some(r) => {
            let mb = g.merge_base("HEAD", r);
            if mb.is_none() {
                ctx.note(format!("--base {r}: could not compute merge-base with HEAD; treating all dependencies as added"));
            }
            mb
        }
        None => g.rev_parse("HEAD~1"),
    });

    let mut added: Vec<Added> = Vec::new();
    for (rel, kind) in manifests {
        let Some(text) = ctx.read(rel) else { continue };
        let current = parse(kind, &text);
        let previous = match (&ctx.git, &base) {
            (Some(g), Some(b)) => g
                .show_file(b, rel)
                .map(|t| parse(kind, &t))
                .unwrap_or_default(),
            _ => BTreeSet::new(),
        };
        for name in current.difference(&previous) {
            added.push(Added {
                eco: kind.ecosystem(),
                name: name.clone(),
                manifest: rel.clone(),
                line: dep_line(kind, &text, name),
            });
        }
    }
    if added.is_empty() {
        return Vec::new();
    }

    let Some(registry) = ctx.registry.filter(|_| !ctx.opts.no_network) else {
        ctx.note(format!(
            "--no-network: skipped registry checks (AG301/AG302) for {} added dependenc{}",
            added.len(),
            if added.len() == 1 { "y" } else { "ies" }
        ));
        return Vec::new();
    };

    let unique: BTreeSet<(Ecosystem, String)> =
        added.iter().map(|a| (a.eco, a.name.clone())).collect();
    let results = lookup_all(registry, unique.into_iter().collect());

    let mut out = Vec::new();
    let mut unknown = 0usize;
    for a in &added {
        match results.get(&(a.eco, a.name.clone())) {
            Some(PackageStatus::NotFound) => out.push(Finding::new(
                "AG301",
                Severity::Error,
                a.manifest.as_str(),
                a.line,
                format!(
                    "Dependency `{}` was added but does not exist on {}. It may be a hallucinated name; an attacker can register it at any time (slopsquatting). Verify the intended package before installing.",
                    a.name,
                    a.eco.label()
                ),
            )),
            Some(PackageStatus::Exists { created_days: Some(c) }) => {
                let age = ctx.opts.today_days - c;
                if age < ctx.opts.min_age_days {
                    out.push(Finding::new(
                        "AG302",
                        Severity::Warning,
                        a.manifest.as_str(),
                        a.line,
                        format!(
                            "Dependency `{}` was added but was first published on {} only {} day{} ago (threshold {}). Confirm it is the package you intended and that its publisher is trustworthy.",
                            a.name,
                            a.eco.label(),
                            age.max(0),
                            if age == 1 { "" } else { "s" },
                            ctx.opts.min_age_days
                        ),
                    ));
                }
            }
            Some(PackageStatus::Exists { created_days: None }) => {}
            Some(PackageStatus::Unknown(e)) => {
                unknown += 1;
                ctx.note(format!("registry lookup failed for {} `{}`: {e}", a.eco.label(), a.name));
            }
            None => {}
        }
    }
    if unknown > 0 {
        ctx.note(format!(
            "{unknown} registry lookup(s) failed; AG301/AG302 results may be incomplete"
        ));
    }
    out
}

fn lookup_all(
    registry: &dyn Registry,
    pkgs: Vec<(Ecosystem, String)>,
) -> BTreeMap<(Ecosystem, String), PackageStatus> {
    let queue = std::sync::Mutex::new(pkgs.into_iter());
    let results = std::sync::Mutex::new(BTreeMap::new());
    std::thread::scope(|s| {
        for _ in 0..CONCURRENCY {
            s.spawn(|| {
                loop {
                    let next = queue.lock().unwrap().next();
                    let Some((eco, name)) = next else { break };
                    let st = registry.lookup(eco, &name);
                    results.lock().unwrap().insert((eco, name), st);
                }
            });
        }
    });
    results.into_inner().unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(v: &[&str]) -> BTreeSet<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn package_json() {
        let t = r#"{"name":"x","dependencies":{"react":"^18","local":"file:../l","gh":"user/repo","alias":"npm:@scope/real@1.0.0"},
            "devDependencies":{"@types/node":"20"},"peerDependencies":{"vite":"*"},"optionalDependencies":{"fsevents":"2"}}"#;
        assert_eq!(
            parse_package_json(t),
            set(&["@scope/real", "@types/node", "fsevents", "react", "vite"])
        );
    }

    #[test]
    fn requirements() {
        let t = "# c\nrequests==2.31\nFlask_Login>=0.6 # web\n-r other.txt\n-e .\npkg @ https://x/y.whl\nuvicorn[standard]~=0.30\n\n";
        assert_eq!(
            parse_requirements(t),
            set(&["flask-login", "requests", "uvicorn"])
        );
    }

    #[test]
    fn pyproject() {
        let t = r#"
[project]
dependencies = ["httpx>=0.27", "Pydantic"]
[project.optional-dependencies]
dev = ["pytest"]
[tool.poetry.dependencies]
python = "^3.11"
rich = "^13"
mylib = { path = "../mylib" }
[tool.poetry.group.test.dependencies]
hypothesis = "*"
"#;
        assert_eq!(
            parse_pyproject(t),
            set(&["httpx", "hypothesis", "pydantic", "pytest", "rich"])
        );
    }

    #[test]
    fn cargo() {
        let t = r#"
[dependencies]
serde = { version = "1", features = ["derive"] }
local = { path = "../local" }
fromgit = { git = "https://example.com/x" }
inherited = { workspace = true }
renamed = { package = "real-crate", version = "1" }
[dev-dependencies]
tempfile = "3"
[workspace.dependencies]
anyhow = "1"
[target.'cfg(unix)'.dependencies]
libc = "0.2"
"#;
        assert_eq!(
            parse_cargo(t),
            set(&["anyhow", "libc", "real-crate", "serde", "tempfile"])
        );
        assert_eq!(dep_line(Manifest::CargoToml, t, "tempfile"), 9);
        assert_eq!(dep_line(Manifest::CargoToml, t, "real-crate"), 7);
    }

    #[test]
    fn py_normalize() {
        assert_eq!(normalize_py("Foo__Bar.baz"), "foo-bar-baz");
    }
}
