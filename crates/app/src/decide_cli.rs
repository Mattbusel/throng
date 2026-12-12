//! `throng decide` and `throng gate`. See docs/decide.md.

use anyhow::{anyhow, Result};
use clap::{Args, Subcommand};
use std::path::PathBuf;
use throng_harness::decide::{self, evidence, gate, Candidate, Metric, MetricKind, Origin, Params, Record, Spec};

#[derive(Subcommand, Debug)]
pub enum DecideCmd {
    /// Write a new decision spec.
    Init {
        slug: String,
        #[arg(long)]
        objective: String,
        /// Expression over metric names; higher is better.
        #[arg(long, allow_hyphen_values = true)]
        utility: String,
        #[arg(long)]
        incumbent: String,
        /// name:bernoulli or name:continuous (repeatable).
        #[arg(long = "metric", required = true)]
        metrics: Vec<String>,
        /// Expression that must be <= 0 (repeatable).
        #[arg(long = "constraint", allow_hyphen_values = true)]
        constraints: Vec<String>,
        #[arg(long, default_value = ".")]
        root: PathBuf,
    },
    /// Register a candidate arm.
    Arm {
        slug: String,
        arm: String,
        /// llm, human or throng.
        #[arg(long)]
        origin: Origin,
        #[arg(long)]
        description: String,
        /// Action tag this arm authorizes when adopted (repeatable).
        #[arg(long = "tag")]
        tags: Vec<String>,
        #[arg(long, default_value = ".")]
        root: PathBuf,
    },
    /// Import a `throng eval` results file as measurements.
    Import {
        slug: String,
        #[arg(long)]
        results: PathBuf,
        #[arg(long, default_value = ".")]
        root: PathBuf,
    },
    /// Decide on the current evidence, write the record and print it.
    Run {
        slug: String,
        #[arg(long, default_value = ".")]
        root: PathBuf,
    },
    /// Recompute a record from its inputs and compare. Exit 3 if it differs.
    Replay {
        slug: String,
        id: String,
        #[arg(long, default_value = ".")]
        root: PathBuf,
    },
    /// One record, or the list of records.
    Show {
        slug: String,
        id: Option<String>,
        #[arg(long, default_value = ".")]
        root: PathBuf,
    },
}

#[derive(Args, Debug)]
pub struct GateArgs {
    #[arg(long)]
    slug: String,
    #[arg(long)]
    decision: String,
    #[arg(long)]
    tag: String,
    #[arg(long, default_value = ".")]
    root: PathBuf,
    /// Re-run the rescore command of this many sampled evidence rows.
    #[arg(long, default_value_t = 0)]
    rescore: usize,
    #[arg(long)]
    json: bool,
}

pub fn gate(a: GateArgs) -> Result<i32> {
    match gate::check_with(&a.root, &a.slug, &a.decision, &a.tag, a.rescore) {
        Ok(ok) => {
            if a.json {
                println!("{}", serde_json::json!({"ok": true, "gate": ok}));
            } else if a.rescore > 0 {
                println!("ok (rescored {}, {} without a rescore command)", ok.rescored, ok.rescore_skipped);
            } else {
                println!("ok");
            }
            Ok(0)
        }
        Err(e) => {
            if a.json {
                println!("{}", serde_json::json!({"ok": false, "check": e.check, "detail": e.detail}));
            } else {
                println!("{e}");
            }
            Ok(3)
        }
    }
}

/// The table `throng decide run` prints.
fn table(r: &Record) -> String {
    let f = |x: Option<f64>| x.map_or("-".into(), |v| format!("{v:.4}"));
    let w = r.result.per_arm.iter().map(|a| a.arm.len()).max().unwrap_or(0).max(3);
    let mut out = format!("{}  ({} evidence rows, {} hypotheses)\n", r.id, r.inputs.evidence_count, r.result.hypothesis_rows);
    out.push_str(&format!("{:<w$} {:>6} {:>12} {:>24} {:>8} {:>9} {:>11}\n", "arm", "n", "mean utility", "5-95%", "P(best)", "P(lift>0)", "P(feasible)"));
    for a in &r.result.per_arm {
        let range = format!("{} .. {}", f(a.q05), f(a.q95));
        out.push_str(&format!("{:<w$} {:>6} {:>12} {:>24} {:>8} {:>9} {:>11}\n", a.arm, a.n, f(a.mean_utility), range, f(a.p_best), f(a.p_lift), f(a.p_feasible)));
    }
    out.push_str(&format!("action: {} {}", r.result.action, r.result.arm));
    if !r.result.allocations.is_empty() {
        let a: Vec<String> = r.result.allocations.iter().map(|(a, n)| format!("{a}={n}")).collect();
        out.push_str(&format!("\nnext trials: {}", a.join(" ")));
    }
    if !r.result.rejected.is_empty() {
        out.push_str(&format!("\nrejected: {}", r.result.rejected.join(" ")));
    }
    out.push_str(&format!("\nauthorized tags: {}", r.result.authorized_tags.join(" ")));
    if !r.result.revokes.is_empty() {
        out.push_str(&format!("\nrevokes: {}", r.result.revokes.join(" ")));
    }
    out
}

fn metric(s: &str) -> Result<Metric> {
    let (name, kind) = s.split_once(':').ok_or_else(|| anyhow!("--metric is name:kind, got '{s}'"))?;
    let kind = match kind {
        "bernoulli" => MetricKind::Bernoulli,
        "continuous" => MetricKind::Continuous,
        k => return Err(anyhow!("metric kind must be bernoulli or continuous, got '{k}'")),
    };
    Ok(Metric { name: name.into(), kind })
}

pub fn run(cmd: DecideCmd) -> Result<i32> {
    match cmd {
        DecideCmd::Init { slug, objective, utility, incumbent, metrics, constraints, root } => {
            let metrics = metrics.iter().map(|m| metric(m)).collect::<Result<_>>()?;
            let spec = Spec { objective, utility, incumbent, metrics, constraints, params: Params::default() };
            println!("{}", decide::init(&root, &slug, &spec)?.display());
        }
        DecideCmd::Arm { slug, arm, origin, description, tags, root } => {
            let added_at = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
            decide::add_arm(&root, &slug, &Candidate { arm: arm.clone(), description, origin, tags, added_at })?;
            println!("added arm {arm}");
        }
        DecideCmd::Import { slug, results, root } => println!("imported {} rows", evidence::import(&root, &slug, &results)?),
        DecideCmd::Run { slug, root } => println!("{}", table(&decide::run(&root, &slug)?)),
        DecideCmd::Replay { slug, id, root } => match gate::replay(&root, &slug, &id) {
            Ok(r) => println!("{} replays: {} {}", r.id, r.result.action, r.result.arm),
            Err(e) => {
                println!("replay failed: {e:#}");
                return Ok(3);
            }
        },
        DecideCmd::Show { slug, id: Some(id), root } => println!("{}", serde_json::to_string_pretty(&decide::load_record(&root, &slug, &id)?)?),
        DecideCmd::Show { slug, id: None, root } => {
            for r in decide::records(&root, &slug)? {
                println!("{}  {} rows  {} {}", r.id, r.inputs.evidence_count, r.result.action, r.result.arm);
            }
        }
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Parser)]
    struct Cli {
        #[command(subcommand)]
        cmd: DecideCmd,
    }

    #[derive(Parser)]
    struct Gate {
        #[command(flatten)]
        args: GateArgs,
    }

    #[test]
    fn init_arm_run_replay_and_gate_from_the_command_line() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().to_str().unwrap();
        let go = |args: &[&str]| run(Cli::try_parse_from(["decide"].iter().chain(args).chain(&["--root", root])).unwrap().cmd).unwrap();
        assert_eq!(go(&["init", "s", "--objective", "o", "--utility", "pass - cost", "--incumbent", "a", "--metric", "pass:bernoulli", "--metric", "cost:continuous", "--constraint", "-1 + cost"]), 0);
        assert_eq!(go(&["arm", "s", "b", "--origin", "human", "--description", "d", "--tag", "x"]), 0);
        assert_eq!(go(&["run", "s"]), 0);
        let id = decide::records(t.path(), "s").unwrap()[0].id.clone();
        assert_eq!(go(&["replay", "s", &id]), 0);
        assert_eq!(go(&["show", "s", &id]), 0);
        let gated = |tag: &str| gate(Gate::try_parse_from(["gate", "--slug", "s", "--decision", &id, "--tag", tag, "--root", root, "--json"]).unwrap().args).unwrap();
        assert_eq!(gated("experiment:b"), 0);
        assert_eq!(gated("x"), 3);
    }
}
