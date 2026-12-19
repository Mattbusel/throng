//! Headless CLI: run a real swarm without the UI, streaming a readable log.

use crate::core::Core;
use clap::Args;
use serde_json::json;
use std::path::{Path, PathBuf};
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
    /// auto (default: the way a bare `throng` picks: an API key, then your
    /// Claude plan through Claude Code, then Ollama, then your ChatGPT plan
    /// through Codex) | claude-code | codex | anthropic | openai | gemini |
    /// ollama | a preset such as openrouter
    #[arg(long, default_value = "auto")]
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
    /// Model for the explorer that writes the shared localization brief
    /// (default: the cheapest ladder model, haiku for claude-code).
    #[arg(long)]
    pub explorer_model: Option<String>,
    /// Do not run the explorer; workers explore on their own.
    #[arg(long)]
    pub no_brief: bool,
}

fn stamp(t0: Instant) -> String {
    let s = t0.elapsed().as_secs_f64();
    format!("{:>2}:{:05.2}", (s / 60.0) as u64, s % 60.0)
}

/// `throng run`'s provider: as given, or for `auto` the one a bare `throng`
/// would pick. `local` is only probed for `auto`.
pub fn run_provider(requested: &str, env: &dyn Fn(&str) -> Option<String>, local: impl FnOnce() -> throng_harness::session::config::LocalProviders) -> String {
    let r = requested.trim();
    if !r.is_empty() && !r.eq_ignore_ascii_case("auto") {
        return r.to_ascii_lowercase();
    }
    throng_harness::session::config::resolve_provider("auto", env, local())
}

pub async fn run(mut a: RunArgs, data_dir: Option<PathBuf>) -> anyhow::Result<i32> {
    let auto = a.provider.trim().is_empty() || a.provider.trim().eq_ignore_ascii_case("auto");
    a.provider = run_provider(&a.provider, &|k| std::env::var(k).ok(), throng_harness::session::config::LocalProviders::probe);
    if auto {
        throng_harness::session::config::note_auto_pick(&a.provider);
    }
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
        "batch": a.batch, "ladder": a.ladder, "escalation": a.escalation, "gate": a.gate, "explorer_model": a.explorer_model, "no_brief": a.no_brief,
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
    println!("{}", done_line(r.done_claims, r.false_done_caught));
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

/// Exit code of `throng check` when the repository has no check to run.
pub const CHECK_EXIT_NO_CHECK: i32 = 3;

pub async fn check(repo: PathBuf, profile: Option<String>, json_out: bool, data_dir: Option<PathBuf>) -> anyhow::Result<i32> {
    let core = Core::new(data_dir);
    let (r, origin) = match core.engine_check_sourced(&repo, profile.as_deref(), "cli").await {
        Ok(x) => x,
        Err(e) => match e.downcast_ref::<crate::core::NoCheck>() {
            Some(nc) => {
                // Nothing ran: say why, never a bare "not verified". Stop hooks
                // read "unknown check profile" on stderr as "no checks here".
                if json_out {
                    println!("{}", json!({"ok": false, "outcome": "unchecked", "ran": false, "note": nc.0, "summary": nc.0, "units": []}));
                }
                eprintln!("throng: {} (unknown check profile 'test')", nc.0);
                return Ok(CHECK_EXIT_NO_CHECK);
            }
            None => return Err(e),
        },
    };
    if json_out {
        // The check brief, plus where the check came from and, when its runner
        // could not start, the missing tool.
        let mut v = serde_json::to_value(&r)?;
        v["source"] = json!(origin.source);
        v["command"] = json!(origin.command);
        if let Some(t) = &origin.unavailable {
            v["unavailable"] = json!(t);
        }
        println!("{v}");
        return Ok(if r.ok { 0 } else { 2 });
    }
    for u in &r.units {
        println!("{:<32} {:<5} exit {:>3}  {:>5} passed {:>3} failed  {}", u.unit, if u.ok { "ok" } else { "FAIL" }, u.exit_code, u.passed, u.failed, if u.cached { "(cached)" } else { "" });
    }
    println!("{}", r.summary);
    if let Some(t) = &origin.unavailable {
        println!("the check `{}` could not run: {t} is not installed. {}", origin.command, throng_harness::session::verdict::CONFIGURE_HINT);
    }
    Ok(if r.ok { 0 } else { 2 })
}

fn open_vault(repo: &std::path::Path, data_dir: &Option<PathBuf>) -> Option<(std::sync::Arc<throng_harness::vault::Vault>, PathBuf)> {
    let dir = data_dir.clone().unwrap_or_else(throng_engine::default_data_dir);
    let settings = throng_harness::vault::VaultSettings::for_repo(repo)?;
    Some((throng_harness::vault::Vault::open(settings, &dir), dir))
}

const NO_VAULT: &str = "no vault configured: run throng vault set <folder>, set [vault] paths = [\"C:/path/to/vault\"] in your user config, or THRONG_VAULT";

/// `throng knowledge`: lessons and vault notes with their measured effect.
pub fn knowledge(repo: PathBuf, json_out: bool, data_dir: Option<PathBuf>) -> anyhow::Result<i32> {
    let dir = data_dir.unwrap_or_else(throng_engine::default_data_dir);
    let k = throng_harness::knowledge::Knowledge::open(&dir, &repo);
    let view = k.view();
    if json_out {
        println!("{}", serde_json::to_string_pretty(&view)?);
        return Ok(0);
    }
    println!("repo {}", repo.display());
    println!("agents {}  verified {}  cycles {}", view["agents"], view["verified"], view["cycles"]);
    println!("\nlessons");
    for l in view["lessons"].as_array().into_iter().flatten().take(30) {
        let n = l["shown"].as_u64().unwrap_or(0) + l["held"].as_u64().unwrap_or(0);
        let ev = if n >= 4 { format!("{:+.0}%", l["effect"].as_f64().unwrap_or(0.0) * 100.0) } else { "unmeasured".into() };
        println!(
            "  {ev:>10} (shown {}/{} ok, withheld {}/{} ok){} {}",
            l["shown_ok"],
            l["shown"],
            l["held_ok"],
            l["held"],
            if l["retired"] == true { " RETIRED" } else { "" },
            l["text"].as_str().unwrap_or("")
        );
    }
    let notes = k.vault_report();
    if !notes.is_empty() {
        println!("\nvault notes (measured like lessons: shown or withheld at random)");
        let measured = |n: &throng_harness::knowledge::VaultNoteStat| n.shown + n.held >= 4;
        let helps: Vec<_> = notes.iter().filter(|n| measured(n) && n.effect >= 0.1 && !n.retired).collect();
        let hurts: Vec<_> = notes.iter().filter(|n| n.retired || (measured(n) && n.effect <= -0.1)).collect();
        println!("  help ({}):", helps.len());
        for n in helps {
            println!("    {:+.0}%  shown {}/{} ok, withheld {}/{} ok  {}", n.effect * 100.0, n.shown_ok, n.shown, n.held_ok, n.held, n.path);
        }
        println!("  hurt ({}; notes that hurt are no longer injected, never edited):", hurts.len());
        for n in hurts {
            println!("    {:+.0}%  shown {}/{} ok, withheld {}/{} ok  {}{}", n.effect * 100.0, n.shown_ok, n.shown, n.held_ok, n.held, n.path, if n.retired { "  (no longer injected)" } else { "" });
        }
        println!("  not yet measured: {}", notes.iter().filter(|n| !measured(n) && !n.retired).count());
    }
    Ok(0)
}

pub fn vault_status(repo: PathBuf, json_out: bool, data_dir: Option<PathBuf>) -> anyhow::Result<i32> {
    let Some((v, dir)) = open_vault(&repo, &data_dir) else {
        println!("{NO_VAULT}");
        return Ok(1);
    };
    let k = throng_harness::knowledge::Knowledge::open(&dir, &repo);
    let report = k.vault_report();
    let injected: u32 = report.iter().map(|n| n.shown).sum();
    let measured = |n: &&throng_harness::knowledge::VaultNoteStat| n.shown + n.held >= 4;
    let helped = report.iter().filter(measured).filter(|n| n.effect >= 0.1 && !n.retired).count();
    let hurt = report.iter().filter(|n| n.retired || (measured(&n) && n.effect <= -0.1)).count();
    let written = v.written_count();
    let unavailable: Vec<_> = v.settings.paths.iter().filter_map(|p| std::fs::read_dir(p).err().map(|e| format!("{}: {e}", p.display()))).collect();
    let paths: Vec<String> = v.settings.paths.iter().map(|p| p.display().to_string()).collect();
    if json_out {
        let j = serde_json::json!({
            "paths": paths, "unavailable": unavailable, "write": v.settings.write, "write_dir": v.settings.write_dir, "notes": v.note_count(),
            "index_age_secs": v.index_age_secs(), "last_scan": v.scan, "injected": injected, "helped": helped, "hurt": hurt, "written": written,
        });
        println!("{}", serde_json::to_string_pretty(&j)?);
        return Ok(0);
    }
    let from_env: Vec<PathBuf> = std::env::var_os("THRONG_VAULT").map(|e| std::env::split_paths(&e).collect()).unwrap_or_default();
    let cfg_paths: Vec<String> = throng_harness::session::config::Config::load(&repo).vault.paths.iter().map(|p| p.trim().to_string()).collect();
    let user_cfg = throng_harness::session::config::user_config_path();
    for (k, p) in v.settings.paths.iter().enumerate() {
        let source = if cfg_paths.iter().any(|c| Path::new(c) == p.as_path()) {
            format!("from [vault] paths in {}", user_cfg.display())
        } else if from_env.iter().any(|e| e == p) {
            "from THRONG_VAULT".to_string()
        } else {
            "from config".to_string()
        };
        println!("{}{}  ({source})", if k == 0 { "vault paths     " } else { "                " }, p.display());
    }
    if !from_env.is_empty() && !cfg_paths.is_empty() {
        println!("                THRONG_VAULT adds to [vault] paths; to replace a vault, edit {}", user_cfg.display());
    }
    for error in &unavailable {
        println!("unavailable     {error}");
    }
    if v.note_count() == 0 || !unavailable.is_empty() {
        println!("                Check the folder containing your Markdown notes. To replace saved paths: throng vault set \"<folder>\"");
        #[cfg(windows)]
        println!("                PowerShell session only (adds a path): $env:THRONG_VAULT = 'C:\\path\\to\\vault'");
    }
    println!("write-back      {} (folder {})", if v.settings.write { "on" } else { "off" }, v.settings.write_dir);
    println!("notes           {}  (last scan: {} parsed, {} from cache, {} skipped)", v.note_count(), v.scan.parsed, v.scan.cached, v.scan.skipped);
    println!("index age       {} s since the index last changed", v.index_age_secs());
    println!("notes injected  {injected} (times shown to agents, repo {})", repo.display());
    println!("helped / hurt   {helped} / {hurt}");
    println!("notes written   {written}");
    Ok(0)
}

pub fn vault_search(repo: PathBuf, query: &str, data_dir: Option<PathBuf>) -> anyhow::Result<i32> {
    let Some((v, _)) = open_vault(&repo, &data_dir) else {
        println!("{NO_VAULT}");
        return Ok(1);
    };
    println!("{}", v.tool_search(query));
    Ok(0)
}

pub fn vault_read(repo: PathBuf, path: &str, data_dir: Option<PathBuf>) -> anyhow::Result<i32> {
    let Some((v, _)) = open_vault(&repo, &data_dir) else {
        println!("{NO_VAULT}");
        return Ok(1);
    };
    match v.read(path) {
        Ok(s) => {
            println!("{s}");
            Ok(0)
        }
        Err(e) => {
            println!("{e}");
            Ok(1)
        }
    }
}

/// `throng stats`: how the cost of verified changes on this repo trends.
pub fn stats(repo: PathBuf, json_out: bool, data_dir: Option<PathBuf>) -> anyhow::Result<i32> {
    let dir = data_dir.unwrap_or_else(throng_engine::default_data_dir);
    let k = throng_harness::knowledge::Knowledge::open(&dir, &repo);
    let mut view = k.cost_curve_view();
    // Who pays for each provider kind: plan lanes (Claude Code on a Claude
    // plan) show list-price equivalents billed to the plan.
    let billed: serde_json::Map<String, serde_json::Value> =
        view["models"].as_object().into_iter().flatten().map(|(kind, _)| (kind.clone(), serde_json::json!(throng_harness::session::cost::billed_to(kind)))).collect();
    view["billed_to"] = serde_json::Value::Object(billed);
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
            let b = throng_harness::session::cost::billed_to(kind);
            for (m, st) in ms.as_object().into_iter().flatten() {
                println!(
                    "  {kind:<9} {m:<40} {} attempts {} verified  {} tokens  {}",
                    st["attempts"],
                    st["verified"],
                    st["tokens"],
                    throng_harness::session::cost::usd_label(st["cost_usd"].as_f64().unwrap_or(0.0), b)
                );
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

/// `throng models [sync|calibrate]`: the model registry, calibration and routing picks.
pub async fn models(cmd: Option<crate::ModelsCmd>, all: bool, json_out: bool, data_dir: Option<PathBuf>) -> anyhow::Result<i32> {
    use throng_harness::models::{self, calibrate as cal, router, Registry};
    let home = models::home_dir();
    let data = data_dir.unwrap_or_else(throng_engine::default_data_dir);
    match cmd {
        Some(crate::ModelsCmd::Sync) => {
            let cfg = throng_harness::session::config::Config::load(&std::env::current_dir().unwrap_or_default());
            let opts = models::SyncOptions::new(&models::HttpFetch, models::configured_models(&cfg));
            let r = models::sync(&home, &opts).await?;
            for e in &r.errors {
                eprintln!("warning: {e}");
            }
            if r.kept_previous {
                println!("fetch failed: kept the previous registry ({} models)", r.total);
                return Ok(1);
            }
            println!(
                "{} models in {}  (openrouter {}, direct prices {}, ollama {}, configured {})",
                r.total,
                models::Registry::path(&home).display(),
                r.openrouter.map(|n| n.to_string()).unwrap_or_else(|| "-".into()),
                r.direct,
                r.ollama.map(|n| n.to_string()).unwrap_or_else(|| "not running".into()),
                r.configured
            );
            println!("new: {}{}", r.new.len(), if r.new_free.is_empty() { String::new() } else { format!("  (free: {})", r.new_free.len()) });
            for id in r.new.iter().take(40) {
                println!("  new  {id}{}", if r.new_free.contains(id) { "  [free]" } else { "" });
            }
            if r.new.len() > 40 {
                println!("  ... and {} more", r.new.len() - 40);
            }
            println!("calibrate them with: throng models calibrate --new --max-usd 1");
            Ok(0)
        }
        Some(crate::ModelsCmd::Calibrate { models: ids, new, max_usd }) => {
            let cfg = throng_harness::session::config::Config::load(&std::env::current_dir().unwrap_or_default());
            let make = |r: &models::Route| throng_harness::llm::build_provider(&cfg.provider_config(&r.spec()));
            let verifier = cal::EngineVerifier::new(&data);
            let suite = cal::Suite::builtin();
            let opts = cal::CalibrateOptions { models: ids, new_only: new, max_usd };
            let rep = cal::calibrate(&home, &opts, &suite, &make, &cal::route_usable, &verifier).await?;
            for (m, t, ok) in &rep.ran {
                println!("{:<44} {:<20} {}", m, t, if *ok { "pass" } else { "FAIL" });
            }
            for (m, why) in &rep.skipped_models {
                println!("skipped {m}: {why}");
            }
            for e in &rep.errors {
                eprintln!("error: {e}");
            }
            println!(
                "{} run, {} already calibrated (suite v{}), ${:.4} spent{}",
                rep.ran.len(),
                rep.skipped_done,
                suite.version,
                rep.spent_usd,
                if rep.stopped_by_budget { ", stopped at --max-usd" } else { "" }
            );
            Ok(0)
        }
        None => {
            let reg = Registry::load(&home);
            if reg.models.is_empty() {
                println!("no registry yet: run `throng models sync`");
                return Ok(0);
            }
            let rt = router::Router::load(&home, &data);
            let mut rows: Vec<(&models::ModelEntry, router::Counter, Vec<String>)> = reg.entries().map(|e| (e, rt.table.overall(&e.id), rt.picked_kinds(&e.id))).collect();
            rows.sort_by(|a, b| b.1.attempts.min(1).cmp(&a.1.attempts.min(1)).then(b.0.first_seen.cmp(&a.0.first_seen)).then(a.0.id.cmp(&b.0.id)));
            if !all {
                rows.retain(|r| r.1.attempts > 0 || reg.new_ids.contains(&r.0.id));
                rows.truncate(60);
            }
            if json_out {
                let v: Vec<_> = rows
                    .iter()
                    .map(|(e, c, picks)| json!({"model": e, "attempts": c.attempts, "passes": c.passes, "pass_rate": (c.attempts > 0).then(|| c.passes as f64 / c.attempts as f64), "cost_per_pass": rt.cost_per_pass_overall(&e.id), "picked_for": picks}))
                    .collect();
                println!("{}", serde_json::to_string_pretty(&v)?);
                return Ok(0);
            }
            println!("{:<46} {:<20} {:>8} {:>8} {:>8} {:>6} {:>8} {:>10}  {}", "MODEL", "ROUTES", "$/M in", "$/M out", "CTX", "PASS", "ATTEMPTS", "$/PASS", "PICK");
            for (e, c, picks) in &rows {
                let routes: Vec<&str> = e.routes.iter().map(|r| r.provider.as_str()).collect();
                let fmt = |p: Option<f64>| p.map(|x| if e.free { "free".to_string() } else { format!("{x:.3}") }).unwrap_or_else(|| "-".into());
                let pass = if c.attempts > 0 { format!("{:.0}%", c.passes as f64 * 100.0 / c.attempts as f64) } else { "-".into() };
                let cpp = rt.cost_per_pass_overall(&e.id).map(|x| format!("${x:.4}")).unwrap_or_else(|| "-".into());
                let mark = if picks.is_empty() { String::new() } else { format!("* {}", picks.join(",")) };
                let new = if reg.new_ids.contains(&e.id) { " (new)" } else { "" };
                println!(
                    "{:<46} {:<20} {:>8} {:>8} {:>8} {:>6} {:>8} {:>10}  {}",
                    format!("{}{new}", e.id).chars().take(46).collect::<String>(),
                    routes.join(",").chars().take(20).collect::<String>(),
                    fmt(e.price_in),
                    fmt(e.price_out),
                    e.context.map(|c| format!("{}k", c / 1000)).unwrap_or_else(|| "-".into()),
                    pass,
                    c.attempts,
                    cpp,
                    mark
                );
            }
            println!("{} models in the registry (synced {}); * = current pick for that task kind", reg.models.len(), reg.synced);
            Ok(0)
        }
    }
}

/// The "false done" line of every run result: workers that handed in a change
/// as done, and how many of those throng's check rejected.
pub fn done_line(claims: usize, caught: usize) -> String {
    format!("false done {caught} of {claims} done claim(s) caught by the check; none handed back")
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    use throng_harness::session::config::LocalProviders;

    #[derive(Parser)]
    struct Cmd {
        #[command(flatten)]
        run: RunArgs,
    }

    #[test]
    fn run_auto_detects_the_provider_like_a_bare_throng() {
        let c = Cmd::try_parse_from(["throng", "--repo", ".", "--goal", "g"]).unwrap();
        assert_eq!(c.run.provider, "auto", "no --provider means auto, not ollama");
        let none = |_: &str| -> Option<String> { None };
        let signed_in = || LocalProviders { claude_code: true, ollama: true, ..Default::default() };
        assert_eq!(run_provider(&c.run.provider, &none, signed_in), "claude-code");
        assert_eq!(run_provider("auto", &none, || LocalProviders { claude_code: false, ollama: true, ..Default::default() }), "ollama");
        assert_eq!(run_provider("auto", &none, LocalProviders::default), "ollama", "nothing found: ollama, whose error names the fix");
        let key = |k: &str| (k == "OPENAI_API_KEY").then(|| "k".to_string());
        assert_eq!(run_provider("auto", &key, signed_in), "openai", "a key is an explicit choice");
        assert_eq!(run_provider("Ollama", &none, || panic!("a named provider is not probed")), "ollama");
    }
}
