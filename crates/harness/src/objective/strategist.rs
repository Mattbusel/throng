//! The Strategist: reads the spec's sources and asks the model lane for a
//! VictoryModel (strict JSON), validating and retrying. See docs/objective.md.

use super::model::{Requirement, VictoryModel};
use super::spec::Spec;
use super::{extract_json, latest_version, save_versioned, ModelLane};
use crate::models::Fetch;
use anyhow::{bail, Result};
use std::path::Path;

pub const MAX_RETRIES: usize = 2;
const MAX_SOURCE_CHARS: usize = 60_000;

pub const SCHEMA_HINT: &str = r#"{
  "success": "one paragraph: what winning concretely looks like",
  "requirements": [{"quote": "VERBATIM text from a source", "source": "file or url", "covers": "metric id or deliverable that owns it"}],
  "categories": [{"name": "prize/category", "fit": 0.0-1.0, "value": number}],
  "metrics": [{"id": "snake_id", "definition": "...", "kind": "risk|coverage|other", "direction": "maximize|minimize", "unit": "...",
               "target": number, "ceiling": {"value": number, "method": "how the ceiling was computed or estimated"},
               "measure": "shell command whose last stdout line is {\"value\": number}", "pair": "id of anti-gaming companion or null", "weight": 1.0}],
  "competitors": [{"approach": "...", "expected": {"metric_id": number}, "benchmark": "how to implement and measure it as a baseline"}],
  "constraints": ["hard constraint, as text"],
  "assumptions": [{"text": "...", "falsified_by": "a test that would falsify it"}],
  "gaps": [{"metric": "id", "current": number|null, "target": number, "ceiling": number, "hypothesis": "...", "action": "...", "expected_delta": number, "hours": number, "p_success": 0.0-1.0}]
}"#;

pub const METHOD: &str = "Method. Work backward from success. \
(I1) Quote EVERY requirement verbatim from the sources, each mapped to a metric id or deliverable in `covers`. \
(I2) Enumerate every prize/category and its fit and value. \
(I3, I5) Turn every goal into a metric with a measure command, a numeric target and a ceiling, stating the method used to get the ceiling. No text-only objectives, no subjective probabilities. \
(I4) Pair every risk metric (errors, false alarms) with a coverage metric (decisiveness, recall) via `pair`; abstaining is not winning. \
(I8) Name the strongest plausible competing approaches and say how to benchmark each as a baseline with the same metrics. \
(I11) List constraints as hard constraints. List assumptions, each with a falsifier. \
(I10) List gaps prioritized by value x p_success / hours, given the hours before the deadline. \
Reply with ONE JSON object only (no prose, no fences) matching this schema:\n";

pub struct Sources {
    pub text: String,
    /// Sources that could not be read or fetched (requirement gaps).
    pub unfetched: Vec<String>,
}

fn is_url(s: &str) -> bool {
    s.starts_with("http://") || s.starts_with("https://")
}

fn clip(s: &str) -> String {
    s.chars().take(MAX_SOURCE_CHARS).collect()
}

/// Read every source: files are read, URLs fetched when a fetcher exists.
pub async fn read_sources(spec: &Spec, base: &Path, fetch: Option<&dyn Fetch>) -> Sources {
    let mut text = String::new();
    let mut unfetched = Vec::new();
    for s in &spec.sources {
        let body = if is_url(s) {
            match fetch {
                Some(f) => f.get(s).await.ok(),
                None => None,
            }
        } else {
            let p = Path::new(s);
            std::fs::read_to_string(p).or_else(|_| std::fs::read_to_string(base.join(&spec.workspace).join(s))).or_else(|_| std::fs::read_to_string(base.join(s))).ok()
        };
        match body {
            Some(b) => text.push_str(&format!("\n=== SOURCE: {s} ===\n{}\n", clip(&b))),
            None => unfetched.push(s.clone()),
        }
    }
    Sources { text, unfetched }
}

fn spec_summary(spec: &Spec) -> String {
    format!(
        "OBJECTIVE: {}\nDEADLINE: {}\nCONSTRAINTS: {}\nNOW: {}\n",
        spec.objective,
        spec.deadline.clone().unwrap_or_else(|| "none".into()),
        serde_json::to_string(&spec.constraints).unwrap_or_default(),
        super::now_rfc3339()
    )
}

/// Ask `lane` for JSON matching the schema; validate; retry with the errors.
/// Returns the parsed model.
pub(crate) async fn ask_model(lane: &dyn ModelLane, system: &str, user: &str) -> Result<(VictoryModel, String)> {
    let mut prompt = user.to_string();
    let mut last = String::new();
    for attempt in 0..=MAX_RETRIES {
        let reply = lane.complete(system, &prompt).await?;
        let err = match extract_json(&reply).map(serde_json::from_str::<VictoryModel>) {
            None => "no JSON object found in the reply".to_string(),
            Some(Err(e)) => format!("JSON does not match the schema: {e}"),
            Some(Ok(m)) => match m.validate() {
                Ok(()) => return Ok((m, reply.clone())),
                Err(e) => e.to_string(),
            },
        };
        last = err.clone();
        if attempt < MAX_RETRIES {
            prompt = format!("{user}\n\nYour previous reply was rejected:\n{err}\nFix every problem and reply with the complete corrected JSON object only.");
        }
    }
    bail!("model did not produce a valid VictoryModel after {} attempts: {last}", MAX_RETRIES + 1)
}

/// Run the Strategist: writes model.v<N>.json and model.json under `dir`.
pub async fn plan(dir: &Path, root: &Path, spec: &Spec, lane: &dyn ModelLane, fetch: Option<&dyn Fetch>) -> Result<VictoryModel> {
    let src = read_sources(spec, root, fetch).await;
    let mut user = format!("{}\n", spec_summary(spec));
    user.push_str(&src.text);
    if !src.unfetched.is_empty() {
        user.push_str(&format!("\nUNFETCHED SOURCES (could not be read; treat as requirement gaps): {}\n", src.unfetched.join(", ")));
    }
    let system = format!("You are the Strategist of an objective-optimization system.\n{METHOD}{SCHEMA_HINT}");
    let (mut m, _) = ask_model(lane, &system, &user).await?;
    for u in &src.unfetched {
        m.requirements.push(Requirement { quote: format!("unfetched: {u}"), source: u.clone(), covers: "unfetched".into() });
    }
    m.version = latest_version(dir) + 1;
    std::fs::create_dir_all(dir)?;
    save_versioned(dir, &m)?;
    Ok(m)
}

#[cfg(test)]
mod tests {
    use super::super::fake::FakeLane;
    use super::*;

    const GOOD: &str = r#"```json
{"success":"win","requirements":[{"quote":"must be fast","source":"rules.md","covers":"speed"}],
 "metrics":[{"id":"speed","target":10,"measure":"echo {}","ceiling":{"value":20,"method":"x"}}]}
```"#;

    #[tokio::test]
    async fn retries_on_invalid_then_accepts() {
        let d = tempfile::tempdir().unwrap();
        let lane = FakeLane::new(&["not json at all", r#"{"metrics":[{"id":"a","kind":"risk","target":1,"measure":"x"}]}"#, GOOD]);
        let mut spec = Spec::new("be fast");
        spec.sources = vec!["https://example.com/rules".into()];
        let m = plan(d.path(), d.path(), &spec, &lane, None).await.unwrap();
        assert_eq!(m.metrics[0].id, "speed");
        assert_eq!(m.version, 1);
        assert!(d.path().join("model.v1.json").exists() && d.path().join("model.json").exists());
        assert!(m.requirements.iter().any(|r| r.covers == "unfetched"));
        let prompts = lane.prompts.lock();
        assert_eq!(prompts.len(), 3);
        assert!(prompts[2].contains("coverage pair") || prompts[2].contains("rejected"));
    }

    #[tokio::test]
    async fn gives_up_after_two_retries() {
        let d = tempfile::tempdir().unwrap();
        let lane = FakeLane::new(&["x", "y", "z", GOOD]);
        let e = plan(d.path(), d.path(), &Spec::new("o"), &lane, None).await;
        assert!(e.is_err());
        assert!(!d.path().join("model.json").exists());
    }
}
