//! `throng discover`: which experiment action next, across a whole root.
//! A pure function of hashed inputs (decide evidence, queue goals, run logs)
//! and a seed, so every record replays bit-exact. It never adopts anything:
//! adoption stays with `decide` plus a pre-registered held-out evaluation.
//! See docs/discover.md.
//!
//! Storage: `<root>/.throng/discover/{spec.toml, records/<id>.json}`.

pub mod plan;
pub mod policy;
pub mod seq;
pub mod sim;

use crate::decide::{self, canonical_json, evidence, round_value, Candidate, Lock};
use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub const ENGINE_VERSION: &str = "discover-2";
/// The slug `throng gate --slug discover` checks.
pub const GATE_SLUG: &str = "discover";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DParams {
    /// Weight of value-per-hour against value-per-dollar in the score.
    pub weight_hours: f64,
    /// Level of the early-rejection test (never above 0.01).
    pub alpha: f64,
    pub seed: u64,
    /// Monte Carlo samples of the knowledge gradient.
    pub kg_samples: u64,
    /// Inner samples of P(lift) after hypothetical trials.
    pub lift_samples: u64,
    /// Pseudo-observations of the slug-pooled prior in cost estimates.
    pub prior_n: f64,
    /// Pseudo-observations of a tag-shared prior.
    pub prior_strength: f64,
    /// Measurement sizes tried, as multiples of the slug's decide `batch`.
    pub size_multiples: Vec<u64>,
    /// Actions worth less than this (utility) are not taken.
    pub min_value: f64,
    pub max_actions: u64,
    /// Rows both streams need before the sequential test looks.
    pub min_looks: u64,
    pub default_hours: f64,
    pub default_budget_usd: f64,
    pub default_latency_s: f64,
    pub default_cost_usd: f64,
    pub default_build_hours: f64,
    pub default_build_usd: f64,
    /// Per-slug [lo, hi] range of the utility, for the sequential test.
    pub ranges: BTreeMap<String, [f64; 2]>,
}

impl Default for DParams {
    fn default() -> Self {
        DParams {
            weight_hours: 0.5,
            alpha: 0.01,
            seed: 1,
            kg_samples: 200,
            lift_samples: 100,
            prior_n: 5.0,
            prior_strength: 4.0,
            size_multiples: vec![1, 2, 4],
            min_value: 1e-6,
            max_actions: 8,
            min_looks: 3,
            default_hours: 8.0,
            default_budget_usd: 20.0,
            default_latency_s: 60.0,
            default_cost_usd: 0.10,
            default_build_hours: 1.0,
            default_build_usd: 2.0,
            ranges: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DSpec {
    pub objective: String,
    /// Integration goal queues: directories of `*.sonnet.txt`.
    #[serde(default)]
    pub queues: Vec<String>,
    /// `throng run` logs; default `%LOCALAPPDATA%/throng/runs`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runs_dir: Option<String>,
    /// Git repository holding the integration builds (tags `int/<goal stem>`,
    /// `bench/integrations/<id>.json`). Default none: the root is searched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    #[serde(default)]
    pub params: DParams,
}

impl DSpec {
    pub fn parse(text: &str) -> Result<DSpec> {
        let s: DSpec = toml::from_str(text).context("discover spec.toml")?;
        s.validate()?;
        Ok(s)
    }

    pub fn validate(&self) -> Result<()> {
        let p = &self.params;
        if !(0.0..=1.0).contains(&p.weight_hours) {
            bail!("params.weight_hours must be between 0 and 1");
        }
        if !(p.alpha > 0.0 && p.alpha <= 0.01) {
            bail!("params.alpha must be in (0, 0.01]: discover never loosens the early-rejection level");
        }
        if p.kg_samples < 10 || p.lift_samples < 10 || p.kg_samples > 100_000 || p.lift_samples > 100_000 {
            bail!("params.kg_samples and lift_samples must be between 10 and 100000");
        }
        if p.size_multiples.is_empty() || p.size_multiples.iter().any(|&m| m == 0 || m > 1000) {
            bail!("params.size_multiples must be a nonempty list of 1..=1000");
        }
        for (k, v) in [
            ("prior_n", p.prior_n),
            ("prior_strength", p.prior_strength),
            ("default_hours", p.default_hours),
            ("default_budget_usd", p.default_budget_usd),
            ("default_latency_s", p.default_latency_s),
            ("default_cost_usd", p.default_cost_usd),
            ("default_build_hours", p.default_build_hours),
            ("default_build_usd", p.default_build_usd),
            ("min_value", p.min_value),
        ] {
            if !v.is_finite() || v < 0.0 {
                bail!("params.{k} must be a finite number >= 0");
            }
        }
        if p.default_hours <= 0.0 || p.default_budget_usd <= 0.0 {
            bail!("params.default_hours and default_budget_usd must be positive");
        }
        for (s, r) in &p.ranges {
            if !(r[0].is_finite() && r[1].is_finite() && r[0] < r[1]) {
                bail!("params.ranges.{s} must be [lo, hi] with lo < hi");
            }
        }
        Ok(())
    }
}

pub fn dir(root: &Path) -> PathBuf {
    root.join(".throng").join("discover")
}

pub fn load_spec(root: &Path) -> Result<(String, DSpec)> {
    let p = dir(root).join("spec.toml");
    let text = std::fs::read_to_string(&p).with_context(|| format!("no discover spec under {} (run `throng discover init`)", root.display()))?;
    let spec = DSpec::parse(&text)?;
    Ok((text, spec))
}

/// Write the spec. Refuses to overwrite one.
pub fn init(root: &Path, objective: &str, queues: &[PathBuf], runs_dir: Option<&Path>) -> Result<PathBuf> {
    let spec = DSpec {
        objective: objective.into(),
        queues: queues.iter().map(|q| q.to_string_lossy().replace('\\', "/")).collect(),
        runs_dir: runs_dir.map(|p| p.to_string_lossy().replace('\\', "/")),
        repo: None,
        params: DParams::default(),
    };
    spec.validate()?;
    let d = dir(root);
    std::fs::create_dir_all(d.join("records"))?;
    let p = d.join("spec.toml");
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).open(&p).with_context(|| format!("{} already exists or cannot be written", p.display()))?;
    std::io::Write::write_all(&mut f, toml::to_string(&spec)?.as_bytes())?;
    Ok(p)
}

// ---- inputs ----------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Goal {
    /// File name, e.g. `02-crate-x.sonnet.txt`.
    pub name: String,
    pub queue: String,
    pub blake3: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RunStat {
    pub id: String,
    pub result_blake3: String,
    /// The queue goal this run was for, when its goal text matches one.
    pub goal: Option<String>,
    pub status: String,
    pub success: bool,
    pub wall_ms: u64,
    pub tokens: u64,
    pub cost_usd: f64,
}

/// What the build tree of a queue goal holds, read once and hashed into the record.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BuildFact {
    pub goal: String,
    /// The tag `int/<goal file without .txt>` exists in `repo`.
    pub tag: bool,
    /// `bench/integrations/<id>.json` exists in the tagged tree, or (with a successful run)
    /// in the repo's working tree, or the root's when no repo is given.
    pub manifest: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SlugInput {
    pub slug: String,
    pub spec: String,
    pub spec_blake3: String,
    pub candidates: Vec<Candidate>,
    pub evidence_count: u64,
    pub evidence_head: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Inputs {
    pub spec: String,
    pub spec_blake3: String,
    pub goals: Vec<Goal>,
    pub runs: Vec<RunStat>,
    #[serde(default)]
    pub builds: Vec<BuildFact>,
    pub slugs: Vec<SlugInput>,
    /// The scheduling policy this plan was made with.
    #[serde(default)]
    pub policy: Option<policy::Choice>,
    /// Slugs under `.throng/decide` that could not be read, and why.
    pub skipped: Vec<(String, String)>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Record {
    pub id: String,
    /// The record before this one: the latest record is the one no other names.
    pub prev: Option<String>,
    pub engine_version: String,
    pub decide_engine: String,
    /// Unix milliseconds. Not part of the id.
    pub created_at: u64,
    pub hours: f64,
    pub budget_usd: f64,
    pub inputs: Inputs,
    pub params: DParams,
    pub result: plan::Plan,
}

fn hex(b: &[u8]) -> String {
    blake3::hash(b).to_hex().to_string()
}

type Texts = Vec<(String, String)>;

fn read_goals(spec: &DSpec) -> Result<(Vec<Goal>, Texts)> {
    let (mut goals, mut texts): (Vec<Goal>, Texts) = (Vec::new(), Vec::new());
    for q in &spec.queues {
        let rd = std::fs::read_dir(q).with_context(|| format!("queue {q} is not a readable directory"))?;
        let mut names: Vec<String> = rd.filter_map(|e| e.ok()?.file_name().into_string().ok()).filter(|n| n.ends_with(".sonnet.txt")).collect();
        names.sort();
        for n in names {
            if goals.iter().any(|g| g.name == n) {
                continue;
            }
            let bytes = std::fs::read(Path::new(q).join(&n))?;
            texts.push((n.clone(), String::from_utf8_lossy(&bytes).trim().to_string()));
            goals.push(Goal { name: n, queue: q.clone(), blake3: hex(&bytes) });
        }
    }
    Ok((goals, texts))
}

/// Where `throng run` logs live.
pub fn runs_dir(spec: &DSpec) -> Option<PathBuf> {
    if let Some(d) = &spec.runs_dir {
        return Some(PathBuf::from(d));
    }
    if let Ok(d) = std::env::var("LOCALAPPDATA") {
        return Some(PathBuf::from(d).join("throng").join("runs"));
    }
    std::env::var("HOME").ok().map(|h| PathBuf::from(h).join(".local/share/throng/runs"))
}

#[derive(Deserialize)]
struct ResultJson {
    id: Option<String>,
    status: Option<String>,
    winner: Option<Value>,
    applied: Option<bool>,
    verified_agents: Option<u64>,
    wall_ms: Option<u64>,
    tokens: Option<u64>,
    cost_usd: Option<f64>,
}

fn first_goal(p: &Path) -> Option<String> {
    use std::io::BufRead;
    let f = std::fs::File::open(p).ok()?;
    let line = std::io::BufReader::new(f).lines().next()?.ok()?;
    serde_json::from_str::<Value>(&line).ok()?.get("goal")?.as_str().map(|s| s.trim().to_string())
}

fn read_runs(spec: &DSpec, texts: &Texts) -> Vec<RunStat> {
    let Some(d) = runs_dir(spec) else { return Vec::new() };
    let Ok(rd) = std::fs::read_dir(d) else { return Vec::new() };
    let mut out = Vec::new();
    for e in rd.filter_map(|e| e.ok()) {
        let p = e.path();
        let Ok(bytes) = std::fs::read(p.join("result.json")) else { continue };
        let Ok(r) = serde_json::from_slice::<ResultJson>(&bytes) else { continue };
        let id = r.id.unwrap_or_else(|| e.file_name().to_string_lossy().into_owned());
        let goal = first_goal(&p.join("events.jsonl"))
            .and_then(|g| texts.iter().find(|(_, t)| !t.is_empty() && (g == *t || g.contains(t.as_str()) || (g.len() >= 40 && t.contains(g.as_str())))).map(|(n, _)| n.clone()));
        let status = r.status.unwrap_or_default();
        let success = r.winner.as_ref().is_some_and(|w| !w.is_null()) || r.applied == Some(true) || r.verified_agents.unwrap_or(0) > 0 || status == "verified" || status == "applied";
        out.push(RunStat {
            id,
            result_blake3: hex(&bytes),
            goal,
            status,
            success,
            wall_ms: r.wall_ms.unwrap_or(0),
            tokens: r.tokens.unwrap_or(0),
            cost_usd: r.cost_usd.filter(|c| c.is_finite() && *c >= 0.0).unwrap_or(0.0),
        });
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

fn read_slugs(root: &Path) -> (Vec<SlugInput>, Vec<(String, String)>) {
    let (mut ok, mut skipped) = (Vec::new(), Vec::new());
    let d = root.join(".throng").join("decide");
    let mut slugs: Vec<String> = match std::fs::read_dir(&d) {
        Ok(rd) => rd.filter_map(|e| e.ok()).filter(|e| e.path().join("spec.toml").is_file() && e.file_name() != policy::SLUG).filter_map(|e| e.file_name().into_string().ok()).collect(),
        Err(_) => Vec::new(),
    };
    slugs.sort();
    for slug in slugs {
        let one = || -> Result<SlugInput> {
            let (text, _) = decide::load_spec(root, &slug)?;
            let candidates = decide::candidates(root, &slug)?;
            let chain = evidence::read(root, &slug)?;
            Ok(SlugInput { slug: slug.clone(), spec_blake3: hex(text.as_bytes()), spec: text, candidates, evidence_count: chain.rows.len() as u64, evidence_head: chain.head })
        };
        match one() {
            Ok(s) => ok.push(s),
            Err(e) => skipped.push((slug, format!("{e:#}"))),
        }
    }
    (ok, skipped)
}

fn git_ok(repo: &Path, args: &[&str]) -> bool {
    std::process::Command::new("git").arg("-C").arg(repo).args(args).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status().map(|s| s.success()).unwrap_or(false)
}

fn read_builds(root: &Path, spec: &DSpec, goals: &[Goal], runs: &[RunStat]) -> Vec<BuildFact> {
    let repo = spec.repo.as_ref().map(PathBuf::from);
    goals
        .iter()
        .map(|g| {
            let stem = g.name.strip_suffix(".txt").unwrap_or(&g.name);
            let id = g.name.strip_suffix(".sonnet.txt").unwrap_or(&g.name).trim_start_matches(|c: char| c.is_ascii_digit()).trim_start_matches('-');
            let rel = format!("bench/integrations/{id}.json");
            let tag = repo.as_ref().is_some_and(|r| git_ok(r, &["rev-parse", "--verify", "--quiet", &format!("refs/tags/int/{stem}")]));
            let in_tag = tag && repo.as_ref().is_some_and(|r| git_ok(r, &["cat-file", "-e", &format!("int/{stem}:{rel}")]));
            let run_ok = runs.iter().any(|r| r.goal.as_deref() == Some(g.name.as_str()) && r.success);
            let on_disk = run_ok && repo.as_deref().unwrap_or(root).join(&rel).is_file();
            BuildFact { goal: g.name.clone(), tag, manifest: in_tag || on_disk }
        })
        .collect()
}

fn collect(root: &Path) -> Result<Inputs> {
    let (text, spec) = load_spec(root)?;
    let (goals, texts) = read_goals(&spec)?;
    let runs = read_runs(&spec, &texts);
    let builds = read_builds(root, &spec, &goals, &runs);
    let (slugs, skipped) = read_slugs(root);
    Ok(Inputs { spec_blake3: hex(text.as_bytes()), spec: text, goals, runs, builds, slugs, policy: Some(policy::current(root)), skipped })
}

/// The evidence prefix of each slug input, chain verified against the head.
fn slug_rows(root: &Path, inputs: &Inputs) -> Result<Vec<Vec<evidence::Row>>> {
    inputs
        .slugs
        .iter()
        .map(|s| {
            let chain = evidence::read_prefix(root, &s.slug, s.evidence_count).with_context(|| format!("evidence of '{}'", s.slug))?;
            if chain.head != s.evidence_head {
                bail!("evidence: line {} of '{}' does not hash to the recorded evidence head", s.evidence_count, s.slug);
            }
            Ok(chain.rows)
        })
        .collect()
}

// ---- records ---------------------------------------------------------

fn record_id(v: &Value) -> String {
    format!("x-{}", &decide::record_id(v)[2..])
}

pub fn load_record(root: &Path, id: &str) -> Result<Record> {
    let hexpart = id.strip_prefix("x-").unwrap_or("");
    if hexpart.len() != 16 || !hexpart.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("'{id}' is not a discover record id");
    }
    let p = dir(root).join("records").join(format!("{id}.json"));
    let text = std::fs::read_to_string(&p).with_context(|| format!("no discover record {id}"))?;
    let mut v: Value = serde_json::from_str(&text).with_context(|| format!("record {id} is not JSON"))?;
    round_value(&mut v);
    if v["id"].as_str() != Some(id) || record_id(&v) != id {
        bail!("record {id} was altered: its content does not hash to its id");
    }
    serde_json::from_value(v).with_context(|| format!("record {id} has the wrong shape"))
}

/// Every record, oldest first (following `prev`). An altered record is an error.
pub fn records(root: &Path) -> Result<Vec<Record>> {
    let d = dir(root).join("records");
    let mut all = Vec::new();
    if d.is_dir() {
        for e in std::fs::read_dir(d)? {
            let p = e?.path();
            if p.extension().is_some_and(|x| x == "json") {
                let id = p.file_stem().and_then(|s| s.to_str()).unwrap_or_default().to_string();
                all.push(load_record(root, &id)?);
            }
        }
    }
    all.sort_by(|a, b| (a.created_at, &a.id).cmp(&(b.created_at, &b.id)));
    let mut out: Vec<Record> = Vec::new();
    let mut prev: Option<String> = None;
    while let Some(i) = all.iter().position(|r| r.prev == prev) {
        let r = all.remove(i);
        prev = Some(r.id.clone());
        out.push(r);
    }
    out.extend(all);
    Ok(out)
}

pub fn latest(root: &Path) -> Result<Option<Record>> {
    Ok(records(root)?.pop())
}

/// Plan the next actions and write the record. The same inputs give the same
/// record: the latest one is returned when nothing changed.
pub fn next(root: &Path, hours: Option<f64>, budget_usd: Option<f64>) -> Result<Record> {
    let (_, spec) = load_spec(root)?;
    let hours = hours.unwrap_or(spec.params.default_hours);
    let budget_usd = budget_usd.unwrap_or(spec.params.default_budget_usd);
    if !(hours.is_finite() && hours > 0.0 && budget_usd.is_finite() && budget_usd > 0.0) {
        bail!("--hours and --budget-usd must be positive numbers");
    }
    let (hours, budget_usd) = (decide::round(hours), decide::round(budget_usd));
    let inputs = collect(root)?;
    let rows = slug_rows(root, &inputs)?;
    let result = plan::plan(&spec, &inputs, &rows, hours, budget_usd)?;
    let d = dir(root);
    std::fs::create_dir_all(d.join("records"))?;
    let _lock = Lock::take(&d)?;
    let prev_latest = latest(root)?;
    let mut record = Record {
        id: String::new(),
        prev: prev_latest.as_ref().and_then(|r| r.prev.clone()),
        engine_version: ENGINE_VERSION.into(),
        decide_engine: decide::ENGINE_VERSION.into(),
        created_at: decide::now_ms(),
        hours,
        budget_usd,
        inputs,
        params: spec.params.clone(),
        result,
    };
    let finish = |r: &Record| -> Result<(String, Value)> {
        let mut v = serde_json::to_value(r)?;
        round_value(&mut v);
        let id = record_id(&v);
        v["id"] = Value::String(id.clone());
        Ok((id, v))
    };
    // Same content as the latest record (ignoring where it sits in the chain)?
    let (id0, _) = finish(&record)?;
    if let Some(l) = &prev_latest {
        if l.id == id0 {
            return Ok(l.clone());
        }
        record.prev = Some(l.id.clone());
    }
    let (id, v) = finish(&record)?;
    let records = d.join("records");
    let tmp = records.join(format!("{id}.{}.tmp", std::process::id()));
    std::fs::write(&tmp, serde_json::to_string_pretty(&v)?)?;
    std::fs::rename(&tmp, records.join(format!("{id}.json")))?;
    load_record(root, &id)
}

/// Recompute a record from its stored inputs and the evidence prefixes.
pub fn replay(root: &Path, id: &str) -> Result<Record> {
    let r = load_record(root, id)?;
    if r.engine_version != ENGINE_VERSION || r.decide_engine != decide::ENGINE_VERSION {
        bail!("record was made by engines {} / {}, this is {ENGINE_VERSION} / {}", r.engine_version, r.decide_engine, decide::ENGINE_VERSION);
    }
    if hex(r.inputs.spec.as_bytes()) != r.inputs.spec_blake3 {
        bail!("stored spec does not match spec_blake3");
    }
    let mut spec = DSpec::parse(&r.inputs.spec)?;
    round_params(&mut spec.params);
    let mut stored = r.params.clone();
    round_params(&mut stored);
    if spec.params != stored {
        bail!("recorded params differ from the recorded spec");
    }
    for s in &r.inputs.slugs {
        if hex(s.spec.as_bytes()) != s.spec_blake3 {
            bail!("stored spec of '{}' does not match its hash", s.slug);
        }
    }
    let rows = slug_rows(root, &r.inputs)?;
    let again = plan::plan(&spec, &r.inputs, &rows, r.hours, r.budget_usd)?;
    let (mut now, mut then) = (serde_json::to_value(&again)?, serde_json::to_value(&r.result)?);
    round_value(&mut now);
    round_value(&mut then);
    if canonical_json(&now) != canonical_json(&then) {
        bail!("recomputing the plan gives a different result");
    }
    Ok(r)
}

fn round_params(p: &mut DParams) {
    for x in [
        &mut p.weight_hours,
        &mut p.alpha,
        &mut p.prior_n,
        &mut p.prior_strength,
        &mut p.min_value,
        &mut p.default_hours,
        &mut p.default_budget_usd,
        &mut p.default_latency_s,
        &mut p.default_cost_usd,
        &mut p.default_build_hours,
        &mut p.default_build_usd,
    ] {
        *x = decide::round(*x);
    }
    for r in p.ranges.values_mut() {
        *r = [decide::round(r[0]), decide::round(r[1])];
    }
}

/// Is `tag` authorized by record `id`, and is `id` the latest record, today?
pub fn check(root: &Path, id: &str, tag: &str) -> Result<decide::gate::GateOk, decide::gate::GateError> {
    use decide::gate::GateError;
    let fail = |check: &'static str, e: anyhow::Error| GateError { check, detail: format!("{e:#}") };
    let r = replay(root, id).map_err(|e| {
        let m = format!("{e:#}");
        let check = if m.contains("not a discover record id") || m.contains("no discover record") || m.contains("was altered") || m.contains("wrong shape") {
            "record"
        } else if m.contains("evidence") {
            "evidence"
        } else {
            "replay"
        };
        fail(check, e)
    })?;
    if !r.result.authorized_tags.iter().any(|t| t == tag) {
        return Err(fail("tag", anyhow!("'{tag}' is not authorized by {id}")));
    }
    if let Some(l) = latest(root).map_err(|e| fail("revocation", e))? {
        if l.id != r.id {
            return Err(fail("revoked", anyhow!("{id} is not the latest record ({}): only the latest record authorizes tags", l.id)));
        }
    }
    let action = tag.split(':').next().unwrap_or_default().to_string();
    let arm = tag.splitn(2, ':').nth(1).unwrap_or_default().to_string();
    Ok(decide::gate::GateOk { id: r.id, tag: tag.into(), action, arm, rescored: 0, rescore_skipped: 0 })
}

// ---- report ----------------------------------------------------------

#[derive(Clone, Debug, Serialize)]
pub struct Adoption {
    pub arm: String,
    pub record: String,
    /// Mean utility of the adopted arm minus the incumbent's, in that record.
    pub lift: f64,
}

#[derive(Clone, Debug, Serialize)]
pub struct SlugReport {
    pub slug: String,
    pub adoption: Option<Adoption>,
    pub measurement_rows: u64,
    pub hours: f64,
    pub usd: f64,
}

#[derive(Clone, Debug, Serialize)]
pub struct Report {
    pub slugs: Vec<SlugReport>,
    pub build_hours: f64,
    pub build_usd: f64,
    pub hours: f64,
    pub usd: f64,
    /// Sum of the measured lifts of adopted arms whose decision replays.
    pub verified_gain: f64,
    pub gain_per_hour: Option<f64>,
    pub gain_per_usd: Option<f64>,
    /// The scheduling policy `discover next` uses now (docs/discover.md).
    pub policy: String,
    /// Mean simulated gain per hour / dollar of that policy over its `discover simulate` seeds.
    pub simulated_gain_per_hour: Option<f64>,
    pub simulated_gain_per_usd: Option<f64>,
    pub simulated_seeds: u64,
    /// realized / simulated gain per hour: 1 means the simulator was calibrated.
    pub calibration_per_hour: Option<f64>,
    pub note: &'static str,
}

pub fn report(root: &Path) -> Result<Report> {
    let (_, spec) = load_spec(root)?;
    let (goals, texts) = read_goals(&spec)?;
    let runs = read_runs(&spec, &texts);
    let (slugs, _) = read_slugs(root);
    let mut out = Vec::new();
    for s in &slugs {
        let rows = evidence::read(root, &s.slug)?.rows;
        let (mut hours, mut usd, mut n) = (0.0, 0.0, 0u64);
        for r in rows.iter().filter(|r| r.kind == evidence::Kind::Measurement) {
            n += 1;
            hours += r.metrics.get("latency_s").copied().unwrap_or(0.0) / 3600.0;
            usd += r.metrics.get("cost_usd").copied().unwrap_or(0.0);
        }
        let mut adoption = None;
        if let Some(rec) = decide::records(root, &s.slug)?.pop().filter(|r| r.result.action == "adopt") {
            if decide::gate::replay(root, &s.slug, &rec.id).is_ok() {
                let inc = decide::Spec::parse(&rec.inputs.spec)?.incumbent;
                let mean = |a: &str| rec.result.per_arm.iter().find(|x| x.arm == a).and_then(|x| x.mean_utility);
                if let (Some(a), Some(i)) = (mean(&rec.result.arm), mean(&inc)) {
                    adoption = Some(Adoption { arm: rec.result.arm.clone(), record: rec.id.clone(), lift: decide::round(a - i) });
                }
            }
        }
        out.push(SlugReport { slug: s.slug.clone(), adoption, measurement_rows: n, hours: decide::round(hours), usd: decide::round(usd) });
    }
    let (mut bh, mut bu) = (0.0, 0.0);
    for r in runs.iter().filter(|r| r.goal.as_ref().is_some_and(|g| goals.iter().any(|x| &x.name == g))) {
        bh += r.wall_ms as f64 / 3.6e6;
        bu += r.cost_usd;
    }
    let hours = out.iter().map(|s| s.hours).sum::<f64>() + bh;
    let usd = out.iter().map(|s| s.usd).sum::<f64>() + bu;
    let gain: f64 = out.iter().filter_map(|s| s.adoption.as_ref().map(|a| a.lift)).sum();
    let choice = policy::current(root);
    let (mut sh, mut su, mut sn) = (0.0, 0.0, 0u64);
    if let Ok(chain) = evidence::read(root, policy::SLUG) {
        for r in chain.rows.iter().filter(|r| r.kind == evidence::Kind::Measurement && r.arm == choice.name) {
            if let (Some(h), Some(u)) = (r.metrics.get("verified_gain_per_hour"), r.metrics.get("verified_gain_per_dollar")) {
                sh += h;
                su += u;
                sn += 1;
            }
        }
    }
    let sim_h = (sn > 0).then(|| decide::round(sh / sn as f64));
    let realized_h = (hours > 0.0).then(|| decide::round(gain / hours));
    Ok(Report {
        slugs: out,
        build_hours: decide::round(bh),
        build_usd: decide::round(bu),
        hours: decide::round(hours),
        usd: decide::round(usd),
        verified_gain: decide::round(gain),
        gain_per_hour: (hours > 0.0).then(|| decide::round(gain / hours)),
        gain_per_usd: (usd > 0.0).then(|| decide::round(gain / usd)),
        policy: choice.name,
        simulated_gain_per_hour: sim_h,
        simulated_gain_per_usd: (sn > 0).then(|| decide::round(su / sn as f64)),
        simulated_seeds: sn,
        calibration_per_hour: realized_h.zip(sim_h).filter(|(_, s)| *s != 0.0).map(|(r, s)| decide::round(r / s)),
        note: "lift is decide's measured gain; a release still needs decide's adopt and a pre-registered fixed-n held-out evaluation (docs/discover.md)",
    })
}
