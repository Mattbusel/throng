//! Built-in benchmarks.
//!
//! bench-llm      real model throughput at several swarm sizes (Ollama by default)
//! bench-runtime  harness overhead: memory per idle and per active agent, with
//!                real tool calls against a real repository. The model is
//!                replaced by a scripted responder so only throng's own cost is
//!                measured (this is the one place a scripted model is used, and
//!                it is never offered in the app).

use clap::Args;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use throng_harness::agent::{run_agent, AgentSpec, Role as AgentRole, Runtime};
use throng_harness::bus::Bus;
use throng_harness::guard::{Guard, GuardPolicy};
use throng_harness::llm::sched::{Budget, BudgetState, LlmScheduler};
use throng_harness::llm::*;

#[derive(Args, Debug)]
pub struct LlmArgs {
    #[arg(long, default_value = "qwen3.8:27b")]
    pub model: String,
    /// Comma-separated swarm sizes.
    #[arg(long, default_value = "1,4,16,64")]
    pub sizes: String,
    /// Start throng's tuned Ollama server with this many parallel slots.
    #[arg(long)]
    pub tuned: Option<usize>,
    #[arg(long)]
    pub base_url: Option<String>,
    #[arg(long, default_value_t = 192)]
    pub max_tokens: u32,
    #[arg(long, default_value_t = 4096)]
    pub num_ctx: u32,
    #[arg(long)]
    pub out: Option<PathBuf>,
}

fn pct(v: &mut [u64], p: f64) -> u64 {
    if v.is_empty() {
        return 0;
    }
    v.sort_unstable();
    v[(((v.len() - 1) as f64) * p).round() as usize]
}

fn games_running() -> Option<String> {
    let mut c = std::process::Command::new("tasklist");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000);
    }
    let out = c.output().ok()?;
    let t = String::from_utf8_lossy(&out.stdout).to_ascii_lowercase();
    ["league of legends", "pathofexile", "balatro"].iter().find(|g| t.contains(*g)).map(|g| g.to_string())
}

pub async fn llm(a: LlmArgs, _data_dir: Option<PathBuf>) -> anyhow::Result<i32> {
    if let Some(g) = games_running() {
        eprintln!("a game is running ({g}); not loading the GPU. Try again later.");
        return Ok(3);
    }
    let mut _managed = None;
    let base = if let Some(p) = a.tuned {
        let m = throng_harness::ollama_mgr::ManagedOllama::start(11435, p).await?;
        let u = m.base_url.clone();
        _managed = Some(m);
        Some(u)
    } else {
        a.base_url.clone()
    };
    let provider: Arc<dyn Provider> = Arc::new(ollama::Ollama::new(base.clone()));
    let sched = Arc::new(LlmScheduler::new());
    let sizes: Vec<usize> = a.sizes.split(',').filter_map(|s| s.trim().parse().ok()).collect();
    let budget = Arc::new(BudgetState::new(Budget::default()));
    let mk = |i: usize| ChatRequest {
        model: a.model.clone(),
        messages: vec![
            Message::system("You are a concise senior Rust engineer."),
            Message::user(format!(
                "Write a small, idiomatic Rust function named task_{i} that parses a line of `key=value` pairs separated by semicolons into a HashMap, with one doc comment. Code only."
            )),
        ],
        tools: vec![],
        native_tools: false,
        temperature: Some(0.7),
        seed: Some(i as u64 + 1),
        max_tokens: a.max_tokens,
        num_ctx: Some(a.num_ctx),
    };
    // Load the model once, outside the measurement.
    sched.add_lane("w", provider.clone(), 1, None);
    let t = Instant::now();
    sched.chat("w", &mk(9999), "warm", &budget, &|_| {}).await.map_err(|e| anyhow::anyhow!("{e}"))?;
    eprintln!("model warm in {:.1} s", t.elapsed().as_secs_f64());
    let mut rows = Vec::new();
    println!("{:>6} {:>9} {:>10} {:>12} {:>12} {:>10} {:>10}", "agents", "wall s", "out tok", "agg tok/s", "per-req t/s", "p50 ttft", "p50 lat");
    for &n in &sizes {
        let lane = format!("b{n}");
        sched.add_lane(&lane, provider.clone(), n, None);
        let t0 = Instant::now();
        let mut hs = Vec::new();
        for i in 0..n {
            let s = sched.clone();
            let b = budget.clone();
            let req = mk(i + n * 1000);
            let lane = lane.clone();
            hs.push(tokio::spawn(async move {
                let t = Instant::now();
                let r = s.chat(&lane, &req, &format!("a{i}"), &b, &|_| {}).await;
                (r, t.elapsed())
            }));
        }
        let mut out_tok = 0u64;
        let mut ttft = Vec::new();
        let mut lat = Vec::new();
        let mut per_req = Vec::new();
        let mut errors = 0;
        for h in hs {
            let (r, d) = h.await?;
            match r {
                Ok(r) => {
                    out_tok += r.usage.output_tokens;
                    ttft.push(r.ttft_ms);
                    lat.push(d.as_millis() as u64);
                    if let Some(dm) = r.decode_ms.filter(|d| *d > 0) {
                        per_req.push(r.usage.output_tokens as f64 * 1000.0 / dm as f64);
                    }
                }
                Err(e) => {
                    errors += 1;
                    eprintln!("  request failed: {e}");
                }
            }
        }
        let wall = t0.elapsed().as_secs_f64();
        let agg = out_tok as f64 / wall;
        let pr = if per_req.is_empty() { 0.0 } else { per_req.iter().sum::<f64>() / per_req.len() as f64 };
        let (t50, l50) = (pct(&mut ttft, 0.5), pct(&mut lat, 0.5));
        println!("{n:>6} {wall:>9.2} {out_tok:>10} {agg:>12.1} {pr:>12.1} {t50:>8}ms {l50:>8}ms");
        rows.push(json!({"agents": n, "wall_s": wall, "output_tokens": out_tok, "aggregate_tok_s": agg, "mean_request_decode_tok_s": pr, "p50_ttft_ms": t50, "p50_latency_ms": l50, "errors": errors}));
    }
    let v = json!({"model": a.model, "tuned_parallel": a.tuned, "base_url": base, "max_tokens": a.max_tokens, "num_ctx": a.num_ctx, "rows": rows});
    if let Some(o) = &a.out {
        std::fs::write(o, serde_json::to_string_pretty(&v)?)?;
    }
    Ok(0)
}

#[derive(Args, Debug)]
pub struct RuntimeArgs {
    /// Comma-separated agent counts.
    #[arg(long, default_value = "100,1000,5000")]
    pub agents: String,
    /// Repository whose files the agents really read and search.
    #[arg(long)]
    pub repo: PathBuf,
    /// Simulated model latency per call, in ms.
    #[arg(long, default_value_t = 50)]
    pub delay_ms: u64,
    #[arg(long)]
    pub out: Option<PathBuf>,
}

/// Scripted responder: list, read, search, write a note, finish.
struct Scripted {
    gate: tokio::sync::watch::Receiver<bool>,
    waiting: AtomicUsize,
    delay: Duration,
    calls: AtomicU64,
}

#[async_trait::async_trait]
impl Provider for Scripted {
    fn id(&self) -> &str {
        "scripted"
    }
    fn kind(&self) -> &str {
        "scripted"
    }
    fn price(&self, _m: &str) -> Option<(f64, f64)> {
        Some((0.0, 0.0))
    }
    async fn chat(&self, req: &ChatRequest, _d: Delta<'_>) -> Result<ChatResponse, ProviderError> {
        let step = req.messages.iter().filter(|m| m.role == Role::Assistant).count();
        if step == 0 {
            self.waiting.fetch_add(1, Ordering::SeqCst);
            let mut g = self.gate.clone();
            let _ = g.wait_for(|open| *open).await;
        }
        tokio::time::sleep(self.delay).await;
        let n = self.calls.fetch_add(1, Ordering::Relaxed);
        let text = match step {
            0 => "<tool name=\"list_files\">{\"glob\": \"src/*.rs\"}</tool>".to_string(),
            1 => "<tool name=\"read_file\">{\"path\": \"src/lib.rs\", \"end\": 120}</tool>".to_string(),
            2 => "<tool name=\"search\">{\"pattern\": \"pub fn \\\\w+\", \"glob\": \"src/*.rs\"}</tool>".to_string(),
            3 => format!("<tool name=\"write_file\">{{\"path\": \"notes/n{n}.md\", \"content\": \"finding {n}\"}}</tool>"),
            _ => "<tool name=\"finish\">{\"summary\": \"done\"}</tool>".to_string(),
        };
        Ok(ChatResponse { text, usage: Usage { input_tokens: 0, output_tokens: 20, ..Default::default() }, ..Default::default() })
    }
}

fn private_bytes() -> u64 {
    crate::core::process_memory()["private"].as_u64().unwrap_or(0)
}

pub async fn runtime(a: RuntimeArgs, data_dir: Option<PathBuf>) -> anyhow::Result<i32> {
    let counts: Vec<usize> = a.agents.split(',').filter_map(|s| s.trim().parse().ok()).collect();
    let dd = data_dir.unwrap_or_else(|| std::env::temp_dir().join("throng-bench-runtime"));
    let engine = throng_engine::Engine::new(throng_engine::EngineConfig::default_in(dd));
    let project = engine.open_project(&a.repo, "bench")?;
    let base = throng_engine::tree::WorkspaceState::new(project.base.clone());
    let mut rows = Vec::new();
    println!("{:>7} {:>14} {:>16} {:>10} {:>12} {:>12}", "agents", "idle KiB/agent", "active KiB/agent", "wall s", "tool calls", "calls/s");
    for &n in &counts {
        let (tx, rx) = tokio::sync::watch::channel(false);
        let prov = Arc::new(Scripted { gate: rx, waiting: AtomicUsize::new(0), delay: Duration::from_millis(a.delay_ms), calls: AtomicU64::new(0) });
        let sched = Arc::new(LlmScheduler::new());
        sched.add_lane("s", prov.clone(), n.max(1), None);
        let rt = Runtime {
            requests: None,
            vault: None,
            sched,
            lane: "s".into(),
            model: "scripted".into(),
            native_tools: false,
            num_ctx: None,
            max_tokens: 256,
            budget: Arc::new(BudgetState::new(Budget::default())),
            engine: engine.clone(),
            project: project.clone(),
            guard: Arc::new(Guard::new(GuardPolicy::default())),
            bus: Arc::new(Bus::default()),
            emit: Arc::new(|_| {}),
            cancel: Default::default(),
            speculate: false,
            stream_tokens: false,
        };
        tokio::time::sleep(Duration::from_millis(300)).await;
        let before = private_bytes();
        let mut hs = Vec::with_capacity(n);
        for i in 0..n {
            let spec = AgentSpec {
                id: format!("a{i}"),
                idx: i,
                role: AgentRole::Worker,
                goal: "benchmark".into(),
                task: "Survey the crate and write one note.".into(),
                start: base.clone(),
                scope: vec![],
                temperature: None,
                seed: None,
                max_steps: 8,
                verify: false,
                context: String::new(),
                require_change: false,
                target: None,
                writable: vec![],
                notes: String::new(),
                repo_map: None,
                strategy: None,
                brief: None,
            };
            let rt = rt.clone();
            hs.push(tokio::spawn(async move { run_agent(spec, rt).await }));
        }
        while prov.waiting.load(Ordering::SeqCst) < n {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        let idle = private_bytes().saturating_sub(before);
        let peak = Arc::new(AtomicU64::new(0));
        let p2 = peak.clone();
        let sampler = tokio::spawn(async move {
            loop {
                p2.fetch_max(private_bytes(), Ordering::Relaxed);
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        });
        let t0 = Instant::now();
        tx.send(true)?;
        let mut done = 0;
        for h in hs {
            let r = h.await?;
            if r.error.is_none() {
                done += 1;
            }
        }
        let wall = t0.elapsed().as_secs_f64();
        sampler.abort();
        let active = peak.load(Ordering::Relaxed).saturating_sub(before);
        let calls = prov.calls.load(Ordering::Relaxed);
        let idle_k = idle as f64 / 1024.0 / n as f64;
        let active_k = active as f64 / 1024.0 / n as f64;
        println!("{n:>7} {idle_k:>14.1} {active_k:>16.1} {wall:>10.2} {calls:>12} {:>12.0}", calls as f64 / wall);
        rows.push(json!({"agents": n, "completed": done, "idle_bytes_per_agent": idle / n as u64, "active_bytes_per_agent": active / n as u64, "wall_s": wall, "model_calls": calls, "calls_per_s": calls as f64 / wall}));
    }
    let v: Value = json!({"delay_ms": a.delay_ms, "repo": a.repo, "rows": rows});
    if let Some(o) = &a.out {
        std::fs::write(o, serde_json::to_string_pretty(&v)?)?;
    }
    Ok(0)
}
