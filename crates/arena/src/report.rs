//! Reports: the per-generation table and the scenario list, as text or JSON.

use crate::archive::Archive;
use crate::generation::read_metrics;
use crate::scoring::GenMetrics;
use serde_json::{json, Value};
use std::path::Path;

fn opt_ms(v: Option<u64>) -> String {
    v.map(|m| format!("{:.1}s", m as f64 / 1000.0)).unwrap_or_else(|| "-".into())
}

fn opt_f(v: Option<f64>) -> String {
    v.map(|x| format!("{x:.2}")).unwrap_or_else(|| "-".into())
}

/// The metrics table, one row per generation.
pub fn table(ms: &[GenMetrics]) -> String {
    let mut s = String::from("| gen | build | scenarios | new breaks | archive | resilience | after | recovery | containment | false-done | bench wall/verified | tokens | cost | accepted | breaks by invariant 1-8 |\n|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|\n");
    for m in ms {
        if let Some(a) = &m.aborted {
            s.push_str(&format!("| {} | - | aborted: {} |||||||||||||\n", m.generation, a.chars().take(120).collect::<String>()));
            continue;
        }
        s.push_str(&format!(
            "| {} | {} | {} | {} | {} | {:.2} | {:.2} | {} | {} | {} | {} | {} | ${:.4} | {}/{} | {} |\n",
            m.generation,
            m.build,
            m.scenarios_run,
            m.red_score,
            m.archive_size,
            m.resilience,
            m.resilience_after,
            opt_ms(m.recovery_ms),
            opt_f(m.containment),
            opt_f(m.false_done_rate),
            m.perf.wall_per_verified().map(|w| format!("{:.1}s ({}/{})", w / 1000.0, m.perf.verified, m.perf.runs)).unwrap_or_else(|| format!("- (0/{})", m.perf.runs)),
            m.tokens,
            m.cost_usd,
            m.accepted,
            m.candidates,
            m.breaks.iter().map(|b| b.to_string()).collect::<Vec<_>>().join(" "),
        ));
    }
    s
}

pub fn report_text(arena_dir: &Path) -> String {
    let ms = read_metrics(arena_dir);
    if ms.is_empty() {
        return format!("no generations yet in {}\n", arena_dir.display());
    }
    let mut s = table(&ms);
    for m in &ms {
        for n in &m.notes {
            s.push_str(&format!("gen {}: {n}\n", m.generation));
        }
    }
    s
}

pub fn report_json(arena_dir: &Path) -> Value {
    json!({ "generations": read_metrics(arena_dir) })
}

/// Archived scenarios with their latest judgement.
pub fn scenarios(arena_dir: &Path, failing_only: bool) -> Vec<Value> {
    let Ok(a) = Archive::open(&arena_dir.join("archive")) else { return vec![] };
    let latest = a.latest();
    a.list()
        .into_iter()
        .filter_map(|e| {
            let j = latest.get(&e.id);
            let passing = j.map(|j| j.passed).unwrap_or(false);
            if failing_only && passing {
                return None;
            }
            Some(json!({
                "id": e.id,
                "seed": e.scenario.seed,
                "label": e.scenario.label(),
                "found_generation": e.found_generation,
                "broke": e.broke,
                "undelivered": e.undelivered,
                "latest": j.map(|j| json!({ "generation": j.generation, "build": j.build, "passed": j.passed, "broke": j.broke })),
            }))
        })
        .collect()
}

pub fn scenarios_text(arena_dir: &Path, failing_only: bool) -> String {
    let v = scenarios(arena_dir, failing_only);
    if v.is_empty() {
        return "no archived scenarios\n".into();
    }
    let mut s = String::from("| id | found | broke | now | scenario |\n|---|---|---|---|---|\n");
    for e in v {
        let now = match e["latest"].as_object() {
            Some(l) if l["passed"].as_bool() == Some(true) => format!("held (gen {})", l["generation"]),
            Some(l) => format!("breaks {} (gen {})", l["broke"], l["generation"]),
            None => "-".into(),
        };
        s.push_str(&format!("| {} | gen {} | {} | {} | {} |\n", e["id"].as_str().unwrap_or(""), e["found_generation"], e["broke"], now, e["label"].as_str().unwrap_or("")));
    }
    s
}
