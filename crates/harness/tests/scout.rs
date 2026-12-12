//! `throng scout`, without the network.

use async_trait::async_trait;
use parking_lot::Mutex;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;
use throng_harness::decide::{self, evidence, Metric, MetricKind, Params, Spec};
use throng_harness::scout::discover::{self, Fetcher, Response};
use throng_harness::scout::license::{classify, Class};
use throng_harness::scout::probe::{self, ProbeConfig};
use throng_harness::scout::{self, plan, Entry, Kind, Origin};

/// A url and its headers.
type Request = (String, Vec<(String, String)>);

/// Canned responses by url substring; repeated entries are served in order.
#[derive(Default)]
struct Fake {
    routes: Mutex<Vec<(&'static str, Response)>>,
    seen: Mutex<Vec<Request>>,
    slept: Mutex<Vec<Duration>>,
}

impl Fake {
    fn route(self, part: &'static str, status: u16, headers: &[(&str, &str)], body: &str) -> Fake {
        let headers = headers.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        self.routes.lock().push((part, Response { status, headers, body: body.into() }));
        self
    }
}

#[async_trait]
impl Fetcher for Fake {
    async fn get(&self, url: &str, headers: &[(String, String)]) -> anyhow::Result<Response> {
        self.seen.lock().push((url.into(), headers.to_vec()));
        let mut routes = self.routes.lock();
        let i = routes.iter().position(|(p, _)| url.contains(p)).ok_or_else(|| anyhow::anyhow!("no route for {url}"))?;
        let again = routes.iter().skip(i + 1).any(|(p, _)| *p == routes[i].0);
        Ok(if again { routes.remove(i).1 } else { routes[i].1.clone() })
    }
    async fn sleep(&self, d: Duration) {
        self.slept.lock().push(d);
    }
    fn now(&self) -> u64 {
        1000
    }
}

const GITHUB: &str = r#"{"items":[{"full_name":"Acme/Prover","html_url":"https://github.com/Acme/Prover","language":"Lean",
 "license":{"spdx_id":"Apache-2.0"},"stargazers_count":42,"pushed_at":"2026-11-01T00:00:00Z","description":"proves things"},
 {"full_name":"acme/nolicense","html_url":"https://github.com/acme/nolicense","language":"Rust","license":null,"stargazers_count":1}]}"#;
const CRATES: &str = r#"{"crates":[{"name":"egg","max_stable_version":"0.9.5","downloads":1000,"updated_at":"2026-01-01","description":"e-graphs"}]}"#;
const CRATE_VERSION: &str = r#"{"version":{"num":"0.9.5","license":"MIT"}}"#;
const HF: &str = r#"[{"id":"org/model","downloads":7,"likes":3,"tags":["gguf","license:apache-2.0"],"pipeline_tag":"text-generation"}]"#;
const PYPI: &str = r#"{"info":{"name":"z3-solver","version":"4.13.0","license":"MIT License\nlong text","summary":"SMT",
 "classifiers":["License :: OSI Approved :: MIT License"]},"urls":[{"upload_time_iso_8601":"2026-02-02T00:00:00Z"}]}"#;

const QUERIES: &str = r#"
[[query]]
source = "github"
query = "theorem prover"
domain = "theorem proving"
[[query]]
source = "crates"
query = "egraph"
domain = "e-graphs"
[[query]]
source = "huggingface"
query = "math"
domain = "llm"
[[query]]
source = "pypi"
query = "z3-solver"
domain = "SMT"
"#;

fn by_id(root: &Path, id: &str) -> Entry {
    scout::load(root).unwrap().into_iter().find(|e| e.id == id).unwrap_or_else(|| panic!("no entry {id}"))
}

#[tokio::test]
async fn discovery_maps_and_merges_with_provenance() {
    let t = tempfile::tempdir().unwrap();
    let fake = Fake::default()
        .route("api.github.com", 403, &[("x-ratelimit-remaining", "0"), ("x-ratelimit-reset", "1030")], "{}")
        .route("api.github.com", 200, &[], GITHUB)
        .route("/api/v1/crates/egg/0.9.5", 200, &[], CRATE_VERSION)
        .route("crates.io/api/v1/crates?", 200, &[], CRATES)
        .route("huggingface.co", 200, &[], HF)
        .route("pypi.org", 200, &[], PYPI);
    let queries = discover::parse_queries(QUERIES).unwrap();
    let r = discover::discover(t.path(), &fake, &queries, Some("tok")).await.unwrap();
    assert!(r.errors.is_empty(), "{:?}", r.errors);
    assert_eq!((r.counts.added, r.counts.merged), (5, 0));
    // The rate limit waited for the reset; crates.io requests are spaced.
    assert_eq!(*fake.slept.lock(), [31, 1, 1].map(Duration::from_secs));
    for (url, headers) in fake.seen.lock().iter() {
        assert_eq!(headers.iter().any(|h| h.0 == "Authorization"), url.contains("api.github.com"), "{url}");
        assert!(headers.iter().any(|h| h.0 == "User-Agent" && h.1.starts_with("throng-scout")));
    }

    let gh = by_id(t.path(), "gh-acme-prover");
    assert_eq!((gh.kind, gh.license.as_deref(), gh.stars, gh.origin), (Kind::LeanLib, Some("Apache-2.0"), Some(42), Origin::Api));
    assert_eq!(gh.domain.as_deref(), Some("theorem proving"));
    assert_eq!(gh.provenance[0].response_blake3, blake3::hash(GITHUB.as_bytes()).to_hex().to_string());
    assert_eq!((gh.provenance[0].query.as_str(), gh.provenance[0].fetched_at), ("theorem prover", 1000));
    assert_eq!(by_id(t.path(), "gh-acme-nolicense").license, None);
    let egg = by_id(t.path(), "crate-egg");
    assert_eq!((egg.kind, egg.license.as_deref(), egg.version.as_deref(), egg.downloads), (Kind::RustCrate, Some("MIT"), Some("0.9.5"), Some(1000)));
    assert_eq!(egg.provenance.len(), 2);
    assert_eq!(egg.provenance[1].response_blake3, blake3::hash(CRATE_VERSION.as_bytes()).to_hex().to_string());
    let hf = by_id(t.path(), "hf-org-model");
    assert_eq!((hf.kind, hf.license.as_deref()), (Kind::Model, Some("apache-2.0")));
    let z3 = by_id(t.path(), "pypi-z3-solver");
    assert_eq!((z3.kind, z3.license.as_deref(), z3.version.as_deref()), (Kind::PythonPkg, Some("MIT"), Some("4.13.0")));

    // A written entry for the same url (spelled differently) merges into it.
    let file = t.path().join("llm.jsonl");
    std::fs::write(&file, r#"{"id":"prover","name":"Prover","url":"https://GitHub.com/acme/prover.git","kind":"binary","origin":"llm","license":"MIT","capability":"proofs","measurable_test":"solve 10","facts_sources":"readme","note":1}"#).unwrap();
    assert_eq!(scout::import(t.path(), &file).unwrap(), scout::Merged { added: 0, merged: 1 });
    let gh = by_id(t.path(), "gh-acme-prover");
    assert_eq!((gh.kind, gh.origin, gh.capability.as_deref()), (Kind::Binary, Origin::Llm, Some("proofs")));
    // The API's license stands over the written one.
    assert_eq!(gh.license.as_deref(), Some("Apache-2.0"));
    assert_eq!(gh.facts_sources, ["github", "readme"]);
    assert_eq!(gh.extra["note"], 1);

    // Discovering again merges by url, keeps every provenance and the written text.
    let other = Fake::default().route("api.github.com", 200, &[], &GITHUB.replace("42", "43"));
    let r = discover::discover(t.path(), &other, &queries[..1], None).await.unwrap();
    assert_eq!((r.counts.added, r.counts.merged), (0, 2));
    let gh = by_id(t.path(), "gh-acme-prover");
    assert_eq!((gh.stars, gh.capability.as_deref(), gh.origin, gh.provenance.len()), (Some(43), Some("proofs"), Origin::Llm, 2));

    // A failing query is reported and the others still run.
    let broken = Fake::default().route("api.github.com", 500, &[], "").route("huggingface.co", 200, &[], HF);
    let r = discover::discover(t.path(), &broken, &[queries[0].clone(), queries[2].clone()], None).await.unwrap();
    assert_eq!((r.errors.len(), r.counts.merged), (1, 1));
}

#[test]
fn the_default_queries_parse_and_cover_every_source() {
    let q = discover::parse_queries(discover::DEFAULT_QUERIES).unwrap();
    for s in [discover::Source::Github, discover::Source::Crates, discover::Source::Huggingface, discover::Source::Pypi] {
        assert!(q.iter().any(|q| q.source == s));
    }
    for d in ["theorem proving", "SAT", "e-graphs", "CMA-ES", "MCTS", "mutation testing", "prompt optimization"] {
        assert!(q.iter().any(|q| q.domain == d), "{d}");
    }
}

#[test]
fn import_refuses_malformed_lines_with_their_number() {
    let t = tempfile::tempdir().unwrap();
    let good = r#"{"id":"a","name":"A","url":"https://x.test/a","kind":"other","origin":"human"}"#;
    let file = t.path().join("in.jsonl");
    for bad in [
        "not json",
        r#"{"id":"b","name":"B","kind":"other","origin":"human"}"#,
        r#"{"id":"b","name":"B","url":"https://x.test/b","kind":"nope","origin":"human"}"#,
        r#"{"id":"../b","name":"B","url":"https://x.test/b","kind":"other","origin":"human"}"#,
        r#"{"id":"a","name":"B","url":"https://x.test/b","kind":"other","origin":"human"}"#,
    ] {
        std::fs::write(&file, format!("{good}\n{bad}\n")).unwrap();
        let err = format!("{:#}", scout::import(t.path(), &file).unwrap_err());
        assert!(err.contains("line 2"), "{bad}: {err}");
        assert!(scout::load(t.path()).unwrap().is_empty(), "{bad}");
    }
}

#[test]
fn licenses_are_classified() {
    use Class::*;
    for (expr, class, link_ok) in [
        ("MIT", Permissive, true),
        ("apache-2.0", Permissive, true),
        ("BSD-3-Clause", Permissive, true),
        ("MIT OR Apache-2.0", Permissive, true),
        ("MIT/Apache-2.0", Permissive, true),
        ("Apache-2.0 WITH LLVM-exception", Permissive, true),
        ("(MIT OR Apache-2.0) AND CC0-1.0", Permissive, true),
        ("MPL-2.0", WeakCopyleft, true),
        ("LGPL-2.1-or-later", WeakCopyleft, false),
        ("EPL-2.0", WeakCopyleft, false),
        ("LGPL-3.0 OR MPL-2.0", WeakCopyleft, true),
        ("GPL-3.0-only", StrongCopyleft, false),
        ("AGPL-3.0-or-later", StrongCopyleft, false),
        ("GPL-2.0 OR MIT", Permissive, true),
        ("MIT AND GPL-3.0-only", StrongCopyleft, false),
        ("MIT AND Custom", Unknown, false),
        ("NOASSERTION", Unknown, false),
        ("", Unknown, false),
        ("other", Unknown, false),
        ("MIT OR", Unknown, false),
        ("MIT License", Unknown, false),
        ("((MIT)", Unknown, false),
    ] {
        let v = classify(expr);
        assert_eq!((v.class, v.link_ok), (class, link_ok), "{expr:?}");
        assert_eq!(v.process_ok(), class != Unknown, "{expr:?}");
    }
}

fn entry(id: &str, kind: Kind, license: &str) -> Entry {
    let mut e = Entry::new(id, id, &format!("https://x.test/{id}"), kind, Origin::Human);
    e.license = Some(license.into());
    e
}

fn write(path: PathBuf, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn runs(program: &Path, args: &[&str]) -> bool {
    std::process::Command::new(program).args(args).output().is_ok_and(|o| o.status.success())
}

/// A package with its own build backend, so pip needs nothing from the network.
const BACKEND: &str = r#"import os, zipfile

def build_wheel(wheel_directory, config_settings=None, metadata_directory=None):
    name = "scout_tiny-0.1-py3-none-any.whl"
    info = "scout_tiny-0.1.dist-info/"
    with zipfile.ZipFile(os.path.join(wheel_directory, name), "w") as z:
        z.writestr("scout_tiny.py", "VALUE = 1\n")
        z.writestr(info + "METADATA", "Metadata-Version: 2.1\nName: scout-tiny\nVersion: 0.1\n")
        z.writestr(info + "WHEEL", "Wheel-Version: 1.0\nGenerator: t\nRoot-Is-Purelib: true\nTag: py3-none-any\n")
        z.writestr(info + "RECORD", "")
    return name
"#;

#[tokio::test]
async fn the_python_probe_installs_a_local_package() {
    let Some(python) = throng_harness::eval::python::find().filter(|p| runs(p, &["-c", "import venv, ensurepip"])) else {
        eprintln!("skipped: python with venv is missing");
        return;
    };
    let t = tempfile::tempdir().unwrap();
    write(t.path().join("pkg/pyproject.toml"), "[build-system]\nrequires = []\nbuild-backend = \"backend\"\nbackend-path = [\".\"]\n[project]\nname = \"scout-tiny\"\nversion = \"0.1\"\n");
    write(t.path().join("pkg/backend.py"), BACKEND);
    let cfg = ProbeConfig { python: Some(python), ..ProbeConfig::default() };
    let mut e = entry("tiny-py", Kind::PythonPkg, "MIT");
    e.package = Some("scout-tiny".into());
    e.path = Some("pkg".into());
    let row = probe::probe(t.path(), &e, &cfg).await.unwrap();
    let log = std::fs::read_to_string(scout::dir(t.path()).join("probes").join(&row.output_file)).unwrap();
    assert!(row.passed(), "{log}");
    assert_eq!(row.metrics["install_ok"], 1.0);
    assert_eq!(row.output_blake3, blake3::hash(log.as_bytes()).to_hex().to_string());

    e.module = Some("no_such_module".into());
    let row = probe::probe(t.path(), &e, &cfg).await.unwrap();
    assert_eq!(row.metrics["install_ok"], 0.0);
    // Catalog text cannot smuggle code or options into a command.
    e.module = Some("os; print(1)".into());
    assert!(probe::probe(t.path(), &e, &cfg).await.is_err());
    e.module = None;
    e.package = Some("--index-url".into());
    assert!(probe::probe(t.path(), &e, &cfg).await.is_err());
}

#[tokio::test]
async fn the_rust_probe_builds_a_local_crate_and_decide_imports_the_row() {
    if !runs(Path::new("cargo"), &["--version"]) {
        eprintln!("skipped: cargo is missing");
        return;
    }
    let t = tempfile::tempdir().unwrap();
    write(t.path().join("tiny/Cargo.toml"), "[package]\nname = \"scout-tiny\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[workspace]\n");
    write(t.path().join("tiny/src/lib.rs"), "pub fn one() -> u8 { 1 }\n");
    let mut e = entry("tiny-rs", Kind::RustCrate, "MIT OR Apache-2.0");
    e.package = Some("scout-tiny".into());
    e.path = Some("tiny".into());
    let row = probe::probe(t.path(), &e, &ProbeConfig::default()).await.unwrap();
    let log = std::fs::read_to_string(scout::dir(t.path()).join("probes").join(&row.output_file)).unwrap();
    assert!(row.passed(), "{log}");
    assert_eq!((row.metrics["build_ok"], row.metrics["link_ok"]), (1.0, 1.0));
    assert!(row.metrics["secs"] > 0.0);
    assert!(!row.rescore_line().contains("secs"));
    assert_eq!(row.rescore_command, "throng scout probe tiny-rs");

    // A skipped kind gets its own row, and does not spoil the first entry's import.
    let skipped = probe::probe(t.path(), &entry("a-model", Kind::Model, "MIT"), &ProbeConfig::default()).await.unwrap();
    assert_eq!(skipped.metrics["probe_skipped"], 1.0);
    assert_eq!(probe::results(t.path()).unwrap().len(), 2);

    let metric = |n: &str, kind| Metric { name: n.into(), kind };
    let spec = Spec {
        objective: "integrate what builds".into(),
        utility: "build_ok".into(),
        incumbent: "probe".into(),
        metrics: vec![metric("link_ok", MetricKind::Bernoulli), metric("process_ok", MetricKind::Bernoulli), metric("build_ok", MetricKind::Bernoulli), metric("secs", MetricKind::Continuous)],
        constraints: vec![],
        params: Params::default(),
    };
    decide::init(t.path(), "scout-tiny-rs", &spec).unwrap();
    let results = scout::dir(t.path()).join("probes").join("tiny-rs").join("results.jsonl");
    assert_eq!(evidence::import(t.path(), "scout-tiny-rs", &results).unwrap(), 1);
    assert_eq!(evidence::read(t.path(), "scout-tiny-rs").unwrap().rows[0].metrics["build_ok"], 1.0);
}

/// A result row as `probe` writes it.
fn row(id: &str, process_ok: u8, build_ok: u8, secs: f64) -> String {
    let metrics = BTreeMap::from([("link_ok", process_ok as f64), ("process_ok", process_ok as f64), ("build_ok", build_ok as f64), ("secs", secs)]);
    serde_json::json!({"run_id": "r", "suite": probe::SUITE, "task": id, "arm": "probe", "trial": 0, "models": [], "metrics": metrics,
        "output_file": format!("{id}/1.log"), "output_blake3": "x", "rescore_command": "c", "commit": "abc"})
    .to_string()
}

#[test]
fn plan_writes_goals_for_passing_entries_cheapest_first() {
    let t = tempfile::tempdir().unwrap();
    let file = t.path().join("in.jsonl");
    let ids = ["slow", "quick", "broken", "unlicensed", "unprobed", "gpl"];
    let lines: Vec<String> = ids
        .iter()
        .map(|id| {
            let mut e = entry(id, Kind::RustCrate, if *id == "gpl" { "GPL-3.0-only" } else { "MIT" });
            e.measurable_test = Some("solve\nten".into());
            serde_json::to_string(&e).unwrap()
        })
        .collect();
    write(file.clone(), &lines.join("\n"));
    scout::import(t.path(), &file).unwrap();
    // The last row of an entry counts: "broken" passed once and then failed.
    let rows = [row("slow", 1, 1, 90.0), row("quick", 1, 1, 3.0), row("broken", 1, 1, 1.0), row("broken", 1, 0, 1.0), row("unlicensed", 0, 1, 1.0), row("gpl", 1, 1, 10.0)];
    write(probe::results_path(t.path()), &(rows.join("\n") + "\n"));

    let names = |v: Vec<PathBuf>| v.iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect::<Vec<_>>();
    let written = plan::plan(t.path(), None).unwrap();
    assert_eq!(names(written.clone()), ["01-quick.sonnet.txt", "02-gpl.sonnet.txt", "03-slow.sonnet.txt"]);
    let gpl = std::fs::read_to_string(&written[1]).unwrap();
    assert!(gpl.contains("strong-copyleft") && gpl.contains("external process") && gpl.contains("must NOT be linked"), "{gpl}");
    assert!(gpl.contains("\"solve ten\"") && gpl.contains("cargo feature") && gpl.contains("throng eval"), "{gpl}");

    let spec = Spec {
        objective: "o".into(),
        utility: "pass".into(),
        incumbent: "a".into(),
        metrics: vec![Metric { name: "pass".into(), kind: MetricKind::Bernoulli }],
        constraints: vec![],
        params: Params::default(),
    };
    decide::init(t.path(), "scout-quick", &spec).unwrap();
    decide::run(t.path(), "scout-quick").unwrap();
    let status = plan::status(t.path()).unwrap();
    let get = |id: &str| status.iter().find(|s| s.id == id).unwrap();
    assert!(get("quick").goal && get("quick").decided.is_some());
    assert_eq!(get("broken").probe, "build failed 1.0s");
    assert!(!get("broken").goal && !get("unlicensed").goal);
    assert_eq!((get("unprobed").probe.as_str(), get("gpl").license), ("-", "strong-copyleft"));
    assert!(plan::table(&status).lines().count() == 7);

    // A new plan replaces the old goals.
    assert_eq!(names(plan::plan(t.path(), Some(1)).unwrap()), ["01-quick.sonnet.txt"]);
    assert_eq!(std::fs::read_dir(plan::goals_dir(t.path())).unwrap().count(), 1);
}

#[test]
fn non_spdx_license_names_and_classifiers_map_to_classes() {
    use throng_harness::scout::license::classify_loose;
    use Class::*;
    let none: Vec<String> = vec![];
    for (text, class, link_ok) in [
        ("MIT License", Permissive, true),
        ("MIT", Permissive, true),
        ("BSD", Permissive, true),
        ("BSD License", Permissive, true),
        ("3-Clause BSD License", Permissive, true),
        ("Apache 2.0", Permissive, true),
        ("Apache Software License", Permissive, true),
        ("Apache License 2.0", Permissive, true),
        ("Apache License, Version 2.0", Permissive, true),
        ("ISC License (ISCL)", Permissive, true),
        ("MPL 2.0", WeakCopyleft, true),
        ("Mozilla Public License 2.0 (MPL 2.0)", WeakCopyleft, true),
        ("LGPL", WeakCopyleft, false),
        ("LGPLv3", WeakCopyleft, false),
        ("EPL 2.0", WeakCopyleft, false),
        ("GPLv3", StrongCopyleft, false),
        ("GNU General Public License v3 or later (GPLv3+)", StrongCopyleft, false),
        ("AGPLv3", StrongCopyleft, false),
        ("MIT or Apache 2.0", Permissive, true),
        ("MIT License\nPermission is hereby granted, free of charge", Permissive, true),
        ("Proprietary", Unknown, false),
        ("see LICENSE file", Unknown, false),
        ("", Unknown, false),
    ] {
        let (v, _) = classify_loose(text, &none);
        assert_eq!((v.class, v.link_ok), (class, link_ok), "{text:?}");
    }
    let c = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    for (license, classifiers, class) in [
        ("", c(&["License :: OSI Approved :: MIT License"]), Permissive),
        ("UNKNOWN", c(&["Programming Language :: Python", "License :: OSI Approved :: BSD License"]), Permissive),
        ("see file", c(&["License :: OSI Approved :: Apache Software License"]), Permissive),
        ("", c(&["License :: OSI Approved :: GNU General Public License v3 (GPLv3)"]), StrongCopyleft),
        ("", c(&["License :: OSI Approved :: GNU Lesser General Public License v3 or later (LGPLv3+)"]), WeakCopyleft),
        ("", c(&["License :: OSI Approved :: Mozilla Public License 2.0 (MPL 2.0)"]), WeakCopyleft),
        ("", c(&["License :: OSI Approved :: MIT License", "License :: OSI Approved :: GNU General Public License v2 (GPLv2)"]), StrongCopyleft),
        ("MIT", c(&["License :: OSI Approved :: GNU General Public License v3 (GPLv3)"]), Permissive),
        ("", c(&["License :: Other/Proprietary License"]), Unknown),
        ("", c(&["Programming Language :: Python"]), Unknown),
    ] {
        let (v, spdx) = classify_loose(license, &classifiers);
        assert_eq!(v.class, class, "{license:?} {classifiers:?} -> {spdx}");
    }
}

/// A wheel for distribution "fancy-dist" that provides the module "fancymod".
const FANCY_BACKEND: &str = r#"import zipfile

def build_wheel(wheel_directory, config_settings=None, metadata_directory=None):
    name = "fancy_dist-0.1-py3-none-any.whl"
    info = "fancy_dist-0.1.dist-info/"
    with zipfile.ZipFile(wheel_directory + "/" + name, "w") as z:
        z.writestr("fancymod/__init__.py", "VALUE = 1\n")
        z.writestr(info + "METADATA", "Metadata-Version: 2.1\nName: fancy-dist\nVersion: 0.1\n")
        z.writestr(info + "WHEEL", "Wheel-Version: 1.0\nGenerator: t\nRoot-Is-Purelib: true\nTag: py3-none-any\n")
        z.writestr(info + "top_level.txt", "fancymod\n")
        z.writestr(info + "RECORD", "")
    return name
"#;

fn python_with_venv() -> Option<PathBuf> {
    throng_harness::eval::python::find().filter(|p| runs(p, &["-c", "import venv, ensurepip"]))
}

#[tokio::test]
async fn a_distribution_whose_module_name_differs_installs_and_imports() {
    let Some(python) = python_with_venv() else {
        eprintln!("skipped: python with venv is missing");
        return;
    };
    let t = tempfile::tempdir().unwrap();
    write(t.path().join("pkg/pyproject.toml"), "[build-system]\nrequires = []\nbuild-backend = \"backend\"\nbackend-path = [\".\"]\n[project]\nname = \"fancy-dist\"\nversion = \"0.1\"\n");
    write(t.path().join("pkg/backend.py"), FANCY_BACKEND);
    let cfg = ProbeConfig { python: Some(python), ..ProbeConfig::default() };
    // The registry prefix is accepted on probe as well.
    let mut e = entry("fancy", Kind::PythonPkg, "BSD License");
    e.package = Some("pypi:fancy-dist".into());
    e.path = Some("pkg".into());
    let row = probe::probe(t.path(), &e, &cfg).await.unwrap();
    let log = std::fs::read_to_string(scout::dir(t.path()).join("probes").join(&row.output_file)).unwrap();
    assert_eq!(row.metrics["install_ok"], 1.0, "{log}");
    assert_eq!(row.metrics["process_ok"], 1.0, "{log}");
    assert!(log.contains("license 'BSD License'") && log.contains("module fancymod imports"), "{log}");
    // An explicit module still wins.
    e.module = Some("fancy_dist".into());
    let row = probe::probe(t.path(), &e, &cfg).await.unwrap();
    assert_eq!(row.metrics["install_ok"], 0.0);
}

#[test]
fn registry_prefixes_are_stripped_on_import() {
    let t = tempfile::tempdir().unwrap();
    let lines: Vec<String> = [("a", "pypi:aideml"), ("b", "crates:egg"), ("c", "crates.io:serde"), ("d", "cargo:rand"), ("e", "npm:left-pad"), ("f", "hf:org/model"), ("g", "plain")]
        .iter()
        .map(|(id, pkg)| {
            let mut e = entry(id, Kind::PythonPkg, "MIT");
            e.package = Some(pkg.to_string());
            serde_json::to_string(&e).unwrap()
        })
        .collect();
    let file = t.path().join("in.jsonl");
    write(file.clone(), &lines.join("\n"));
    scout::import(t.path(), &file).unwrap();
    let got: Vec<String> = scout::load(t.path()).unwrap().into_iter().map(|e| e.package.unwrap()).collect();
    assert_eq!(got, ["aideml", "egg", "serde", "rand", "left-pad", "org/model", "plain"]);
}

#[tokio::test]
async fn a_prefixed_rust_package_is_accepted_by_the_probe() {
    if !runs(Path::new("cargo"), &["--version"]) {
        eprintln!("skipped: cargo is missing");
        return;
    }
    let t = tempfile::tempdir().unwrap();
    write(t.path().join("tiny/Cargo.toml"), "[package]\nname = \"scout-tiny\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[workspace]\n");
    write(t.path().join("tiny/src/lib.rs"), "pub fn one() -> u8 { 1 }\n");
    let mut e = entry("tiny-pre", Kind::RustCrate, "MIT");
    e.package = Some("crates:scout-tiny".into());
    e.path = Some("tiny".into());
    let row = probe::probe(t.path(), &e, &ProbeConfig::default()).await.unwrap();
    assert_eq!(row.metrics["build_ok"], 1.0);
}

#[test]
fn retry_failed_selects_only_entries_whose_latest_probe_failed() {
    let t = tempfile::tempdir().unwrap();
    let ids = ["good", "bad-build", "bad-license", "fixed", "unprobed"];
    let lines: Vec<String> = ids.iter().map(|id| serde_json::to_string(&entry(id, Kind::RustCrate, "MIT")).unwrap()).collect();
    let file = t.path().join("in.jsonl");
    write(file.clone(), &lines.join("\n"));
    scout::import(t.path(), &file).unwrap();
    let rows = [row("good", 1, 1, 1.0), row("bad-build", 1, 0, 1.0), row("bad-license", 0, 1, 1.0), row("fixed", 1, 0, 1.0), row("fixed", 1, 1, 1.0)];
    write(probe::results_path(t.path()), &(rows.join("\n") + "\n"));
    let before = std::fs::read_to_string(probe::results_path(t.path())).unwrap();
    let got: Vec<String> = probe::select_failed(t.path(), None).unwrap().into_iter().map(|e| e.id).collect();
    assert_eq!(got, ["bad-build", "bad-license"]);
    assert!(probe::select_failed(t.path(), Some(Kind::PythonPkg)).unwrap().is_empty());
    assert_eq!(std::fs::read_to_string(probe::results_path(t.path())).unwrap(), before);
}
