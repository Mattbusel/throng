//! The Critic: code checks first (I1, I4-I7, I12), then the model revises the
//! VictoryModel. Writes model.v<N+1>.json and appends to journal.md.

use super::model::{Direction, MetricKind, VictoryModel};
use super::scoreboard::Entry;
use super::strategist::{ask_model, SCHEMA_HINT};
use super::{latest_version, now_rfc3339, save_versioned, ModelLane};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::Path;

/// An executed action with its predicted and measured metric delta (I12).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ActionRecord {
    pub id: String,
    pub metric: String,
    pub predicted_delta: f64,
    #[serde(default)]
    pub measured_delta: Option<f64>,
}

/// Load `actions.jsonl` (one ActionRecord per line); missing file = none.
pub fn load_actions(dir: &Path) -> Vec<ActionRecord> {
    std::fs::read_to_string(dir.join("actions.jsonl")).map(|s| s.lines().filter_map(|l| serde_json::from_str(l).ok()).collect()).unwrap_or_default()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    PredictionError,
    CeilingRaise,
    SearchedOnly,
    UncoveredRequirement,
    Gaming,
    Unmeasured,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Finding {
    pub kind: Kind,
    pub subject: String,
    pub text: String,
}

fn series(history: &[Entry], metric: &str) -> Vec<f64> {
    history.iter().filter(|e| e.ok && e.metric == metric).filter_map(|e| e.value).collect()
}

fn improving(dir: Direction, first: f64, last: f64) -> bool {
    match dir {
        Direction::Maximize => last > first,
        Direction::Minimize => last < first,
    }
}

/// The code checks. Pure: no model involved.
pub fn checks(model: &VictoryModel, history: &[Entry], actions: &[ActionRecord]) -> Vec<Finding> {
    let mut f = Vec::new();
    let mut add = |kind, subject: &str, text: String| f.push(Finding { kind, subject: subject.to_string(), text });
    // I12: prediction error per action.
    for a in actions {
        if let Some(meas) = a.measured_delta {
            let err = (meas - a.predicted_delta).abs() / a.predicted_delta.abs().max(1e-9);
            if err > 0.5 {
                add(
                    Kind::PredictionError,
                    &a.id,
                    format!("action '{}' predicted {:+} on '{}' but measured {:+} (error {:.0}%, I12): explain why and recalibrate", a.id, a.predicted_delta, a.metric, meas, err * 100.0),
                );
            }
        } else {
            add(Kind::Unmeasured, &a.id, format!("action '{}' has no measured delta for '{}' (I7, I12)", a.id, a.metric));
        }
    }
    for m in &model.metrics {
        let vals = series(history, &m.id);
        let cur = vals.last().copied();
        // I7: no claim without a measured value.
        if cur.is_none() {
            add(Kind::Unmeasured, &m.id, format!("metric '{}' has no measured value; no claim about it is allowed (I7)", m.id));
        }
        // I5: near ceiling with the target beyond it.
        if let (Some(c), Some(ceil), Some(t)) = (cur, &m.ceiling, m.target) {
            let (near, beyond) = match m.direction {
                Direction::Maximize => (c >= 0.9 * ceil.value, t > ceil.value),
                Direction::Minimize => (c <= ceil.value + 0.1 * ceil.value.abs(), t < ceil.value),
            };
            if near && beyond {
                add(Kind::CeilingRaise, &m.id, format!("metric '{}' is near its ceiling ({c} vs {}) while the target {t} lies beyond it: propose changes of evidence, architecture or method that raise the ceiling, not more of the same (I5)", m.id, ceil.value));
            }
        }
        // I6: searched-only evidence.
        let hay = format!("{} {}", m.definition, m.ceiling.as_ref().map(|c| c.method.as_str()).unwrap_or("")).to_lowercase();
        if hay.contains("searched") {
            add(Kind::SearchedOnly, &m.id, format!("metric '{}' rests on search/sampling only: propose an exhaustive or formal check (enumeration, SMT, property tests) (I6)", m.id));
        }
        // I4: risk improving while its coverage pair falls.
        if m.kind == MetricKind::Risk {
            if let Some(p) = m.pair.as_deref().and_then(|p| model.metric(p)) {
                let (rv, pv) = (series(history, &m.id), series(history, &p.id));
                if rv.len() >= 2 && pv.len() >= 2 && improving(m.direction, rv[0], *rv.last().unwrap()) && improving(p.direction, *pv.last().unwrap(), pv[0]) {
                    add(Kind::Gaming, &m.id, format!("risk metric '{}' improves while its coverage pair '{}' falls: possible gaming by abstaining (I4)", m.id, p.id));
                }
            }
        }
    }
    // I1: requirements need an owner.
    for r in &model.requirements {
        let owned = !r.covers.trim().is_empty();
        if !owned {
            let q: String = r.quote.chars().take(80).collect();
            add(Kind::UncoveredRequirement, &q, format!("requirement \"{q}\" ({}) has no covering metric or deliverable (I1)", r.source));
        }
    }
    f
}

pub fn render_findings(f: &[Finding]) -> String {
    if f.is_empty() {
        "(no code findings)".into()
    } else {
        f.iter().map(|x| format!("- [{:?}] {}", x.kind, x.text)).collect::<Vec<_>>().join("\n")
    }
}

pub struct CritiqueResult {
    pub model: VictoryModel,
    pub findings: Vec<Finding>,
    pub lessons: Vec<String>,
}

/// One Critic pass. `lessons_sink` receives the one-line lessons (knowledge
/// store / vault writer) when configured.
pub async fn critique(
    dir: &Path,
    model: &VictoryModel,
    history: &[Entry],
    actions: &[ActionRecord],
    lane: &dyn ModelLane,
    lessons_sink: Option<&(dyn Fn(&[String]) + Sync)>,
) -> Result<CritiqueResult> {
    let findings = checks(model, history, actions);
    let system = format!(
        "You are the Critic of an objective-optimization system. Revise the VictoryModel given the findings. \
Answer the question: what would make us lose? Address every finding; for ceiling findings propose changes of evidence, architecture or method. \
Reply with ONE JSON object only: the complete revised VictoryModel (schema below) plus \"changes\": [{{\"what\": \"...\", \"reason\": \"...\"}}] and \"lessons\": [\"one specific line each\"].\n{SCHEMA_HINT}"
    );
    let user = format!(
        "CURRENT MODEL:\n{}\n\nSCOREBOARD HISTORY:\n{}\n\nACTIONS:\n{}\n\nCODE FINDINGS:\n{}\n\nQUESTION: what would make us lose?",
        serde_json::to_string_pretty(model)?,
        serde_json::to_string(history)?,
        serde_json::to_string(actions)?,
        render_findings(&findings)
    );
    let journal = dir.join("journal.md");
    let (mut next, reply) = match ask_model(lane, &system, &user).await {
        Ok(x) => x,
        Err(e) => {
            append_journal(&journal, &format!("## {} critique FAILED\n\nFindings:\n{}\n\nError: {e}\n\n", now_rfc3339(), render_findings(&findings)))?;
            return Err(e);
        }
    };
    let lessons: Vec<String> = super::extract_json(&reply)
        .and_then(|j| serde_json::from_str::<serde_json::Value>(j).ok())
        .and_then(|v| v.get("lessons").cloned())
        .and_then(|l| serde_json::from_value::<Vec<String>>(l).ok())
        .unwrap_or_default();
    next.version = latest_version(dir).max(model.version) + 1;
    std::fs::create_dir_all(dir)?;
    save_versioned(dir, &next)?;
    let mut entry = format!("## {} critique: v{} -> v{}\n\nFindings:\n{}\n\nChanges:\n", now_rfc3339(), model.version, next.version, render_findings(&findings));
    if next.changes.is_empty() {
        entry.push_str("- (none)\n");
    }
    for c in &next.changes {
        entry.push_str(&format!("- {}: {}\n", c.what, c.reason));
    }
    if !lessons.is_empty() {
        entry.push_str("\nLessons:\n");
        for l in &lessons {
            entry.push_str(&format!("- {l}\n"));
        }
    }
    entry.push('\n');
    append_journal(&journal, &entry)?;
    if let (Some(sink), false) = (lessons_sink, lessons.is_empty()) {
        sink(&lessons);
    }
    Ok(CritiqueResult { model: next, findings, lessons })
}

fn append_journal(path: &Path, text: &str) -> Result<()> {
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(path)?;
    f.write_all(text.as_bytes())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::fake::FakeLane;
    use super::super::model::*;
    use super::*;

    fn metric(id: &str) -> Metric {
        Metric {
            id: id.into(),
            definition: String::new(),
            kind: MetricKind::Other,
            direction: Direction::Maximize,
            unit: String::new(),
            target: Some(1.0),
            ceiling: None,
            measure: "x".into(),
            timeout_secs: None,
            pair: None,
            weight: 1.0,
        }
    }
    fn e(m: &str, v: f64) -> Entry {
        Entry { ts: "t".into(), metric: m.into(), value: Some(v), commit: None, ok: true, error: None }
    }
    fn model() -> VictoryModel {
        let mut a = metric("acc");
        a.target = Some(1.0);
        a.ceiling = Some(Ceiling { value: 0.9, method: "estimate".into() });
        let mut r = metric("errs");
        r.kind = MetricKind::Risk;
        r.direction = Direction::Minimize;
        r.pair = Some("cov".into());
        let mut c = metric("cov");
        c.kind = MetricKind::Coverage;
        VictoryModel {
            version: 1,
            success: "win".into(),
            metrics: vec![a, r, c],
            requirements: vec![Requirement { quote: "must publish a paper".into(), source: "rules.md".into(), covers: String::new() }],
            ..Default::default()
        }
    }

    #[test]
    fn code_checks_flag_everything() {
        let hist = vec![e("acc", 0.88), e("errs", 5.0), e("errs", 1.0), e("cov", 0.9), e("cov", 0.4)];
        let acts = vec![ActionRecord { id: "a1".into(), metric: "acc".into(), predicted_delta: 0.10, measured_delta: Some(0.02) }];
        let f = checks(&model(), &hist, &acts);
        let has = |k: Kind| f.iter().any(|x| x.kind == k);
        assert!(has(Kind::PredictionError));
        assert!(has(Kind::CeilingRaise));
        assert!(has(Kind::Gaming));
        assert!(has(Kind::UncoveredRequirement));
    }

    #[test]
    fn unpaired_risk_metric_is_a_schema_problem_and_unmeasured_is_flagged() {
        let mut m = model();
        m.metrics[1].pair = None;
        assert!(m.problems().iter().any(|p| p.contains("no coverage pair")));
        assert!(checks(&m, &[], &[]).iter().any(|x| x.kind == Kind::Unmeasured));
    }

    #[tokio::test]
    async fn critique_writes_version_and_journal() {
        let d = tempfile::tempdir().unwrap();
        let mut revised = model();
        revised.requirements[0].covers = "paper".into();
        revised.metrics[0].ceiling = Some(Ceiling { value: 1.2, method: "new evidence".into() });
        revised.changes = vec![Change { what: "raise acc ceiling".into(), reason: "near ceiling (I5)".into() }];
        let mut v: serde_json::Value = serde_json::to_value(&revised).unwrap();
        v["lessons"] = serde_json::json!(["ceilings must be raised by changing evidence, not effort"]);
        let lane = FakeLane::new(&["oops", &v.to_string()]);
        let hist = vec![e("acc", 0.88)];
        let got = std::sync::Mutex::new(Vec::<String>::new());
        let sink = |l: &[String]| got.lock().unwrap().extend_from_slice(l);
        let r = critique(d.path(), &model(), &hist, &[], &lane, Some(&sink)).await.unwrap();
        assert_eq!(r.model.version, 2);
        assert!(d.path().join("model.v2.json").exists());
        let saved = VictoryModel::load(&d.path().join("model.v2.json")).unwrap();
        assert_eq!(saved.changes.len(), 1);
        let j = std::fs::read_to_string(d.path().join("journal.md")).unwrap();
        assert!(j.contains("v1 -> v2") && j.contains("near ceiling") && j.contains("Findings"));
        assert_eq!(got.lock().unwrap().len(), 1);
        assert!(lane.prompts.lock()[0].contains("what would make us lose"));
    }
}
