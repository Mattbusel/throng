//! Headless CLI: run a real swarm without the UI, streaming a readable log.

use crate::core::Core;
use clap::Args;
use serde_json::json;
use std::path::PathBuf;
use std::time::Instant;
use throng_harness::events::{AgentState, SwarmEvent};

#[derive(Args, Debug)]
pub struct RunArgs {
    /// Repository folder to work on (never modified unless --apply).
    #[arg(long)]
    pub repo: PathBuf,
    /// What the swarm should achieve.
    #[arg(long)]
    pub goal: String,
    /// Number of agents (fan-out) or concurrent workers (map/pipeline/continuous).
    #[arg(long, default_value_t = 4)]
    pub agents: usize,
    /// ollama | openai | anthropic
    #[arg(long, default_value = "ollama")]
    pub provider: String,
    #[arg(long)]
    pub model: Option<String>,
    #[arg(long)]
    pub base_url: Option<String>,
    /// fanout | map | pipeline | continuous | improve | target | solve
    #[arg(long, default_value = "fanout")]
    pub pattern: String,
    /// Map pattern: one work item per file matching this glob.
    #[arg(long)]
    pub items: Option<String>,
    #[arg(long)]
    pub max_steps: Option<usize>,
    #[arg(long)]
    pub budget_tokens: Option<u64>,
    #[arg(long)]
    pub budget_usd: Option<f64>,
    /// Max concurrent model requests.
    #[arg(long)]
    pub concurrency: Option<usize>,
    /// Start throng's own tuned Ollama server with this many parallel slots.
    #[arg(long)]
    pub tuned_ollama: Option<usize>,
    #[arg(long)]
    pub num_ctx: Option<u32>,
    /// Write the verified result into the repo's working tree.
    #[arg(long)]
    pub apply: bool,
    #[arg(long)]
    pub allow_network: bool,
    /// Print every tool call.
    #[arg(long, short)]
    pub verbose: bool,
    /// Rounds for improve and target.
    #[arg(long)]
    pub rounds: Option<usize>,
    /// Paths agents may change (repeatable), e.g. --writable src/
    #[arg(long)]
    pub writable: Vec<String>,
    /// Target: commit each round's progress into the repo, with proof/ledger.jsonl.
    #[arg(long)]
    pub ledger: bool,
    /// Stop after this many minutes (target work in progress is still graded).
    #[arg(long)]
    pub minutes: Option<f64>,
    /// Target: minutes per round (agents are stopped and graded at the end).
    #[arg(long)]
    pub round_minutes: Option<f64>,
    /// Model for the planner role (default: --model).
    #[arg(long)]
    pub planner_model: Option<String>,
    /// Provider for the planner role (default: --provider).
    #[arg(long)]
    pub planner_provider: Option<String>,
    /// Model for the worker role (default: --model).
    #[arg(long)]
    pub worker_model: Option<String>,
    /// Provider for the worker role (default: --provider).
    #[arg(long)]
    pub worker_provider: Option<String>,
    /// Model for the reviewer role (default: --model).
    #[arg(long)]
    pub reviewer_model: Option<String>,
    /// Provider for the reviewer role (default: --provider).
    #[arg(long)]
    pub reviewer_provider: Option<String>,
    /// Model for the reflector role (default: --model).
    #[arg(long)]
    pub reflector_model: Option<String>,
    /// Provider for the reflector role (default: --provider).
    #[arg(long)]
    pub reflector_provider: Option<String>,
    /// Send requests through the Anthropic Message Batches / OpenAI Batch API
    /// (50% price, slower) when the provider has one.
    #[arg(long)]
    pub batch: bool,
    /// Cost ladder candidate as provider/model (repeatable). Workers start on
    /// the cheapest with a verified success for this repo and task kind and
    /// move up a rung per failed verification. Default: [models] pool in the repo config.
    #[arg(long)]
    pub ladder: Vec<String>,
    /// Fan-out and solve: "adaptive" (default) starts one worker and adds waves
    /// only when verification fails; "all-at-once" starts every worker together.
    #[arg(long)]
    pub escalation: Option<String>,
    /// Verification gate: comma-separated profiles that must all pass
    /// (default test,secrets; also clippy, semgrep, gitleaks, cargo-deny, npm-audit).
    #[arg(long)]
    pub gate: Option<String>,
}

fn stamp(t0: Instant) -> String {
    let s = t0.elapsed().as_secs_f64();
    format!("{:>2}:{:05.2}", (s / 60.0) as u64, s % 60.0)
}

pub async fn run(a: RunArgs, data_dir: Option<PathBuf>) -> anyhow::Result<i32> {
    let core = Core::new(data_dir);
    let t0 = Instant::now();
    let args = json!({
        "repo": a.repo, "goal": a.goal, "agents": a.agents, "provider": a.provider, "model": a.model,
        "base_url": a.base_url, "pattern": a.pattern, "items": a.items, "max_steps": a.max_steps,
        "budget_tokens": a.budget_tokens, "budget_usd": a.budget_usd, "concurrency": a.concurrency,
        "tuned_ollama": a.tuned_ollama, "num_ctx": a.num_ctx, "apply": a.apply, "allow_network": a.allow_network,
        "rounds": a.rounds, "writable": a.writable, "ledger": a.ledger, "minutes": a.minutes, "round_minutes": a.round_minutes,
        "planner_model": a.planner_model, "planner_provider": a.planner_provider,
        "worker_model": a.worker_model, "worker_provider": a.worker_provider,
        "reviewer_model": a.reviewer_model, "reviewer_provider": a.reviewer_provider,
        "reflector_model": a.reflector_model, "reflector_provider": a.reflector_provider,
        "batch": a.batch, "ladder": a.ladder, "escalation": a.escalation, "gate": a.gate,
    });
    let id = core.start(args).await?;
    let swarm = core.swarm(Some(&id)).expect("swarm");
    let mut rx = swarm.subscribe();
    println!("throng {}  swarm {}  {} agent(s)  pattern {}  {} / {}", crate::core::VERSION, id, a.agents, a.pattern, swarm.spec.provider.kind, swarm.spec.provider.model);
    println!("repo {}", a.repo.display());
    println!("goal {}", a.goal);
    let sw2 = swarm.clone();
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            eprintln!("stopping swarm (ctrl-c)");
            sw2.stop();
        }
    });
    loop {
        let e = match rx.recv().await {
            Ok(e) => e,
            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
            Err(_) => break,
        };
        let t = stamp(t0);
        match &e {
            SwarmEvent::AgentSpawned { agent, role, task, .. } => println!("{t}  {agent:<10} spawned ({role}): {}", task.chars().take(100).collect::<String>()),
            SwarmEvent::ToolCall { agent, name, args, .. } if a.verbose || name == "check" || name == "finish" => println!("{t}  {agent:<10} {name} {}", args.chars().take(120).collect::<String>()),
            SwarmEvent::ToolResult { agent, name, ok, preview, .. } if a.verbose || name == "edit_file" || name == "write_file" => {
                println!("{t}  {agent:<10} {name} -> {} {}", if *ok { "ok" } else { "err" }, preview.lines().next().unwrap_or("").chars().take(120).collect::<String>())
            }
            SwarmEvent::Check { agent, check } => println!("{t}  {agent:<10} check: {}", check.summary),
            SwarmEvent::Guard { event } if event.blocked => println!("{t}  {:<10} GUARD blocked [{}] {}", event.agent, event.rule, event.detail.chars().take(120).collect::<String>()),
            SwarmEvent::AgentDone { agent, state, summary, files_changed, added, removed, steps, tokens } => println!(
                "{t}  {agent:<10} {} after {steps} steps, {tokens} tokens, {files_changed} file(s) +{added} -{removed}: {}",
                match state {
                    AgentState::Verified => "VERIFIED",
                    AgentState::Failed => "FAILED",
                    AgentState::Stopped => "stopped",
                    _ => "done",
                },
                summary.chars().take(160).collect::<String>()
            ),
            SwarmEvent::Merge { agents, detail, .. } => println!("{t}  merge: {} merged. {}", agents.len(), detail.chars().take(200).collect::<String>()),
            SwarmEvent::Log { text, .. } => println!("{t}  {text}"),
            SwarmEvent::SwarmDone { .. } => break,
            _ => {}
        }
    }
    // Wait for the result record.
    let mut result = None;
    for _ in 0..100 {
        if let Some(r) = core.result(&id) {
            result = Some(r);
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let Some(r) = result else {
        eprintln!("swarm ended without a result record");
        return Ok(1);
    };
    println!();
    println!("status     {}", r.status);
    if let Some(w) = &r.winner {
        println!("winner     {w}");
    }
    if let Some(v) = &r.verified {
        println!("verified   {}", v.summary);
    }
    if let Some(b) = &r.branch {
        println!("branch     {b}  (local only; review with: git diff HEAD..{b})");
    }
    if let Some(p) = &r.patch {
        println!("patch      {p}");
    }
    println!("tokens     {}  cost ${:.4}", r.tokens, r.cost_usd);
    println!("wall       {:.1} s", r.wall_ms as f64 / 1000.0);
    println!("run log    {}", r.run_dir);
    println!("summary    {}", r.summary.lines().next().unwrap_or(""));
    Ok(if r.status == "verified" { 0 } else { 2 })
}

pub async fn check(repo: PathBuf, profile: Option<String>, data_dir: Option<PathBuf>) -> anyhow::Result<i32> {
    let core = Core::new(data_dir);
    let r = core.engine_check(&repo, profile.as_deref(), "cli").await?;
    for u in &r.units {
        println!("{:<32} {:<5} exit {:>3}  {:>5} passed {:>3} failed  {}", u.unit, if u.ok { "ok" } else { "FAIL" }, u.exit_code, u.passed, u.failed, if u.cached { "(cached)" } else { "" });
    }
    println!("{}", r.summary);
    Ok(if r.ok { 0 } else { 2 })
}

/// `throng stats`: how the cost of verified changes on this repo trends.
pub fn stats(repo: PathBuf, json_out: bool, data_dir: Option<PathBuf>) -> anyhow::Result<i32> {
    let dir = data_dir.unwrap_or_else(throng_engine::default_data_dir);
    let k = throng_harness::knowledge::Knowledge::open(&dir, &repo);
    let view = k.cost_curve_view();
    if json_out {
        println!("{}", serde_json::to_string_pretty(&view)?);
        return Ok(0);
    }
    let c = k.cost_curve();
    println!("repo {}", repo.display());
    println!("verified changes  {}   total ${:.4}  {} tokens", c.verified, c.total_usd, c.total_tokens);
    if c.verified == 0 {
        println!("no verified changes recorded yet");
        return Ok(0);
    }
    let n = c.verified.min(10);
    println!("first {n:<2} median   ${:.4}", c.first_median_usd);
    println!("last  {n:<2} median   ${:.4}", c.last_median_usd);
    match c.ratio {
        Some(r) if c.verified >= 2 => println!("ratio last/first  {r:.2}  ({})", if r < 1.0 { format!("{:.0}% cheaper", (1.0 - r) * 100.0) } else { format!("{:.0}% costlier", (r - 1.0) * 100.0) }),
        _ => println!("ratio last/first  n/a (needs verified changes with a cost)"),
    }
    if let Some(models) = view["models"].as_object() {
        for (kind, ms) in models {
            for (m, st) in ms.as_object().into_iter().flatten() {
                println!("  {kind:<9} {m:<40} {} attempts {} verified  {} tokens  ${:.4}", st["attempts"], st["verified"], st["tokens"], st["cost_usd"].as_f64().unwrap_or(0.0));
            }
        }
    }
    Ok(0)
}

/// `throng grade`: score, failure groups, and progress against a baseline.
pub async fn grade(repo: PathBuf, baseline: Option<PathBuf>, save: Option<PathBuf>, groups: usize, json_out: bool, agent: String, data_dir: Option<PathBuf>) -> anyhow::Result<i32> {
    use throng_harness::agent::Grade;
    use throng_harness::swarm::target::{cluster_failures, failure_blocks};
    let core = Core::new(data_dir);
    let r = core.engine_check_full(&repo, None, &agent).await?;
    let g = Grade::of(&r);
    let total = g.passed + g.failing.len() as u64;
    let out: String = r.units.iter().map(|u| u.output.as_str()).collect::<Vec<_>>().join("\n");
    let blocks: std::collections::BTreeMap<String, String> = failure_blocks(&out).into_iter().filter(|(t, _)| g.failing.contains(t)).collect();
    let clusters = cluster_failures(&blocks);
    let progress = match &baseline {
        Some(p) => {
            let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(p)?)?;
            let base = Grade {
                passed: v["passed"].as_u64().unwrap_or(0),
                failing: v["failing"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default(),
                ran: true,
            };
            Some(base.improved_by(&g))
        }
        None => None,
    };
    if let Some(p) = &save {
        let v = serde_json::json!({"passed": g.passed, "total": total, "ran": g.ran, "failing": g.failing});
        std::fs::write(p, serde_json::to_string(&v)?)?;
    }
    if json_out {
        let v = serde_json::json!({
            "passed": g.passed, "failed": g.failing.len(), "total": total, "ran": g.ran,
            "progress": progress.as_ref().map(|(ok, d)| serde_json::json!({"ok": ok, "detail": d})),
            "groups": clusters.iter().take(groups).map(|c| serde_json::json!({"key": c.key, "count": c.tests.len(), "tests": c.tests.iter().take(40).collect::<Vec<_>>(), "examples": c.examples.iter().take(3).map(|(t, b)| serde_json::json!({"test": t, "failure": b})).collect::<Vec<_>>()})).collect::<Vec<_>>(),
        });
        println!("{}", serde_json::to_string_pretty(&v)?);
    } else {
        println!("SCORE: {} of {total} tests pass ({} fail){}", g.passed, g.failing.len(), if g.ran { "" } else { " - the test suite did not build or run" });
        if !g.ran {
            println!("{}", r.summary);
            for u in r.units.iter().filter(|u| !u.ok) {
                println!("--- {}\n{}", u.unit, u.output.chars().rev().take(3000).collect::<String>().chars().rev().collect::<String>());
            }
        }
        if let Some((ok, d)) = &progress {
            println!("PROGRESS: {} ({d})", if *ok { "yes" } else { "no" });
        }
        for c in clusters.iter().take(groups) {
            println!("\n[{} tests] {}", c.tests.len(), c.key);
            if let Some((t, b)) = c.examples.first() {
                println!("  e.g. {t}:\n    {}", b.chars().take(700).collect::<String>().replace('\n', "\n    "));
            }
        }
    }
    Ok(match progress {
        Some((false, _)) => 3,
        _ => 0,
    })
}

/// `throng forge <request.json>`: build a tool and wait for it.
pub async fn forge(request: PathBuf, data_dir: Option<PathBuf>) -> anyhow::Result<i32> {
    let r: crate::forge::ForgeRequest = serde_json::from_str(&std::fs::read_to_string(&request)?)?;
    let core = std::sync::Arc::new(Core::new(data_dir));
    let (id, dir) = crate::forge::start(&core, &r).await?;
    println!("forging {} in {} (swarm {id}, {} agent(s), {}/{})", r.name, dir.display(), r.agents, r.provider, r.model.as_deref().unwrap_or("default"));
    match crate::forge::finish(&core, &r, &id, &dir).await {
        Ok(t) => {
            println!("ready: {} ({} of {} acceptance tests)\nusage: {}", t.bin.unwrap_or_default(), t.tests_passed, t.tests_total, t.usage);
            Ok(0)
        }
        Err(e) => {
            println!("not built: {e}");
            Ok(2)
        }
    }
}

/// `throng export-traces`: verified work as training data.
pub fn export_traces(out: PathBuf, repo: Option<PathBuf>, since: Option<String>, only_verified: bool, format: String, data_dir: Option<PathBuf>) -> anyhow::Result<i32> {
    use throng_harness::traces;
    let format = traces::Format::parse(&format).ok_or_else(|| anyhow::anyhow!("--format must be chat or sft"))?;
    let since_ms = match since {
        Some(s) => Some(traces::parse_since(&s).ok_or_else(|| anyhow::anyhow!("--since: expected YYYY-MM-DD or YYYY-MM-DDTHH:MM:SS, got {s}"))?),
        None => None,
    };
    let data_dir = data_dir.unwrap_or_else(throng_engine::default_data_dir);
    let st = traces::export(&traces::Options { data_dir, repo, since_ms, only_verified, format }, &out)?;
    eprintln!(
        "throng: wrote {} record(s) to {} ({} verified; {} run folders, {} sessions; {} dropped for private keys)",
        st.written,
        out.display(),
        st.verified,
        st.runs,
        st.sessions,
        st.dropped_private_key
    );
    Ok(0)
}
