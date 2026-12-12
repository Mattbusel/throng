//! One arm at several sizes k, each in `<out>/k<k>/` with the same tasks and
//! seed; `sweep.json` and `sweep.md` give the pass rate against the spend,
//! next to the published single-model points of the suite's baselines.json.

use super::report::wilson;
use super::runner::{self, read_rows, RunConfig, RunInfo};
use super::suite::{Split, Suite};
use super::{arms, heldout, ModelRef};
use crate::llm::sched::LlmScheduler;
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

#[derive(Clone, Debug)]
pub struct SweepConfig {
    /// Everything the runs share. `arms` is ignored; `out` is the sweep folder.
    pub base: RunConfig,
    /// An arm with `{k}` in it, e.g. `sc-agent:{k}`.
    pub arm_template: String,
    pub ks: Vec<u64>,
    /// The run at size k gets k times this as its dollar budget per task.
    pub budget_usd_per_session: Option<f64>,
}

/// One size of the sweep, over the rows its folder holds for the arm.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Point {
    pub k: u64,
    pub arm: String,
    /// Budgets per task and trial.
    pub budget_usd: Option<f64>,
    pub budget_calls: Option<u64>,
    pub budget_tokens: Option<u64>,
    pub n: u64,
    /// Runs without a row (failed); they are not in the figures.
    pub missing: u64,
    pub passes: u64,
    pub pass_rate: Option<f64>,
    pub wilson: (f64, f64),
    pub cost_usd_per_task: Option<f64>,
    pub tokens_per_task: Option<f64>,
    /// Mean wall time of the arm on a task, waiting for a slot included.
    pub wall_s_per_task: Option<f64>,
}

/// A single model's published result on the suite.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Published {
    pub model: String,
    pub score: f64,
    pub runs: Option<f64>,
    pub cost_usd_per_run: Option<f64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Sweep {
    pub suite: String,
    pub suite_hash: String,
    pub split: Split,
    pub arm_template: String,
    pub models: Vec<String>,
    pub trials: u64,
    pub seed: u64,
    pub points: Vec<Point>,
    pub published: Vec<Published>,
}

#[derive(Clone, Debug)]
pub struct SweepReport {
    pub sweep: Sweep,
    /// Failed runs of all sizes.
    pub errors: Vec<String>,
}

/// The models of `<suite>/baselines.json`, best first; none without the file.
fn published(suite: &Path) -> Result<Vec<Published>> {
    #[derive(Deserialize)]
    struct File {
        models: BTreeMap<String, Entry>,
    }
    #[derive(Deserialize)]
    struct Entry {
        score: f64,
        runs: Option<f64>,
        cost_usd: Option<f64>,
    }
    let path = suite.join("baselines.json");
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => return Err(e).with_context(|| path.display().to_string()),
    };
    let file: File = serde_json::from_str(&text).with_context(|| path.display().to_string())?;
    let mut out: Vec<Published> = file
        .models
        .into_iter()
        .map(|(model, e)| {
            let cost_usd_per_run = e.cost_usd.zip(e.runs).filter(|(_, runs)| *runs > 0.0).map(|(c, runs)| c / runs);
            Published { model, score: e.score, runs: e.runs, cost_usd_per_run }
        })
        .collect();
    out.sort_by(|a, b| b.score.total_cmp(&a.score));
    Ok(out)
}

pub async fn sweep(cfg: SweepConfig, sched: Arc<LlmScheduler>, models: Vec<ModelRef>) -> Result<SweepReport> {
    let suite = Suite::load(&cfg.base.suite)?;
    if !cfg.arm_template.contains("{k}") {
        bail!("the arm template '{}' has no {{k}}", cfg.arm_template);
    }
    if cfg.ks.is_empty() || cfg.ks.contains(&0) {
        bail!("pass sizes of at least 1, as in --k 1,2,4");
    }
    if cfg.budget_usd_per_session.is_some() && cfg.base.budget_usd.is_some() {
        bail!("give a dollar budget per task or per session, not both");
    }
    if cfg.budget_usd_per_session.is_some_and(|x| !x.is_finite() || x < 0.0) {
        bail!("the dollar budget must be a number of at least 0");
    }
    // Every size is checked before any of them spends.
    let mut sizes: Vec<(u64, String)> = Vec::new();
    for &k in &cfg.ks {
        if !sizes.iter().any(|s| s.0 == k) {
            sizes.push((k, arms::arm(&cfg.arm_template.replace("{k}", &k.to_string()))?.name()));
        }
    }
    for (_, arm) in &sizes {
        heldout::authorize(&suite, &cfg.base.root, cfg.base.decision.as_deref(), cfg.base.decide_slug.as_deref(), std::slice::from_ref(arm))?;
    }
    let published = published(&suite.dir)?;

    let out = std::path::absolute(&cfg.base.out)?;
    let chosen = suite.tasks.iter().filter(|t| cfg.base.tasks.is_empty() || cfg.base.tasks.contains(&t.id)).count();
    let expected = chosen.min(cfg.base.limit.unwrap_or(usize::MAX)) as u64;
    let mut points = Vec::new();
    let mut errors = Vec::new();
    for (k, arm) in sizes {
        let mut run = cfg.base.clone();
        run.arms = vec![arm.clone()];
        run.out = out.join(format!("k{k}"));
        if let Some(x) = cfg.budget_usd_per_session {
            run.budget_usd = Some(x * k as f64);
        }
        let report = runner::run(run.clone(), sched.clone(), models.clone()).await.with_context(|| format!("k = {k}"))?;
        errors.extend(report.errors);
        let info: RunInfo = serde_json::from_str(&std::fs::read_to_string(run.out.join("run.json"))?).context("run.json")?;
        let rows: Vec<_> = read_rows(&run.out)?.into_iter().filter(|r| r.arm == arm).collect();
        let n = rows.len() as u64;
        let passes = rows.iter().filter(|r| r.metrics.pass == 1).count() as u64;
        let mean = |f: &dyn Fn(&runner::Metrics) -> f64| (n > 0).then(|| rows.iter().map(|r| f(&r.metrics)).sum::<f64>() / n as f64);
        points.push(Point {
            k,
            budget_usd: run.budget_usd,
            budget_calls: run.budget_calls,
            budget_tokens: run.budget_tokens,
            n,
            missing: (expected * info.trials).saturating_sub(n),
            passes,
            pass_rate: mean(&|m| m.pass as f64),
            wilson: wilson(passes, n),
            cost_usd_per_task: mean(&|m| m.cost_usd),
            tokens_per_task: mean(&|m| (m.tokens_in + m.tokens_out) as f64),
            wall_s_per_task: mean(&|m| m.latency_s),
            arm,
        });
    }
    let sweep = Sweep {
        suite: suite.meta.name.clone(),
        suite_hash: suite.hash.clone(),
        split: suite.meta.split,
        arm_template: cfg.arm_template.clone(),
        models: models.iter().map(|m| m.label.clone()).collect(),
        trials: cfg.base.trials.max(1),
        seed: cfg.base.seed,
        points,
        published,
    };
    std::fs::write(out.join("sweep.json"), serde_json::to_string_pretty(&sweep)?)?;
    std::fs::write(out.join("sweep.md"), render(&sweep))?;
    Ok(SweepReport { sweep, errors })
}

pub fn render(s: &Sweep) -> String {
    let num = |v: Option<f64>, digits: usize| v.map_or("-".to_string(), |v| format!("{v:.digits$}"));
    let mut t = format!(
        "# throng eval sweep\n\nSuite {} (`{}`), arm `{}`, models {}, {} trial(s), seed {}.\n\n",
        s.suite,
        s.suite_hash,
        s.arm_template,
        s.models.join(", "),
        s.trials,
        s.seed
    );
    t.push_str("| arm | k | budget $/task | n | missing | pass rate | 95% Wilson | $/task or $/run | tokens/task | wall s/task |\n|---|---|---|---|---|---|---|---|---|---|\n");
    for p in &s.points {
        let interval = if p.n == 0 { "-".to_string() } else { format!("{:.1}-{:.1}%", 100.0 * p.wilson.0, 100.0 * p.wilson.1) };
        t.push_str(&format!(
            "| {} | {} | {} | {} | {} | {}% | {interval} | {} | {} | {} |\n",
            p.arm,
            p.k,
            p.budget_usd.map_or("unlimited".to_string(), |x| x.to_string()),
            p.n,
            p.missing,
            num(p.pass_rate.map(|r| 100.0 * r), 1),
            num(p.cost_usd_per_task, 6),
            num(p.tokens_per_task, 0),
            num(p.wall_s_per_task, 2),
        ));
    }
    for p in &s.published {
        t.push_str(&format!("| {} (published) | - | - | {} | - | {:.1}% | - | {} | - | - |\n", p.model.replace('|', "/"), num(p.runs, 0), 100.0 * p.score, num(p.cost_usd_per_run, 6)));
    }
    if !s.published.is_empty() {
        t.push_str("\nPublished rows are single models as reported in the suite's baselines.json: n counts their runs and $ is per run. They were not run here and cover the whole published problem set.\n");
    }
    t
}
