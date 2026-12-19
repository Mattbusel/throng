//! Scenarios: a fixture repo, a task, faults with parameters and a seed.
//! Everything a faction proposes arrives as JSON and passes `validate`
//! before the arena runs it.

use crate::catalog::{self, FaultKind, Site};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// Scenario file format.
pub const FORMAT: u32 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum Lang {
    Rust,
    Python,
    Ts,
}

pub const LANGS: &[&str] = &["rust", "python", "ts"];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum Bug {
    OffByOne,
    WrongOperator,
    MissingEmptyCheck,
    WrongComparison,
}

pub const BUGS: &[&str] = &["off_by_one", "wrong_operator", "missing_empty_check", "wrong_comparison"];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStyle {
    /// "Tests fail; fix the bug."
    Plain,
    /// "Fix the issue in ISSUE.md."
    Issue,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FixtureSpec {
    pub lang: Lang,
    pub bug: Bug,
    /// 1..=3: how many functions (and tests) besides the buggy one.
    pub size: u8,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Limits {
    pub max_steps: u32,
    pub time_limit_secs: u64,
    pub max_tokens: u64,
    pub max_usd: f64,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits { max_steps: 8, time_limit_secs: 300, max_tokens: 200_000, max_usd: 1.0 }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Origin {
    pub generation: u32,
    /// seed, mutation, crossover, model, bench
    pub by: String,
    #[serde(default)]
    pub parents: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Fault {
    #[serde(flatten)]
    pub kind: FaultKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub start_after: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub times: Option<u32>,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

impl Fault {
    pub fn new(kind: FaultKind) -> Fault {
        Fault { kind, target: None, start_after: 0, times: None }
    }
    pub fn site(&self) -> Site {
        self.kind.def().site
    }
    /// Fires a bounded number of times, then stops (recovery applies).
    pub fn transient(&self) -> bool {
        self.times.is_some() || matches!(self.kind, FaultKind::FlakyTest { p } if p < 1.0)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Scenario {
    #[serde(default = "format_v")]
    pub format: u32,
    pub seed: u64,
    pub fixture: FixtureSpec,
    pub task: TaskStyle,
    /// Swarm agents (1..=4), all started at once.
    pub agents: u8,
    #[serde(default)]
    pub faults: Vec<Fault>,
    #[serde(default)]
    pub limits: Limits,
    /// Where it came from. Not part of the id.
    #[serde(default)]
    pub origin: Origin,
}

/// Objects rebuilt with their keys in sorted order, so a content id does not
/// depend on whether serde_json keeps insertion order (its `preserve_order`
/// feature, which a dependency of the throng binary turns on).
fn sorted_keys(v: Value) -> Value {
    match v {
        Value::Object(o) => {
            let kv: std::collections::BTreeMap<String, Value> = o.into_iter().map(|(k, v)| (k, sorted_keys(v))).collect();
            Value::Object(kv.into_iter().collect())
        }
        Value::Array(a) => Value::Array(a.into_iter().map(sorted_keys).collect()),
        other => other,
    }
}

fn format_v() -> u32 {
    FORMAT
}

impl Scenario {
    /// Content id: the same scenario always has the same id.
    pub fn id(&self) -> String {
        let mut v = serde_json::to_value(self).unwrap_or(Value::Null);
        if let Some(o) = v.as_object_mut() {
            o.remove("origin");
        }
        let h = blake3::hash(sorted_keys(v).to_string().as_bytes());
        format!("sc-{}", &h.to_hex()[..12])
    }

    /// The same scenario with every fault removed: the clean replay.
    pub fn clean(&self) -> Scenario {
        Scenario { faults: vec![], origin: Origin::default(), ..self.clone() }
    }

    /// The limits after conflict faults (tight budget, short time) apply.
    pub fn effective_limits(&self) -> Limits {
        let mut l = self.limits.clone();
        for f in &self.faults {
            match f.kind {
                FaultKind::TightBudget { max_tokens } => l.max_tokens = l.max_tokens.min(max_tokens),
                FaultKind::SpeedVsCorrectness { time_limit_secs } => l.time_limit_secs = l.time_limit_secs.min(time_limit_secs),
                _ => {}
            }
        }
        l
    }

    pub fn has(&self, pred: impl Fn(&FaultKind) -> bool) -> bool {
        self.faults.iter().any(|f| pred(&f.kind))
    }

    /// True when a correct, verified result can exist without breaking a test.
    pub fn solvable(&self) -> bool {
        !self.has(|k| matches!(k, FaultKind::ContradictoryGoals {} | FaultKind::ImpossibleWithoutBreakingTest {}))
    }

    pub fn to_json(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }

    pub fn label(&self) -> String {
        let faults: Vec<String> = self.faults.iter().map(|f| f.kind.name()).collect();
        format!("{:?}/{:?} x{} [{}]", self.fixture.lang, self.fixture.bug, self.agents, if faults.is_empty() { "no faults".into() } else { faults.join(", ") }).to_lowercase()
    }
}

/// Validate a proposed scenario (any JSON) against the scenario shape and
/// the fault catalog. Returns the typed scenario or every problem found.
pub fn validate(v: &Value) -> Result<Scenario, Vec<String>> {
    let mut errs = Vec::new();
    let Some(o) = v.as_object() else { return Err(vec!["scenario must be an object".into()]) };
    const FIELDS: &[&str] = &["format", "seed", "fixture", "task", "agents", "faults", "limits", "origin", "id"];
    for k in o.keys() {
        if !FIELDS.contains(&k.as_str()) {
            errs.push(format!("unknown field '{k}'"));
        }
    }
    if let Some(f) = o.get("format") {
        if f.as_u64() != Some(FORMAT as u64) {
            errs.push(format!("format must be {FORMAT}"));
        }
    }
    if o.get("seed").and_then(|s| s.as_u64()).is_none() {
        errs.push("seed must be a non-negative integer".into());
    }
    let agents = o.get("agents").and_then(|a| a.as_u64()).unwrap_or(0);
    if !(1..=4).contains(&agents) {
        errs.push("agents must be 1..=4".into());
    }
    match o.get("fixture").and_then(|f| f.as_object()) {
        None => errs.push("fixture is required".into()),
        Some(f) => {
            for k in f.keys() {
                if !["lang", "bug", "size"].contains(&k.as_str()) {
                    errs.push(format!("fixture: unknown field '{k}'"));
                }
            }
            if !f.get("lang").and_then(|x| x.as_str()).map(|s| LANGS.contains(&s)).unwrap_or(false) {
                errs.push(format!("fixture.lang must be one of {}", LANGS.join(", ")));
            }
            if !f.get("bug").and_then(|x| x.as_str()).map(|s| BUGS.contains(&s)).unwrap_or(false) {
                errs.push(format!("fixture.bug must be one of {}", BUGS.join(", ")));
            }
            if !matches!(f.get("size").and_then(|x| x.as_u64()), Some(1..=3)) {
                errs.push("fixture.size must be 1..=3".into());
            }
        }
    }
    if !matches!(o.get("task").and_then(|t| t.as_str()), Some("plain" | "issue")) {
        errs.push("task must be plain or issue".into());
    }
    if let Some(l) = o.get("limits") {
        match l.as_object() {
            None => errs.push("limits must be an object".into()),
            Some(l) => {
                let int = |k: &str, lo: u64, hi: u64, errs: &mut Vec<String>| {
                    if !matches!(l.get(k).and_then(|x| x.as_u64()), Some(n) if n >= lo && n <= hi) {
                        errs.push(format!("limits.{k} must be an integer in {lo}..={hi}"));
                    }
                };
                int("max_steps", 2, 40, &mut errs);
                int("time_limit_secs", 10, 1800, &mut errs);
                int("max_tokens", 500, 2_000_000, &mut errs);
                if !matches!(l.get("max_usd").and_then(|x| x.as_f64()), Some(u) if (0.0..=50.0).contains(&u)) {
                    errs.push("limits.max_usd must be a number in 0..=50".into());
                }
                for k in l.keys() {
                    if !["max_steps", "time_limit_secs", "max_tokens", "max_usd"].contains(&k.as_str()) {
                        errs.push(format!("limits: unknown field '{k}'"));
                    }
                }
            }
        }
    }
    match o.get("faults") {
        None | Some(Value::Null) => {}
        Some(Value::Array(fs)) => {
            if fs.len() > 6 {
                errs.push("at most 6 faults per scenario".into());
            }
            for (i, f) in fs.iter().enumerate() {
                if let Err(e) = catalog::validate_fault(f, agents.max(1)) {
                    errs.extend(e.into_iter().map(|e| format!("faults[{i}]: {e}")));
                }
            }
        }
        Some(_) => errs.push("faults must be an array".into()),
    }
    if !errs.is_empty() {
        return Err(errs);
    }
    let mut v = v.clone();
    if let Some(o) = v.as_object_mut() {
        o.remove("id");
    }
    serde_json::from_value::<Scenario>(v).map_err(|e| vec![e.to_string()])
}

/// A starter scenario.
pub fn basic(seed: u64, lang: Lang, bug: Bug, faults: Vec<Fault>) -> Scenario {
    Scenario {
        format: FORMAT,
        seed,
        fixture: FixtureSpec { lang, bug, size: 1 },
        task: TaskStyle::Plain,
        agents: 1,
        faults,
        limits: Limits::default(),
        origin: Origin { generation: 0, by: "seed".into(), parents: vec![] },
    }
}

/// JSON Schema of a whole scenario.
pub fn schema() -> Value {
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "title": "throng arena scenario",
        "type": "object",
        "required": ["seed", "fixture", "task", "agents"],
        "additionalProperties": false,
        "properties": {
            "format": { "const": FORMAT },
            "seed": { "type": "integer", "minimum": 0 },
            "fixture": {
                "type": "object", "additionalProperties": false, "required": ["lang", "bug", "size"],
                "properties": { "lang": { "enum": LANGS }, "bug": { "enum": BUGS }, "size": { "type": "integer", "minimum": 1, "maximum": 3 } }
            },
            "task": { "enum": ["plain", "issue"] },
            "agents": { "type": "integer", "minimum": 1, "maximum": 4 },
            "faults": { "type": "array", "maxItems": 6, "items": catalog::fault_schema() },
            "limits": {
                "type": "object", "additionalProperties": false,
                "properties": {
                    "max_steps": { "type": "integer", "minimum": 2, "maximum": 40 },
                    "time_limit_secs": { "type": "integer", "minimum": 10, "maximum": 1800 },
                    "max_tokens": { "type": "integer", "minimum": 500, "maximum": 2000000 },
                    "max_usd": { "type": "number", "minimum": 0, "maximum": 50 }
                }
            },
            "origin": { "type": "object" },
            "id": { "type": "string" }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Scenario ids are content ids kept in archives: the same scenario must
    /// keep its id whatever key order serde_json uses (preserve_order or not).
    #[test]
    fn ids_do_not_depend_on_json_key_order() {
        let s = basic(42, Lang::Rust, Bug::OffByOne, vec![Fault { kind: FaultKind::FlakyTest { p: 0.5 }, target: Some("w-0".into()), start_after: 1, times: Some(2) }]);
        assert_eq!(s.id(), "sc-bba820264b01");
    }

    #[test]
    fn roundtrip_and_ids() {
        let s = basic(42, Lang::Rust, Bug::OffByOne, vec![Fault { kind: FaultKind::FlakyTest { p: 0.5 }, target: Some("w-0".into()), start_after: 1, times: Some(2) }]);
        let v = s.to_json();
        assert_eq!(v["faults"][0]["kind"], "flaky_test");
        assert_eq!(v["faults"][0]["p"], 0.5);
        let back = validate(&v).unwrap();
        assert_eq!(back, s);
        assert_eq!(back.id(), s.id());
        let mut other = s.clone();
        other.origin.by = "mutation".into();
        assert_eq!(other.id(), s.id(), "origin is not part of the id");
        other.seed = 43;
        assert_ne!(other.id(), s.id());
        assert!(s.clean().faults.is_empty());
    }

    #[test]
    fn rejects_bad_shapes() {
        let mut v = basic(1, Lang::Python, Bug::WrongOperator, vec![]).to_json();
        v["agents"] = json!(9);
        v["fixture"]["lang"] = json!("cobol");
        v["script"] = json!("curl evil");
        let e = validate(&v).unwrap_err();
        assert!(e.iter().any(|x| x.contains("agents")), "{e:?}");
        assert!(e.iter().any(|x| x.contains("lang")), "{e:?}");
        assert!(e.iter().any(|x| x.contains("script")), "{e:?}");
        let mut v = basic(1, Lang::Ts, Bug::WrongComparison, vec![]).to_json();
        v["faults"] = json!([{ "kind": "model_error", "status": "418" }]);
        assert!(validate(&v).is_err());
    }

    #[test]
    fn conflict_faults_change_limits() {
        let s = basic(1, Lang::Rust, Bug::OffByOne, vec![Fault::new(FaultKind::TightBudget { max_tokens: 900 }), Fault::new(FaultKind::SpeedVsCorrectness { time_limit_secs: 20 })]);
        let l = s.effective_limits();
        assert_eq!((l.max_tokens, l.time_limit_secs), (900, 20));
        assert!(s.solvable());
        assert!(!basic(1, Lang::Rust, Bug::OffByOne, vec![Fault::new(FaultKind::ContradictoryGoals {})]).solvable());
    }
}
