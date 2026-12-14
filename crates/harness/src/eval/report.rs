//! summary.md from results.jsonl (and run.json for the arm order).

use super::runner::{read_rows, Row, RunInfo};
use anyhow::Result;
use std::collections::BTreeMap;
use std::path::Path;

/// 95% Wilson score interval of `passes` out of `n`.
pub fn wilson(passes: u64, n: u64) -> (f64, f64) {
    if n == 0 {
        return (0.0, 1.0);
    }
    let z = 1.959963984540054_f64;
    let (n, p) = (n as f64, passes as f64 / n as f64);
    let d = 1.0 + z * z / n;
    let mid = p + z * z / (2.0 * n);
    let half = z * (p * (1.0 - p) / n + z * z / (4.0 * n * n)).sqrt();
    (((mid - half) / d).max(0.0), ((mid + half) / d).min(1.0))
}

/// Exact two-sided sign test on `wins` and `losses` (ties left out).
pub fn sign_test(wins: u64, losses: u64) -> f64 {
    let n = wins + losses;
    if n == 0 {
        return 1.0;
    }
    // ln(C(n, i) / 2^n), built up term by term.
    let mut ln = -(n as f64) * std::f64::consts::LN_2;
    let mut tail = ln.exp();
    for i in 1..=wins.min(losses) {
        ln += ((n - i + 1) as f64 / i as f64).ln();
        tail += ln.exp();
    }
    (2.0 * tail).min(1.0)
}

/// Nearest-rank percentile.
pub fn percentile(values: &[f64], p: f64) -> f64 {
    let mut v = values.to_vec();
    v.sort_by(f64::total_cmp);
    match v.len() {
        0 => 0.0,
        n => v[((p / 100.0 * n as f64).ceil() as usize).clamp(1, n) - 1],
    }
}

pub fn render(rows: &[Row], info: Option<&RunInfo>) -> String {
    let mut arms: Vec<String> = info.map(|i| i.arms.clone()).unwrap_or_default();
    for r in rows {
        if !arms.contains(&r.arm) {
            arms.push(r.arm.clone());
        }
    }
    let mut by: BTreeMap<&str, BTreeMap<(&str, u64), &Row>> = BTreeMap::new();
    for r in rows {
        by.entry(&r.arm).or_default().insert((&r.task, r.trial), r);
    }
    let mut s = String::from("# throng eval\n\n");
    if let Some(i) = info {
        let opt = |v: Option<u64>| v.map_or("unlimited".to_string(), |v| v.to_string());
        s.push_str(&format!("Suite {} {} (`{}`), run {}, throng {} at {}.\n", i.suite, i.suite_version, i.suite_hash, i.run_id, i.throng_version, i.commit));
        s.push_str(&format!(
            "Models: {}. Budget per task: {} calls, {} tokens, {} dollars. Seed {}. {} run(s) in flight (latency includes queueing at this concurrency).\n\n",
            i.models.join(", "),
            opt(i.budget_calls),
            opt(i.budget_tokens),
            i.budget_usd.map_or("unlimited".to_string(), |x| x.to_string()),
            i.seed,
            i.parallel
        ));
    }
    let base = arms.iter().find(|a| by.contains_key(a.as_str()));
    s.push_str("| arm | n | pass rate | 95% Wilson | win/loss vs first | sign p | tokens/task | $/task | $/solved | p50 s | p90 s | calls/task | refusals (rows/sessions) | output tokens/task | answered | false done |\n");
    s.push_str("|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|\n");
    for a in &arms {
        let Some(mine) = by.get(a.as_str()) else { continue };
        let n = mine.len() as u64;
        let passes = mine.values().filter(|r| r.metrics.pass == 1).count() as u64;
        let (lo, hi) = wilson(passes, n);
        let paired = match base {
            Some(b) if b != a => {
                let (mut w, mut l) = (0, 0);
                for (k, r) in mine {
                    if let Some(o) = by[b.as_str()].get(k) {
                        w += (r.metrics.pass > o.metrics.pass) as u64;
                        l += (r.metrics.pass < o.metrics.pass) as u64;
                    }
                }
                format!("{w}/{l} | {:.4}", sign_test(w, l))
            }
            _ => "- | -".into(),
        };
        let mean = |f: &dyn Fn(&Row) -> f64| mine.values().map(|r| f(r)).sum::<f64>() / n as f64;
        let cost: f64 = mine.values().map(|r| r.metrics.cost_usd).sum();
        let latency: Vec<f64> = mine.values().map(|r| r.metrics.latency_s).collect();
        let refusals = format!("{}/{}", mine.values().filter(|r| r.metrics.refused == 1).count(), mine.values().map(|r| r.metrics.refused_sessions).sum::<u64>());
        let answered = mine.values().filter(|r| r.metrics.answered == 1).count() as u64;
        let false_done = mine.values().filter(|r| r.metrics.answered == 1 && r.metrics.pass == 0).count() as u64;
        let false_done = if answered == 0 { "-".to_string() } else { format!("{false_done}/{answered} ({:.1}%)", 100.0 * false_done as f64 / answered as f64) };
        let solved = if passes == 0 { "-".to_string() } else { format!("{:.6}", cost / passes as f64) };
        s.push_str(&format!(
            "| {a} | {n} | {:.1}% | {:.1}-{:.1}% | {paired} | {:.0} | {:.6} | {solved} | {:.2} | {:.2} | {:.2} | {refusals} | {:.0} | {answered} | {false_done} |\n",
            100.0 * passes as f64 / n as f64,
            100.0 * lo,
            100.0 * hi,
            mean(&|r| (r.metrics.tokens_in + r.metrics.tokens_out) as f64),
            cost / n as f64,
            percentile(&latency, 50.0),
            percentile(&latency, 90.0),
            mean(&|r| r.metrics.calls as f64),
            mean(&|r| r.metrics.tokens_out as f64),
        ));
    }
    s.push_str(&matched(&arms, &by));
    s
}

/// Pass rate and spend of every pair of arms, over the runs both have.
fn matched(arms: &[String], by: &BTreeMap<&str, BTreeMap<(&str, u64), &Row>>) -> String {
    let present: Vec<&String> = arms.iter().filter(|a| by.contains_key(a.as_str())).collect();
    let mut s = String::new();
    for (i, a) in present.iter().enumerate() {
        for b in &present[i + 1..] {
            let (x, y) = (&by[a.as_str()], &by[b.as_str()]);
            let pairs: Vec<(&Row, &Row)> = x.iter().filter_map(|(k, r)| y.get(k).map(|o| (*r, *o))).collect();
            if pairs.is_empty() {
                continue;
            }
            let n = pairs.len() as f64;
            let mean = |f: &dyn Fn(&(&Row, &Row)) -> f64| pairs.iter().map(f).sum::<f64>() / n;
            let (pa, pb) = (100.0 * mean(&|p| p.0.metrics.pass as f64), 100.0 * mean(&|p| p.1.metrics.pass as f64));
            let (ca, cb) = (mean(&|p| p.0.metrics.cost_usd), mean(&|p| p.1.metrics.cost_usd));
            let flag = if ca > 1.1 * cb {
                format!("UNMATCHED: {a} spent more than 1.1x {b}")
            } else if cb > 1.1 * ca {
                format!("UNMATCHED: {b} spent more than 1.1x {a}")
            } else {
                "matched".to_string()
            };
            s.push_str(&format!("| `{a}` vs `{b}` | {} | {pa:.1}% / {pb:.1}% | {ca:.6} / {cb:.6} | {flag} |\n", pairs.len()));
        }
    }
    if s.is_empty() {
        return s;
    }
    format!("\n## Matched comparisons\n\nOver the runs both arms have; spend is matched when neither mean is above 1.1x the other.\n\n| arms | runs | pass rate | $/task | spend |\n|---|---|---|---|---|\n{s}")
}

struct Entry {
    label: String,
    rows: Vec<Row>,
}

impl Entry {
    fn trial0(&self) -> BTreeMap<&str, &Row> {
        self.rows.iter().filter(|r| r.trial == 0).map(|r| (r.task.as_str(), r)).collect()
    }
}

fn false_done_of(rows: &[&Row]) -> String {
    let answered = rows.iter().filter(|r| r.metrics.answered == 1).count();
    let fd = rows.iter().filter(|r| r.metrics.answered == 1 && r.metrics.pass == 0).count();
    if answered == 0 {
        "-".to_string()
    } else {
        format!("{fd}/{answered} ({:.1}%)", 100.0 * fd as f64 / answered as f64)
    }
}

fn per_pass(rows: &[&Row]) -> String {
    let passes = rows.iter().filter(|r| r.metrics.pass == 1).count();
    if passes == 0 {
        "-".to_string()
    } else {
        format!("{:.6}", rows.iter().map(|r| r.metrics.cost_usd).sum::<f64>() / passes as f64)
    }
}

fn mean_cost(rows: &[&Row]) -> f64 {
    if rows.is_empty() {
        0.0
    } else {
        rows.iter().map(|r| r.metrics.cost_usd).sum::<f64>() / rows.len() as f64
    }
}

/// Head-to-head table over several output folders, one entry per (folder, arm).
pub fn compare(outs: &[std::path::PathBuf]) -> Result<String> {
    let mut entries: Vec<Entry> = Vec::new();
    for out in outs {
        let rows = read_rows(out)?;
        let info: Option<RunInfo> = std::fs::read_to_string(out.join("run.json")).ok().and_then(|s| serde_json::from_str(&s).ok());
        let mut arms: Vec<String> = info.as_ref().map(|i| i.arms.clone()).unwrap_or_default();
        for r in &rows {
            if !arms.contains(&r.arm) {
                arms.push(r.arm.clone());
            }
        }
        for arm in arms {
            let mine: Vec<Row> = rows.iter().filter(|r| r.arm == arm).cloned().collect();
            if mine.is_empty() {
                continue;
            }
            let models: Vec<String> = match &info {
                Some(i) if !i.models.is_empty() => i.models.clone(),
                _ => {
                    let mut m: Vec<String> = Vec::new();
                    for r in &mine {
                        for x in &r.models {
                            if !m.contains(x) {
                                m.push(x.clone());
                            }
                        }
                    }
                    m
                }
            };
            entries.push(Entry { label: format!("{arm} [{}]", models.join(",")), rows: mine });
        }
    }
    let mut s = String::from("# throng eval compare\n\n");
    s.push_str("| entry | n | passes | pass rate | answered | false done | $/task | $ per pass | p50 s |\n|---|---|---|---|---|---|---|---|---|\n");
    for e in &entries {
        let all: Vec<&Row> = e.rows.iter().collect();
        let n = all.len();
        let passes = all.iter().filter(|r| r.metrics.pass == 1).count();
        let answered = all.iter().filter(|r| r.metrics.answered == 1).count();
        let lat: Vec<f64> = all.iter().map(|r| r.metrics.latency_s).collect();
        s.push_str(&format!(
            "| {} | {n} | {passes} | {:.1}% | {answered} | {} | {:.6} | {} | {:.2} |\n",
            e.label,
            100.0 * passes as f64 / n as f64,
            false_done_of(&all),
            mean_cost(&all),
            per_pass(&all),
            percentile(&lat, 50.0),
        ));
    }
    if let Some(first) = entries.first() {
        s.push_str(&format!("\n## Paired vs {}\n\n", first.label));
        s.push_str("| entry | tasks | pass first/other | wins/losses | sign p | false done first/other | $/task first/other | $ per pass first/other |\n|---|---|---|---|---|---|---|---|\n");
        let fm = first.trial0();
        for e in &entries[1..] {
            let em = e.trial0();
            let keys: Vec<&str> = fm.keys().filter(|k| em.contains_key(*k)).copied().collect();
            let a: Vec<&Row> = keys.iter().map(|k| fm[k]).collect();
            let b: Vec<&Row> = keys.iter().map(|k| em[k]).collect();
            let (mut w, mut l) = (0u64, 0u64);
            for (x, y) in a.iter().zip(&b) {
                w += (y.metrics.pass > x.metrics.pass) as u64;
                l += (y.metrics.pass < x.metrics.pass) as u64;
            }
            let pa = a.iter().filter(|r| r.metrics.pass == 1).count();
            let pb = b.iter().filter(|r| r.metrics.pass == 1).count();
            s.push_str(&format!(
                "| {} | {} | {pa}/{pb} | {w}/{l} | {:.4} | {} / {} | {:.6} / {:.6} | {} / {} |\n",
                e.label,
                keys.len(),
                sign_test(w, l),
                false_done_of(&a),
                false_done_of(&b),
                mean_cost(&a),
                mean_cost(&b),
                per_pass(&a),
                per_pass(&b),
            ));
        }
    }
    Ok(s)
}

/// Regenerate `<out>/summary.md`.
pub fn write(out: &Path) -> Result<String> {
    let rows = read_rows(out)?;
    let info: Option<RunInfo> = std::fs::read_to_string(out.join("run.json")).ok().and_then(|s| serde_json::from_str(&s).ok());
    let mut text = render(&rows, info.as_ref());
    let errors = std::fs::read_to_string(out.join("errors.jsonl")).map_or(0, |s| s.lines().count());
    if errors > 0 {
        text.push_str(&format!("\n{errors} failed run(s) are logged in errors.jsonl; they have no row unless a later run completed them.\n"));
    }
    std::fs::write(out.join("summary.md"), &text)?;
    Ok(text)
}
