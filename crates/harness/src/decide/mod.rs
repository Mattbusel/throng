//! Decisions from measured evidence: the only component that selects,
//! rejects or experiments between arms. See docs/decide.md.
//!
//! * `evidence` the append-only hash chain of measurements and hypotheses
//! * `engine`   the pure decision procedure (seeded Monte Carlo)
//! * `gate`     replay and the execution gate
//! * `expr`     utility and constraint expressions
//!
//! Storage: `<root>/.throng/decide/<slug>/{spec.toml, candidates.jsonl,
//! evidence.jsonl, decisions/<id>.json}`.

pub mod engine;
pub mod evidence;
pub mod expr;
pub mod gate;
pub mod search;

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub use engine::{ArmStats, Outcome, ENGINE_VERSION};

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MetricKind {
    Bernoulli,
    Continuous,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Metric {
    pub name: String,
    pub kind: MetricKind,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Params {
    pub adopt_prob: f64,
    pub reject_prob: f64,
    pub min_trials: u64,
    pub mc_samples: u64,
    pub seed: u64,
    pub batch: u64,
    pub top_two_beta: f64,
    /// `decide novel`: a proposal is accepted only below this token-set
    /// Jaccard similarity to every tried or pending arm (default 0.35).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub novelty_jaccard: Option<f64>,
    /// `decide novel`: trials of non-incumbent arms after which a best
    /// P(lift) below `novel_min_lift` triggers it (default 100).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub novel_budget: Option<u64>,
    /// Default 0.2.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub novel_min_lift: Option<f64>,
    /// "paired" (the default when tasks overlap) or "unpaired": whether an
    /// arm's lift over the incumbent is computed on the tasks both measured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pairing: Option<String>,
}

impl Default for Params {
    fn default() -> Self {
        Params {
            adopt_prob: 0.95,
            reject_prob: 0.01,
            min_trials: 20,
            mc_samples: 20_000,
            seed: 1,
            batch: 10,
            top_two_beta: 0.5,
            novelty_jaccard: None,
            novel_budget: None,
            novel_min_lift: None,
            pairing: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Spec {
    pub objective: String,
    pub utility: String,
    pub incumbent: String,
    pub metrics: Vec<Metric>,
    /// Expressions that must be <= 0.
    #[serde(default)]
    pub constraints: Vec<String>,
    #[serde(default)]
    pub params: Params,
}

impl Spec {
    /// Parse and validate a spec.toml text.
    pub fn parse(text: &str) -> Result<Spec> {
        let s: Spec = toml::from_str(text).context("spec.toml")?;
        s.validate()?;
        Ok(s)
    }

    pub fn validate(&self) -> Result<()> {
        check_arm("incumbent", &self.incumbent)?;
        if self.metrics.is_empty() {
            bail!("a spec needs at least one metric");
        }
        let mut names = BTreeSet::new();
        for m in &self.metrics {
            if !matches!(expr::parse(&m.name), Ok(expr::Expr::Var(ref v)) if *v == m.name) {
                bail!("metric name '{}' is not an identifier", m.name);
            }
            if !names.insert(m.name.clone()) {
                bail!("metric '{}' is listed twice", m.name);
            }
        }
        for e in std::iter::once(&self.utility).chain(&self.constraints) {
            for v in expr::parse(e).with_context(|| format!("expression '{e}'"))?.vars() {
                if !names.contains(&v) {
                    bail!("expression '{e}' uses '{v}', which is not a metric");
                }
            }
        }
        let p = &self.params;
        for (k, v) in [
            ("adopt_prob", p.adopt_prob),
            ("reject_prob", p.reject_prob),
            ("top_two_beta", p.top_two_beta),
            ("novelty_jaccard", p.novelty_jaccard.unwrap_or(0.35)),
            ("novel_min_lift", p.novel_min_lift.unwrap_or(0.2)),
        ] {
            if !(0.0..=1.0).contains(&v) {
                bail!("params.{k} must be between 0 and 1");
            }
        }
        if !matches!(p.pairing.as_deref(), None | Some("paired") | Some("unpaired")) {
            bail!("params.pairing must be \"paired\" or \"unpaired\"");
        }
        if !(100..=1_000_000).contains(&p.mc_samples) {
            bail!("params.mc_samples must be between 100 and 1000000");
        }
        if !(1..=10_000).contains(&p.batch) {
            bail!("params.batch must be between 1 and 10000");
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Origin {
    Llm,
    Human,
    Throng,
}

impl std::str::FromStr for Origin {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Origin> {
        serde_json::from_value(Value::String(s.into())).map_err(|_| anyhow!("origin must be llm, human or throng"))
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Candidate {
    pub arm: String,
    pub description: String,
    pub origin: Origin,
    /// Action tags this arm authorizes when adopted.
    #[serde(default)]
    pub tags: Vec<String>,
    /// Unix milliseconds.
    pub added_at: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Inputs {
    pub spec: String,
    pub spec_blake3: String,
    pub candidates: Vec<Candidate>,
    pub evidence_count: u64,
    pub evidence_head: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Record {
    pub id: String,
    pub slug: String,
    pub engine_version: String,
    /// Unix milliseconds. Not part of the id.
    pub created_at: u64,
    pub inputs: Inputs,
    pub params: Params,
    pub result: Outcome,
}

/// Arm names: also used inside tags, never as path segments, so they may
/// carry `:` like `throng eval` arms do (`sc:4`, `refute:3`).
pub fn check_arm(what: &str, s: &str) -> Result<()> {
    let ok = !s.is_empty() && s.len() <= 100 && !s.starts_with('.') && s.chars().all(|c| c.is_ascii_alphanumeric() || "-_.@+:".contains(c));
    if !ok {
        bail!("{what} '{s}' must be 1-100 characters of a-z, A-Z, 0-9, - _ . @ + : and not start with '.'");
    }
    Ok(())
}

/// Names used as path segments and tags.
pub fn check_name(what: &str, s: &str) -> Result<()> {
    let ok = !s.is_empty() && s.len() <= 100 && !s.starts_with('.') && s.chars().all(|c| c.is_ascii_alphanumeric() || "-_.@+".contains(c));
    if !ok {
        bail!("{what} '{s}' must be 1-100 characters of a-z, A-Z, 0-9, - _ . @ + and not start with '.'");
    }
    Ok(())
}

pub fn dir(root: &Path, slug: &str) -> Result<PathBuf> {
    check_name("slug", slug)?;
    Ok(root.join(".throng").join("decide").join(slug))
}

fn existing_dir(root: &Path, slug: &str) -> Result<PathBuf> {
    let d = dir(root, slug)?;
    if !d.join("spec.toml").is_file() {
        bail!("no decision '{slug}' under {} (run `throng decide init`)", root.display());
    }
    Ok(d)
}

pub(crate) fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// A lock file held while appending; a lock older than a minute is stale.
pub(crate) struct Lock(PathBuf);

impl Lock {
    pub(crate) fn take(dir: &Path) -> Result<Lock> {
        let p = dir.join("append.lock");
        for _ in 0..3000 {
            if std::fs::OpenOptions::new().write(true).create_new(true).open(&p).is_ok() {
                return Ok(Lock(p));
            }
            let age = std::fs::metadata(&p).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
            if age.is_some_and(|a| a > Duration::from_secs(60)) {
                let _ = std::fs::remove_file(&p);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        bail!("could not lock {}", p.display())
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Create a decision: write spec.toml. Refuses to overwrite one.
pub fn init(root: &Path, slug: &str, spec: &Spec) -> Result<PathBuf> {
    spec.validate()?;
    if slug == crate::discover::GATE_SLUG {
        bail!("'{slug}' is reserved: `throng gate --slug discover` checks `throng discover` records");
    }
    let d = dir(root, slug)?;
    std::fs::create_dir_all(d.join("decisions"))?;
    let p = d.join("spec.toml");
    let text = toml::to_string(spec)?;
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).open(&p).with_context(|| format!("{} already exists or cannot be written", p.display()))?;
    std::io::Write::write_all(&mut f, text.as_bytes())?;
    Ok(p)
}

pub fn load_spec(root: &Path, slug: &str) -> Result<(String, Spec)> {
    let d = existing_dir(root, slug)?;
    let text = std::fs::read_to_string(d.join("spec.toml"))?;
    let spec = Spec::parse(&text)?;
    Ok((text, spec))
}

pub fn candidates(root: &Path, slug: &str) -> Result<Vec<Candidate>> {
    let p = existing_dir(root, slug)?.join("candidates.jsonl");
    if !p.exists() {
        return Ok(Vec::new());
    }
    std::fs::read_to_string(&p)?.lines().filter(|l| !l.trim().is_empty()).map(|l| serde_json::from_str(l).with_context(|| format!("bad line in {}", p.display()))).collect()
}

pub fn add_arm(root: &Path, slug: &str, c: &Candidate) -> Result<()> {
    check_arm("arm", &c.arm)?;
    let d = existing_dir(root, slug)?;
    let _lock = Lock::take(&d)?;
    if candidates(root, slug)?.iter().any(|x| x.arm == c.arm) {
        bail!("arm '{}' already exists", c.arm);
    }
    let mut f = std::fs::OpenOptions::new().append(true).create(true).open(d.join("candidates.jsonl"))?;
    std::io::Write::write_all(&mut f, format!("{}\n", serde_json::to_string(c)?).as_bytes())?;
    Ok(())
}

/// Round a float to 1e-6 (12 significant digits from a million up, where 1e-6
/// is below the precision of an f64).
pub fn round(x: f64) -> f64 {
    if !x.is_finite() {
        return x;
    }
    let s = if x.abs() < 1e6 { format!("{x:.6}") } else { format!("{x:.11e}") };
    let r: f64 = s.parse().unwrap_or(x);
    if r == 0.0 {
        0.0
    } else {
        r
    }
}

pub(crate) fn round_value(v: &mut Value) {
    match v {
        Value::Number(n) if n.is_f64() => {
            if let Some(r) = n.as_f64().and_then(|x| serde_json::Number::from_f64(round(x))) {
                *n = r;
            }
        }
        Value::Array(a) => a.iter_mut().for_each(round_value),
        Value::Object(o) => o.values_mut().for_each(round_value),
        _ => {}
    }
}

/// Sorted keys, no whitespace.
pub fn canonical_json(v: &Value) -> String {
    match v {
        Value::Object(o) => {
            let mut keys: Vec<&String> = o.keys().collect();
            keys.sort();
            let body: Vec<String> = keys.iter().map(|k| format!("{}:{}", Value::String((*k).clone()), canonical_json(&o[*k]))).collect();
            format!("{{{}}}", body.join(","))
        }
        Value::Array(a) => format!("[{}]", a.iter().map(canonical_json).collect::<Vec<_>>().join(",")),
        other => other.to_string(),
    }
}

/// The id of a record value: its content without `id` and `created_at`.
pub fn record_id(v: &Value) -> String {
    let mut v = v.clone();
    round_value(&mut v);
    if let Some(o) = v.as_object_mut() {
        o.remove("id");
        o.remove("created_at");
    }
    format!("d-{}", &blake3::hash(canonical_json(&v).as_bytes()).to_hex()[..16])
}

/// Decide on the current evidence and write `decisions/<id>.json`. The same
/// inputs give the same id; an existing record is kept as it is.
pub fn run(root: &Path, slug: &str) -> Result<Record> {
    let (spec_text, mut spec) = load_spec(root, slug)?;
    round_params(&mut spec.params);
    let candidates = candidates(root, slug)?;
    let chain = evidence::read(root, slug)?;
    let result = engine::decide(&spec, &candidates, &chain.rows)?;
    let record = Record {
        id: String::new(),
        slug: slug.into(),
        engine_version: ENGINE_VERSION.into(),
        created_at: now_ms(),
        inputs: Inputs { spec_blake3: blake3::hash(spec_text.as_bytes()).to_hex().to_string(), spec: spec_text, candidates, evidence_count: chain.rows.len() as u64, evidence_head: chain.head },
        params: spec.params,
        result,
    };
    let mut v = serde_json::to_value(&record)?;
    round_value(&mut v);
    let id = record_id(&v);
    v["id"] = Value::String(id.clone());
    if let Ok(old) = load_record(root, slug, &id) {
        return Ok(old);
    }
    let decisions = dir(root, slug)?.join("decisions");
    std::fs::create_dir_all(&decisions)?;
    let tmp = decisions.join(format!("{id}.{}.tmp", std::process::id()));
    std::fs::write(&tmp, serde_json::to_string_pretty(&v)?)?;
    std::fs::rename(&tmp, decisions.join(format!("{id}.json")))?;
    load_record(root, slug, &id)
}

pub(crate) fn round_params(p: &mut Params) {
    p.adopt_prob = round(p.adopt_prob);
    p.reject_prob = round(p.reject_prob);
    p.top_two_beta = round(p.top_two_beta);
    p.novelty_jaccard = p.novelty_jaccard.map(round);
    p.novel_min_lift = p.novel_min_lift.map(round);
}

/// Load a record, checking that its content hashes to its id.
pub fn load_record(root: &Path, slug: &str, id: &str) -> Result<Record> {
    let hex = id.strip_prefix("d-").unwrap_or("");
    if hex.len() != 16 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("'{id}' is not a decision id");
    }
    let p = dir(root, slug)?.join("decisions").join(format!("{id}.json"));
    let text = std::fs::read_to_string(&p).with_context(|| format!("no record {id} for '{slug}'"))?;
    let mut v: Value = serde_json::from_str(&text).with_context(|| format!("record {id} is not JSON"))?;
    round_value(&mut v);
    if v["id"].as_str() != Some(id) || record_id(&v) != id {
        bail!("record {id} was altered: its content does not hash to its id");
    }
    serde_json::from_value(v).with_context(|| format!("record {id} has the wrong shape"))
}

/// Every record of a slug, oldest first (by evidence seen, then time written).
/// An altered record is an error.
pub fn records(root: &Path, slug: &str) -> Result<Vec<Record>> {
    let d = existing_dir(root, slug)?.join("decisions");
    let mut out = Vec::new();
    if d.is_dir() {
        for e in std::fs::read_dir(d)? {
            let p = e?.path();
            if p.extension().is_some_and(|x| x == "json") {
                let id = p.file_stem().and_then(|s| s.to_str()).unwrap_or_default().to_string();
                out.push(load_record(root, slug, &id)?);
            }
        }
    }
    out.sort_by(|a, b| (a.inputs.evidence_count, a.created_at, &a.id).cmp(&(b.inputs.evidence_count, b.created_at, &b.id)));
    Ok(out)
}
