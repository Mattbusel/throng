//! Measured screens: the license class and whether the component installs.
//! Installing runs third-party build code; credential variables are blanked
//! for it, but it is not sandboxed.

use super::{check_id, dir, license, load, Entry, Kind};
use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use throng_engine::proc::{run_in_job, tokio_util_cancel::Token, JobObject, Spawn};

pub const SUITE: &str = "scout-probe";

#[derive(Clone, Debug)]
pub struct ProbeConfig {
    pub cargo: PathBuf,
    /// None: the python on PATH (or THRONG_PYTHON).
    pub python: Option<PathBuf>,
    /// For all the install steps of one entry together.
    pub timeout: Duration,
    /// PyPI JSON api base, read for classifiers when the license is not recognized.
    pub pypi_url: String,
}

impl Default for ProbeConfig {
    fn default() -> Self {
        ProbeConfig { cargo: "cargo".into(), python: None, timeout: Duration::from_secs(15 * 60), pypi_url: "https://pypi.org/pypi".into() }
    }
}

/// One row of `results.jsonl`, in the `throng eval` results format.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ResultRow {
    pub run_id: String,
    pub suite: String,
    pub task: String,
    pub arm: String,
    pub trial: u64,
    pub models: Vec<String>,
    pub metrics: BTreeMap<String, f64>,
    pub output_file: String,
    pub output_blake3: String,
    pub rescore_command: String,
    pub commit: String,
}

impl ResultRow {
    fn is(&self, name: &str) -> bool {
        self.metrics.get(name) == Some(&1.0)
    }
    /// Both screens: a known license and a successful install or build.
    pub fn passed(&self) -> bool {
        self.is("process_ok") && (self.is("install_ok") || self.is("build_ok"))
    }
    pub fn secs(&self) -> f64 {
        self.metrics.get("secs").copied().unwrap_or(0.0)
    }
    /// "build ok 12.3s", "install failed 4.0s" or "skipped".
    pub fn summary(&self) -> String {
        for (m, word) in [("build_ok", "build"), ("install_ok", "install")] {
            if self.metrics.contains_key(m) {
                return format!("{word} {} {:.1}s", if self.is(m) { "ok" } else { "failed" }, self.secs());
            }
        }
        "skipped".into()
    }
    /// The metrics a second run should reproduce (not the time), as JSON.
    pub fn rescore_line(&self) -> String {
        let m: BTreeMap<&String, &f64> = self.metrics.iter().filter(|(k, _)| *k != "secs").collect();
        serde_json::to_string(&m).unwrap_or_default()
    }
}

pub fn results_path(root: &Path) -> PathBuf {
    dir(root).join("probes").join("results.jsonl")
}

/// Every result row, oldest first.
pub fn results(root: &Path) -> Result<Vec<ResultRow>> {
    let p = results_path(root);
    let text = match std::fs::read_to_string(&p) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).with_context(|| format!("read {}", p.display())),
    };
    text.lines().filter(|l| !l.trim().is_empty()).map(|l| serde_json::from_str(l).with_context(|| format!("bad line in {}", p.display()))).collect()
}

/// The last row of each entry.
pub fn latest(root: &Path) -> Result<BTreeMap<String, ResultRow>> {
    Ok(results(root)?.into_iter().map(|r| (r.task.clone(), r)).collect())
}

/// Catalog text reaches command lines: allow only what a name or version has.
fn word<'a>(what: &str, s: &'a str, extra: &str) -> Result<&'a str> {
    if s.is_empty() || s.starts_with('-') || !s.chars().all(|c| c.is_ascii_alphanumeric() || extra.contains(c)) {
        bail!("{what} '{s}' has characters that are not allowed");
    }
    Ok(s)
}

struct Steps<'a> {
    log: &'a mut String,
    job: Arc<JobObject>,
    env: Vec<(String, String)>,
    deadline: Instant,
}

impl Steps<'_> {
    /// Run one command, log it, and say whether it exited 0. A program that
    /// cannot be started is an error, not a measurement.
    async fn run(&mut self, program: &Path, args: &[&str], cwd: &Path) -> Result<bool> {
        Ok(self.run_out(program, args, cwd).await?.0)
    }

    /// Like `run`, also returning what the command printed.
    async fn run_out(&mut self, program: &Path, args: &[&str], cwd: &Path) -> Result<(bool, String)> {
        let program = program.to_string_lossy().into_owned();
        let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        self.log.push_str(&format!("$ {program} {}\n", args.join(" ")));
        let left = self.deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            self.log.push_str("timed out\n");
            return Ok((false, String::new()));
        }
        let c = run_in_job(&self.job, Spawn { program: &program, args: &args, cwd, env: &self.env, timeout: left }, &Token::default()).await?;
        self.log.push_str(&c.output);
        self.log.push_str(&format!("exit {}{}\n", c.exit_code, if c.timed_out { " (timed out)" } else { "" }));
        Ok((c.exit_code == 0 && !c.timed_out, c.output))
    }
}

fn base_env() -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = std::env::vars_os()
        .filter_map(|(k, _)| k.into_string().ok())
        .filter(|k| {
            let u = k.to_ascii_uppercase();
            ["API_KEY", "TOKEN", "SECRET", "PASSWORD"].iter().any(|s| u.contains(s))
        })
        .map(|k| (k, String::new()))
        .collect();
    env.push(("CARGO_BUILD_JOBS".into(), "2".into()));
    env.push(("PIP_DISABLE_PIP_VERSION_CHECK".into(), "1".into()));
    env
}

/// The local source folder of an entry, relative ones under the root.
fn local(root: &Path, e: &Entry) -> Result<Option<String>> {
    let Some(p) = e.path.as_deref().filter(|p| !p.is_empty()) else { return Ok(None) };
    let full = std::path::absolute(root.join(p))?;
    if !full.is_dir() {
        bail!("path {p} is not a folder");
    }
    Ok(Some(full.to_string_lossy().into_owned()))
}

async fn rust_build(root: &Path, e: &Entry, cfg: &ProbeConfig, steps: &mut Steps<'_>, tmp: &Path) -> Result<bool> {
    let package = word("package", super::strip_registry(e.package.as_deref().unwrap_or(&e.name)), "-_")?;
    let spec = match e.version.as_deref().filter(|v| !v.is_empty()) {
        Some(v) => format!("{package}@{}", word("version", v, ".+-")?),
        None => package.to_string(),
    };
    let path = local(root, e)?;
    steps.env.push(("CARGO_TARGET_DIR".into(), tmp.join("target").to_string_lossy().into_owned()));
    let project = tmp.join("scout_probe");
    if !steps.run(&cfg.cargo, &["new", "--lib", "--vcs", "none", "scout_probe"], tmp).await? {
        bail!("cargo new failed:\n{}", steps.log);
    }
    let manifest = project.join("Cargo.toml");
    let text = std::fs::read_to_string(&manifest)?;
    if !text.contains("[workspace]") {
        std::fs::write(&manifest, format!("{text}\n[workspace]\n"))?;
    }
    // With a local path cargo takes the version from the folder.
    let add: Vec<&str> = match &path {
        Some(p) => vec!["add", package, "--path", p],
        None => vec!["add", &spec],
    };
    Ok(steps.run(&cfg.cargo, &add, &project).await? && steps.run(&cfg.cargo, &["build"], &project).await?)
}

/// Prints the importable top-level modules of an installed distribution:
/// top_level.txt first, then the first path part of each RECORD entry.
const MODULES: &str = r#"
import sys, importlib.metadata as m
d = m.distribution(sys.argv[1])
out = []
for n in (d.read_text("top_level.txt") or "").split():
    out.append(n.replace("/", "."))
for f in d.files or []:
    p = f.parts
    if not p or p[0] in ("..", "__pycache__") or p[0].endswith((".dist-info", ".egg-info", ".data")):
        continue
    n = p[0] if len(p) > 1 else p[0].split(".")[0]
    out.append(n)
seen = []
for n in out:
    if n.isidentifier() and n not in seen:
        seen.append(n)
print("\n".join(seen))
"#;

async fn python_install(root: &Path, e: &Entry, cfg: &ProbeConfig, steps: &mut Steps<'_>, tmp: &Path) -> Result<bool> {
    let package = word("package", super::strip_registry(e.package.as_deref().unwrap_or(&e.name)), "-_.")?;
    let explicit = e.module.as_deref().filter(|m| !m.is_empty());
    if let Some(m) = explicit {
        word("module", m, "_.")?;
    }
    let target = match local(root, e)? {
        Some(p) => p,
        None => match e.version.as_deref().filter(|v| !v.is_empty()) {
            Some(v) => format!("{package}=={}", word("version", v, ".+-_!")?),
            None => package.to_string(),
        },
    };
    let python = cfg.python.clone().or_else(crate::eval::python::find).context("python was not found on PATH")?;
    if !steps.run(&python, &["-m", "venv", "venv"], tmp).await? {
        bail!("python -m venv failed:\n{}", steps.log);
    }
    let venv = tmp.join("venv").join(if cfg!(windows) { "Scripts/python.exe" } else { "bin/python" });
    if !steps.run(&venv, &["-m", "pip", "install", "--no-input", &target], tmp).await? {
        return Ok(false);
    }
    let mut candidates: Vec<String> = Vec::new();
    if let Some(m) = explicit {
        candidates.push(m.to_string());
    } else {
        let (ok, out) = steps.run_out(&venv, &["-I", "-c", MODULES, package], tmp).await?;
        if ok {
            // The output also holds the log lines; only plain identifiers count.
            candidates.extend(out.lines().map(str::trim).filter(|l| !l.is_empty() && l.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '.')).map(String::from));
        }
        let guess = package.replace(['-', '.'], "_");
        if !candidates.contains(&guess) {
            candidates.push(guess);
        }
        candidates.truncate(25);
    }
    steps.log.push_str(&format!("module candidates: {}\n", candidates.join(", ")));
    for m in candidates {
        word("module", &m, "_.")?;
        if steps.run(&venv, &["-I", "-c", &format!("import {m}")], tmp).await? {
            steps.log.push_str(&format!("module {m} imports\n"));
            return Ok(true);
        }
    }
    Ok(false)
}

/// Trove classifiers of a PyPI package; empty when it cannot be read.
async fn pypi_classifiers(cfg: &ProbeConfig, e: &Entry, log: &mut String) -> Vec<String> {
    let mut found: Vec<String> = e.extra.get("classifiers").and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect()).unwrap_or_default();
    if !found.is_empty() || e.kind != Kind::PythonPkg || e.path.as_deref().is_some_and(|p| !p.is_empty()) {
        return found;
    }
    let package = super::strip_registry(e.package.as_deref().unwrap_or(&e.name));
    if word("package", package, "-_.").is_err() {
        return found;
    }
    let url = match e.version.as_deref().filter(|v| word("version", v, ".+-_!").is_ok()) {
        Some(v) => format!("{}/{package}/{v}/json", cfg.pypi_url),
        None => format!("{}/{package}/json", cfg.pypi_url),
    };
    let fetched = async {
        let f = super::discover::HttpFetcher::new()?;
        let r = super::discover::Fetcher::get(&f, &url, &[]).await?;
        anyhow::ensure!(r.status == 200, "status {}", r.status);
        let v: serde_json::Value = serde_json::from_slice(&r.body)?;
        Ok::<_, anyhow::Error>(v["info"]["classifiers"].as_array().map(|a| a.iter().filter_map(|c| c.as_str().map(String::from)).collect::<Vec<_>>()).unwrap_or_default())
    };
    match fetched.await {
        Ok(c) => {
            log.push_str(&format!("fetched {} classifiers from {url}\n", c.len()));
            found = c;
        }
        Err(err) => log.push_str(&format!("classifiers not fetched from {url}: {err}\n")),
    }
    found
}

fn commit(root: &Path) -> String {
    let mut c = std::process::Command::new("git");
    c.arg("-C").arg(root).args(["rev-parse", "HEAD"]).stdin(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000);
    }
    c.output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_else(|| format!("throng-{}", env!("CARGO_PKG_VERSION")))
}

fn append(path: &Path, row: &ResultRow) -> Result<()> {
    let mut f = std::fs::OpenOptions::new().append(true).create(true).open(path)?;
    f.write_all(format!("{}\n", serde_json::to_string(row)?).as_bytes())?;
    Ok(())
}

/// Screen one entry, write its log and result row.
pub async fn probe(root: &Path, e: &Entry, cfg: &ProbeConfig) -> Result<ResultRow> {
    check_id(&e.id)?;
    let spdx = e.license.as_deref().unwrap_or("");
    let mut verdict = license::classify_loose(spdx, &[]);
    let mut pre = String::new();
    if verdict.0.class == license::Class::Unknown {
        let classifiers = pypi_classifiers(cfg, e, &mut pre).await;
        verdict = license::classify_loose(spdx, &classifiers);
    }
    let (verdict, mapped) = verdict;
    let flag = |b: bool| if b { 1.0 } else { 0.0 };
    let mut metrics = BTreeMap::from([("link_ok".to_string(), flag(verdict.link_ok)), ("process_ok".to_string(), flag(verdict.process_ok()))]);
    let mut log = format!("entry {}\nkind {}\nlicense '{spdx}' spdx '{mapped}' license_class {}\n{pre}", e.id, e.kind.as_str(), verdict.class.as_str());
    let mut secs = 0.0;
    if matches!(e.kind, Kind::RustCrate | Kind::PythonPkg) {
        let tmp = tempfile::Builder::new().prefix("scout").tempdir()?;
        let job = Arc::new(JobObject::new(0, true)?);
        let start = Instant::now();
        let mut steps = Steps { log: &mut log, job: job.clone(), env: base_env(), deadline: start + cfg.timeout };
        let (what, done) = if e.kind == Kind::RustCrate {
            ("build", rust_build(root, e, cfg, &mut steps, tmp.path()).await)
        } else {
            ("install", python_install(root, e, cfg, &mut steps, tmp.path()).await)
        };
        job.terminate();
        let ok = done.map_err(|err| anyhow!("{}: {err:#}", e.id))?;
        secs = (start.elapsed().as_secs_f64() * 1000.0).round() / 1000.0;
        log.push_str(&format!("{what}_ok {} {what}_secs {secs}\n", ok as u8));
        metrics.insert(format!("{what}_ok"), flag(ok));
        let _ = std::fs::remove_dir_all(tmp.path().join(if what == "build" { "target" } else { "venv" }));
    } else {
        log.push_str("probe_skipped: no install screen for this kind\n");
        metrics.insert("probe_skipped".into(), 1.0);
    }
    metrics.insert("secs".into(), secs);

    let probes = dir(root).join("probes");
    let own = probes.join(&e.id);
    std::fs::create_dir_all(&own)?;
    // A new file every time: an earlier row's output must never change.
    let mut ms = crate::decide::now_ms();
    let file = loop {
        match std::fs::OpenOptions::new().write(true).create_new(true).open(own.join(format!("{ms}.log"))) {
            Ok(mut f) => {
                f.write_all(log.as_bytes())?;
                break format!("{ms}.log");
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => ms += 1,
            Err(err) => return Err(err.into()),
        }
    };
    let mut row = ResultRow {
        run_id: format!("scout-{ms}-{}", e.id),
        suite: SUITE.into(),
        task: e.id.clone(),
        arm: "probe".into(),
        trial: 0,
        models: Vec::new(),
        metrics,
        output_file: file.clone(),
        output_blake3: blake3::hash(log.as_bytes()).to_hex().to_string(),
        rescore_command: format!("throng scout probe {}", e.id),
        commit: commit(root),
    };
    let _lock = crate::decide::Lock::take(&probes)?;
    // The entry's own file holds one set of metrics, so a decide spec can import it.
    append(&own.join("results.jsonl"), &row)?;
    row.output_file = format!("{}/{file}", e.id);
    append(&results_path(root), &row)?;
    Ok(row)
}

/// The catalog entries to probe: these ids, or all of them.
pub fn select(root: &Path, ids: &[String], all: bool, kind: Option<Kind>) -> Result<Vec<Entry>> {
    if ids.is_empty() != all {
        bail!("name the entries to probe, or give --all");
    }
    let entries = load(root)?;
    let mut out = Vec::new();
    if all {
        out = entries;
    } else {
        for id in ids {
            out.push(entries.iter().find(|e| &e.id == id).cloned().ok_or_else(|| anyhow!("no catalog entry '{id}'"))?);
        }
    }
    out.retain(|e| kind.is_none_or(|k| e.kind == k));
    Ok(out)
}

/// Entries whose latest probe failed: license unknown, or install/build not ok.
pub fn select_failed(root: &Path, kind: Option<Kind>) -> Result<Vec<Entry>> {
    let latest = latest(root)?;
    let mut out = load(root)?;
    out.retain(|e| {
        latest.get(&e.id).is_some_and(|r| ["install_ok", "build_ok", "process_ok"].iter().any(|m| r.metrics.get(*m) == Some(&0.0)))
            && kind.is_none_or(|k| e.kind == k)
    });
    Ok(out)
}
