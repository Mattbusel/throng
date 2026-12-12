//! The evidence file: an append-only hash chain, one JSON row per line.
//! Measurement rows come from throng producers, through [`append`] or
//! [`import`]; nothing writes them from typed-in numbers.

use super::{check_arm, dir, load_spec, now_ms, Lock, MetricKind, Spec};
use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Measurement,
    Hypothesis,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Source {
    pub producer: String,
    /// Relative to the project root when inside it.
    pub file: String,
    pub file_blake3: String,
    pub command: String,
    pub commit: String,
    /// A command printing the row's metrics again, as a JSON object on its
    /// last output line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rescore_command: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Row {
    pub seq: u64,
    /// Unix milliseconds.
    pub ts: u64,
    pub arm: String,
    pub task: String,
    pub kind: Kind,
    pub metrics: BTreeMap<String, f64>,
    pub source: Source,
    /// blake3 of the previous line, "" for the first.
    pub prev: String,
}

/// A row to append; [`append`] adds seq, prev and the source file's hash.
#[derive(Clone, Debug)]
pub struct NewRow {
    pub arm: String,
    pub task: String,
    pub kind: Kind,
    pub metrics: BTreeMap<String, f64>,
    pub producer: String,
    /// Must exist. Relative paths are taken from the project root.
    pub file: PathBuf,
    pub command: String,
    pub commit: String,
    pub rescore_command: Option<String>,
    /// Unix milliseconds; None means now.
    pub ts: Option<u64>,
}

#[derive(Debug)]
pub struct Chain {
    pub rows: Vec<Row>,
    /// blake3 of the last line, "" when empty.
    pub head: String,
}

fn hash_line(line: &str) -> String {
    blake3::hash(line.as_bytes()).to_hex().to_string()
}

/// Parse and verify the first `limit` lines (all of them without a limit).
pub(crate) fn verify(text: &str, limit: Option<u64>) -> Result<Chain> {
    let mut lines: Vec<&str> = text.split('\n').collect();
    if lines.last() == Some(&"") {
        lines.pop();
    }
    if let Some(n) = limit {
        if (lines.len() as u64) < n {
            bail!("evidence has {} lines, {n} expected", lines.len());
        }
        lines.truncate(n as usize);
    }
    let mut rows = Vec::with_capacity(lines.len());
    let mut head = String::new();
    for (i, line) in lines.iter().enumerate() {
        let seq = i as u64 + 1;
        let row: Row = serde_json::from_str(line).map_err(|e| anyhow!("evidence chain broken at seq {seq}: unreadable line ({e})"))?;
        if row.seq != seq {
            bail!("evidence chain broken at seq {seq}: line says seq {}", row.seq);
        }
        if row.prev != head {
            bail!("evidence chain broken at seq {seq}: it does not chain to the line before it");
        }
        head = hash_line(line);
        rows.push(row);
    }
    Ok(Chain { rows, head })
}

fn text(root: &Path, slug: &str) -> Result<String> {
    let p = dir(root, slug)?.join("evidence.jsonl");
    match std::fs::read_to_string(&p) {
        Ok(t) => Ok(t),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(e).with_context(|| format!("read {}", p.display())),
    }
}

/// The verified chain.
pub fn read(root: &Path, slug: &str) -> Result<Chain> {
    verify(&text(root, slug)?, None)
}

/// The verified first `count` rows; later lines are not looked at.
pub fn read_prefix(root: &Path, slug: &str, count: u64) -> Result<Chain> {
    verify(&text(root, slug)?, Some(count))
}

fn check_row(spec: &Spec, r: &NewRow) -> Result<()> {
    check_arm("arm", &r.arm)?;
    if r.producer.is_empty() {
        bail!("evidence needs a producer");
    }
    if r.metrics.values().any(|v| !v.is_finite()) {
        bail!("metrics must be finite numbers");
    }
    if r.kind == Kind::Measurement {
        for m in &spec.metrics {
            let v = r.metrics.get(&m.name).ok_or_else(|| anyhow!("measurement for arm '{}' lacks metric '{}'", r.arm, m.name))?;
            if m.kind == MetricKind::Bernoulli && *v != 0.0 && *v != 1.0 {
                bail!("metric '{}' is bernoulli: its value must be 0 or 1, not {v}", m.name);
            }
        }
    }
    Ok(())
}

/// The path to read and the path to record.
fn source_path(root: &Path, file: &Path) -> Result<(PathBuf, String)> {
    let full = if file.is_absolute() { file.to_path_buf() } else { root.join(file) };
    if !full.is_file() {
        bail!("source file {} does not exist", full.display());
    }
    let shown = match (full.canonicalize(), root.canonicalize()) {
        (Ok(f), Ok(r)) => f.strip_prefix(&r).map(|p| p.to_path_buf()).unwrap_or_else(|_| full.clone()),
        _ => full.clone(),
    };
    let shown = shown.to_string_lossy().replace('\\', "/");
    Ok((full, shown))
}

/// Append one row.
pub fn append(root: &Path, slug: &str, row: NewRow) -> Result<Row> {
    append_all(root, slug, vec![row])?.pop().ok_or_else(|| anyhow!("nothing appended"))
}

/// Append several rows: all are checked before any is written.
pub fn append_all(root: &Path, slug: &str, rows: Vec<NewRow>) -> Result<Vec<Row>> {
    let (_, spec) = load_spec(root, slug)?;
    let _lock = Lock::take(&dir(root, slug)?)?;
    append_locked(root, slug, &spec, rows)
}

fn append_locked(root: &Path, slug: &str, spec: &Spec, rows: Vec<NewRow>) -> Result<Vec<Row>> {
    let chain = read(root, slug)?;
    let mut head = chain.head;
    let mut seq = chain.rows.len() as u64;
    let mut hashes: BTreeMap<PathBuf, String> = BTreeMap::new();
    let mut out = Vec::new();
    let mut buf = String::new();
    for r in rows {
        check_row(spec, &r)?;
        let (full, shown) = source_path(root, &r.file)?;
        let file_blake3 = match hashes.get(&full) {
            Some(h) => h.clone(),
            None => {
                let h = blake3::hash(&std::fs::read(&full)?).to_hex().to_string();
                hashes.insert(full, h.clone());
                h
            }
        };
        seq += 1;
        let row = Row {
            seq,
            ts: r.ts.unwrap_or_else(now_ms),
            arm: r.arm,
            task: r.task,
            kind: r.kind,
            metrics: r.metrics,
            source: Source { producer: r.producer, file: shown, file_blake3, command: r.command, commit: r.commit, rescore_command: r.rescore_command },
            prev: head,
        };
        let line = serde_json::to_string(&row)?;
        head = hash_line(&line);
        buf.push_str(&line);
        buf.push('\n');
        out.push(row);
    }
    let p = dir(root, slug)?.join("evidence.jsonl");
    let mut f = std::fs::OpenOptions::new().append(true).create(true).open(&p)?;
    f.write_all(buf.as_bytes())?;
    f.sync_data()?;
    Ok(out)
}

/// One row of a `throng eval` results file.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct EvalRow {
    run_id: String,
    suite: String,
    task: String,
    arm: String,
    trial: u64,
    #[allow(dead_code)]
    models: Vec<String>,
    metrics: BTreeMap<String, f64>,
    output_file: String,
    output_blake3: String,
    #[serde(default)]
    rescore_command: Option<String>,
    commit: String,
    #[serde(default)]
    #[allow(dead_code)]
    failure: Option<serde_json::Value>,
}

/// Import a `throng eval` results file (relative to the current directory or
/// the project root) as measurements. Returns the number of rows appended.
/// Nothing is written unless every row is valid and new.
pub fn import(root: &Path, slug: &str, results: &Path) -> Result<usize> {
    let (_, spec) = load_spec(root, slug)?;
    let path = if results.is_file() { results.canonicalize()? } else { root.join(results) };
    let body = std::fs::read_to_string(&path).with_context(|| format!("read results file {}", results.display()))?;
    let base = path.parent().unwrap_or(root);
    let mut rows = Vec::new();
    let mut seen = BTreeSet::new();
    for (i, line) in body.lines().enumerate().filter(|(_, l)| !l.trim().is_empty()) {
        let at = format!("{} line {}", results.display(), i + 1);
        let r: EvalRow = serde_json::from_str(line).map_err(|e| anyhow!("{at}: not in the throng eval results format ({e})"))?;
        if [&r.run_id, &r.suite, &r.task, &r.arm, &r.commit].iter().any(|s| s.is_empty()) {
            bail!("{at}: run_id, suite, task, arm and commit must not be empty");
        }
        // Next to the results file, else under the root (join keeps absolute paths).
        let out = [base.join(&r.output_file), root.join(&r.output_file)]
            .into_iter()
            .find(|p| p.is_file())
            .ok_or_else(|| anyhow!("{at}: output_file {} does not exist", r.output_file))?;
        if blake3::hash(&std::fs::read(&out)?).to_hex().as_str() != r.output_blake3 {
            bail!("{at}: output_file {} does not hash to output_blake3", r.output_file);
        }
        let command = format!("throng eval run={} suite={} trial={}", r.run_id, r.suite, r.trial);
        if !seen.insert((command.clone(), r.arm.clone(), r.task.clone())) {
            bail!("{at}: the same run, suite, arm, task and trial appear twice");
        }
        let row = NewRow {
            arm: r.arm,
            task: r.task,
            kind: Kind::Measurement,
            metrics: r.metrics,
            producer: "throng eval".into(),
            file: path.clone(),
            command,
            commit: r.commit,
            rescore_command: r.rescore_command.filter(|c| !c.is_empty()),
            ts: None,
        };
        check_row(&spec, &row).with_context(|| at.clone())?;
        rows.push(row);
    }
    if rows.is_empty() {
        bail!("{}: no result rows", results.display());
    }
    let _lock = Lock::take(&dir(root, slug)?)?;
    for old in read(root, slug)?.rows.iter().filter(|r| r.source.producer == "throng eval") {
        if seen.contains(&(old.source.command.clone(), old.arm.clone(), old.task.clone())) {
            bail!("already imported (evidence seq {}): {} arm {} task {}", old.seq, old.source.command, old.arm, old.task);
        }
    }
    Ok(append_locked(root, slug, &spec, rows)?.len())
}
