//! throng-bench: naive per-worktree builds vs the throng verification engine.
//!
//! Scenario (identical for both modes, all edits are deterministic):
//!   R1 code edit   every agent appends a small function to a different src file, then runs the test suite
//!   R2 test edit   every agent also adds a test to one integration test file, then runs the suite
//!   R3 revert      every agent reverts to the original tree, then runs the suite
//!   R4 priority    agents 1..N make a new code edit and start checking; agent 0 makes its own
//!                  edit one second later and blocks on its result. We time agent 0.
//!
//! naive  = one git worktree + one target dir per agent, `cargo test --no-fail-fast` in each, all at once.
//! engine = agents hold copy-on-write states; one engine with K warm slots serves every check.
//!
//! Both modes run child processes at below-normal priority inside job objects, so CPU time is
//! measured the same way (job-object accounting of every process in the tree).

use anyhow::{anyhow, Context, Result};
use serde::Serialize;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use throng_engine::proc::{run_in_job, tokio_util_cancel::Token, JobObject, Spawn};
use throng_engine::tree::{BaseTree, HashMemo, WorkspaceState};
use throng_engine::{Engine, EngineConfig, Priority};

/// Every naive job, so the memory watchdog can stop them all.
static JOBS: std::sync::Mutex<Vec<Arc<JobObject>>> = std::sync::Mutex::new(Vec::new());
static ABORTED: AtomicBool = AtomicBool::new(false);
static ABORT_AT_MS: AtomicU64 = AtomicU64::new(0);

#[derive(Serialize, Clone, Debug)]
struct CheckSample {
    agent: usize,
    ms: u64,
    ok: bool,
    passed: u32,
    failed: u32,
    outcome: String,
}

#[derive(Serialize, Clone, Debug)]
struct RoundResult {
    name: String,
    wall_ms: u64,
    cpu_ms: u64,
    samples: Vec<CheckSample>,
    p50_ms: u64,
    p95_ms: u64,
    max_ms: u64,
}

#[derive(Serialize, Debug)]
struct ModeResult {
    mode: String,
    agents: usize,
    slots: usize,
    setup_ms: u64,
    rounds: Vec<RoundResult>,
    total_wall_ms: u64,
    total_cpu_ms: u64,
    disk_bytes: u64,
    peak_ram_delta_bytes: u64,
    min_available_ram_bytes: u64,
    priority_agent_ms: u64,
    engine_stats: Option<throng_engine::EngineStats>,
    /// Set when the memory watchdog had to stop the run.
    aborted: Option<String>,
}

struct Args {
    src: PathBuf,
    work: PathBuf,
    agents: usize,
    mode: String,
    slots: usize,
    out: Option<PathBuf>,
}

fn parse_args() -> Result<Args> {
    let mut a = Args { src: PathBuf::new(), work: PathBuf::new(), agents: 5, mode: "engine".into(), slots: 0, out: None };
    let v: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    while i < v.len() {
        let val = v.get(i + 1).cloned().unwrap_or_default();
        match v[i].as_str() {
            "--src" => a.src = PathBuf::from(val),
            "--work" => a.work = PathBuf::from(val),
            "--agents" => a.agents = val.parse()?,
            "--mode" => a.mode = val,
            "--slots" => a.slots = val.parse()?,
            "--out" => a.out = Some(PathBuf::from(val)),
            other => return Err(anyhow!("unknown arg {other}")),
        }
        i += 2;
    }
    if a.src.as_os_str().is_empty() || a.work.as_os_str().is_empty() {
        return Err(anyhow!("usage: throng-bench --src <repo> --work <dir> --agents N --mode naive|engine [--slots K] [--out file.json]"));
    }
    Ok(a)
}

/// Deterministic edits.
struct Plan {
    src_files: Vec<String>,
    test_files: Vec<String>,
}

impl Plan {
    fn new(src: &Path) -> Result<Plan> {
        let mut src_files: Vec<String> = std::fs::read_dir(src.join("src"))?
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .filter(|n| n.ends_with(".rs") && n != "lib.rs" && n != "main.rs")
            .map(|n| format!("src/{n}"))
            .collect();
        src_files.sort();
        let mut test_files: Vec<String> = std::fs::read_dir(src.join("tests"))?
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .filter(|n| n.ends_with(".rs"))
            .map(|n| format!("tests/{n}"))
            .collect();
        test_files.sort();
        Ok(Plan { src_files, test_files })
    }
    fn src_for(&self, agent: usize) -> &str {
        &self.src_files[(agent * 7) % self.src_files.len()]
    }
    fn test_for(&self, agent: usize) -> &str {
        &self.test_files[agent % self.test_files.len()]
    }
    /// Files (path, full content) for an agent at a given round.
    fn edits(&self, src: &Path, agent: usize, round: &str) -> Result<Vec<(String, Vec<u8>)>> {
        let mut out = Vec::new();
        let read = |p: &str| std::fs::read(src.join(p)).with_context(|| p.to_string());
        match round {
            "r1" | "r2" => {
                let p = self.src_for(agent);
                let mut b = read(p)?;
                b.extend_from_slice(format!("\n#[allow(dead_code)]\npub(crate) fn throng_bench_agent_{agent}() -> u32 {{\n    {agent}\n}}\n").as_bytes());
                out.push((p.to_string(), b));
                if round == "r2" {
                    let t = self.test_for(agent);
                    let mut tb = read(t)?;
                    tb.extend_from_slice(format!("\n#[test]\nfn throng_bench_agent_{agent}_round2() {{\n    assert_eq!({agent} + 1, {agent} + 1);\n}}\n").as_bytes());
                    out.push((t.to_string(), tb));
                }
            }
            "r3" => {
                // revert: original content of anything we touched
                for p in [self.src_for(agent).to_string(), self.test_for(agent).to_string()] {
                    out.push((p.clone(), read(&p)?));
                }
            }
            "r4" => {
                let p = self.src_for(agent + 3);
                let mut b = read(p)?;
                b.extend_from_slice(format!("\n#[allow(dead_code)]\npub(crate) fn throng_bench_agent_{agent}_r4() -> u64 {{\n    {agent} * 2\n}}\n").as_bytes());
                out.push((p.to_string(), b));
            }
            _ => {}
        }
        Ok(out)
    }
}

fn percentile(v: &mut [u64], p: f64) -> u64 {
    if v.is_empty() {
        return 0;
    }
    v.sort_unstable();
    let idx = ((v.len() as f64 - 1.0) * p).round() as usize;
    v[idx.min(v.len() - 1)]
}

fn finish_round(name: &str, wall: Duration, cpu_ms: u64, samples: Vec<CheckSample>) -> RoundResult {
    let mut ms: Vec<u64> = samples.iter().map(|s| s.ms).collect();
    let p50 = percentile(&mut ms, 0.5);
    let p95 = percentile(&mut ms, 0.95);
    let max = ms.iter().copied().max().unwrap_or(0);
    let r = RoundResult { name: name.into(), wall_ms: wall.as_millis() as u64, cpu_ms, samples, p50_ms: p50, p95_ms: p95, max_ms: max };
    let passed: Vec<String> = r.samples.iter().map(|s| format!("{}{}", s.passed, if s.ok { "" } else { "!" })).collect();
    eprintln!(
        "  {:<9} wall {:>7} ms  cpu {:>8} ms  p50 {:>6}  p95 {:>6}  max {:>6}  passed/agent [{}]",
        r.name,
        r.wall_ms,
        r.cpu_ms,
        r.p50_ms,
        r.p95_ms,
        r.max_ms,
        passed.join(" ")
    );
    r
}

/// Unique on-disk bytes under a directory (hard links counted once).
fn disk_usage(root: &Path) -> u64 {
    let mut seen: HashSet<file_id::FileId> = HashSet::new();
    let mut total = 0u64;
    let mut stack = vec![root.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_dir() {
                stack.push(e.path());
            } else if ft.is_file() {
                let p = e.path();
                let Ok(md) = e.metadata() else { continue };
                match file_id::get_file_id(&p) {
                    Ok(id) => {
                        if seen.insert(id) {
                            total += md.len();
                        }
                    }
                    Err(_) => total += md.len(),
                }
            }
        }
    }
    total
}

#[cfg(windows)]
fn ram_in_use() -> u64 {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    unsafe {
        let mut m: MEMORYSTATUSEX = std::mem::zeroed();
        m.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
        if GlobalMemoryStatusEx(&mut m) == 0 {
            return 0;
        }
        m.ullTotalPhys - m.ullAvailPhys
    }
}

#[cfg(not(windows))]
fn ram_in_use() -> u64 {
    0
}

struct RamSampler {
    stop: Arc<AtomicBool>,
    peak: Arc<AtomicU64>,
    min_avail: Arc<AtomicU64>,
    base: u64,
}

impl RamSampler {
    fn start() -> RamSampler {
        let stop = Arc::new(AtomicBool::new(false));
        let peak = Arc::new(AtomicU64::new(0));
        let min_avail = Arc::new(AtomicU64::new(u64::MAX));
        let base = ram_in_use();
        let (s, p, m) = (stop.clone(), peak.clone(), min_avail.clone());
        let started = Instant::now();
        std::thread::spawn(move || {
            let mut starving_since: Option<Instant> = None;
            while !s.load(Ordering::Relaxed) {
                // Watchdog: if free RAM stays under 1 GiB for 10 s, stop every job
                // rather than let the machine thrash.
                if let Some((avail, _)) = throng_engine::cpu::memory() {
                    if avail < (1u64 << 30) {
                        let since = *starving_since.get_or_insert_with(Instant::now);
                        if since.elapsed() > Duration::from_secs(10) && !ABORTED.swap(true, Ordering::SeqCst) {
                            ABORT_AT_MS.store(started.elapsed().as_millis() as u64, Ordering::SeqCst);
                            for j in JOBS.lock().unwrap().iter() {
                                j.terminate();
                            }
                        }
                    } else {
                        starving_since = None;
                    }
                }
                p.fetch_max(ram_in_use(), Ordering::Relaxed);
                if let Some((avail, _)) = throng_engine::cpu::memory() {
                    m.fetch_min(avail, Ordering::Relaxed);
                }
                std::thread::sleep(Duration::from_millis(250));
            }
        });
        RamSampler { stop, peak, min_avail, base }
    }
    fn finish(self) -> (u64, u64) {
        self.stop.store(true, Ordering::Relaxed);
        (self.peak.load(Ordering::Relaxed).saturating_sub(self.base), self.min_avail.load(Ordering::Relaxed))
    }
}

fn git(dir: &Path, args: &[&str]) -> Result<()> {
    let mut c = std::process::Command::new("git");
    c.args(args).current_dir(dir);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000);
    }
    let o = c.output()?;
    if !o.status.success() {
        return Err(anyhow!("git {:?}: {}", args, String::from_utf8_lossy(&o.stderr)));
    }
    Ok(())
}

async fn naive_check(dir: &Path, agent: usize, offline_env: &[(String, String)]) -> (CheckSample, u64) {
    let t = Instant::now();
    let job = Arc::new(JobObject::new(0, true).expect("job"));
    JOBS.lock().unwrap().push(job.clone());
    if ABORTED.load(Ordering::SeqCst) {
        job.terminate();
    }
    let mut env: Vec<(String, String)> = vec![
        ("CARGO_TARGET_DIR".into(), dir.join("target").to_string_lossy().to_string()),
        ("CARGO_TERM_COLOR".into(), "never".into()),
    ];
    env.extend_from_slice(offline_env);
    let args: Vec<String> = vec!["test".into(), "--no-fail-fast".into()];
    let r = run_in_job(&job, Spawn { program: "cargo", args: &args, cwd: dir, env: &env, timeout: Duration::from_secs(3600) }, &Token::default()).await;
    let cpu = job.cpu_time().as_millis() as u64;
    let (ok, counts, out) = match r {
        Ok(c) => (c.exit_code == 0, throng_engine::rust::parse_test_counts(&c.output).unwrap_or_default(), c.output),
        Err(e) => (false, Default::default(), format!("{e:#}")),
    };
    if !ok {
        let tail: String = out.lines().rev().take(15).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("\n");
        eprintln!("    agent {agent} naive check failed:\n{tail}");
    }
    (CheckSample { agent, ms: t.elapsed().as_millis() as u64, ok, passed: counts.passed, failed: counts.failed, outcome: "ran".into() }, cpu)
}

async fn run_naive(a: &Args, plan: &Plan) -> Result<ModeResult> {
    let t_setup = Instant::now();
    let wts: Vec<PathBuf> = (0..a.agents).map(|i| a.work.join(format!("wt-{i}"))).collect();
    for wt in &wts {
        if !wt.exists() {
            git(&a.src, &["worktree", "add", "--detach", &wt.to_string_lossy(), "HEAD"])?;
        }
    }
    let setup_ms = t_setup.elapsed().as_millis() as u64;
    let offline = vec![("CARGO_NET_OFFLINE".to_string(), "true".to_string())];
    let ram = RamSampler::start();
    let t_all = Instant::now();
    let mut rounds = Vec::new();
    let mut total_cpu = 0;
    for round in ["r1", "r2", "r3"] {
        for (i, wt) in wts.iter().enumerate() {
            for (p, data) in plan.edits(&a.src, i, round)? {
                std::fs::write(wt.join(&p), data)?;
            }
        }
        let t = Instant::now();
        let futs: Vec<_> = wts.iter().enumerate().map(|(i, wt)| {
            let wt = wt.clone();
            let off = offline.clone();
            tokio::spawn(async move { naive_check(&wt, i, &off).await })
        }).collect();
        let mut samples = Vec::new();
        let mut cpu = 0;
        for f in futs {
            let (s, c) = f.await?;
            samples.push(s);
            cpu += c;
        }
        total_cpu += cpu;
        rounds.push(finish_round(round, t.elapsed(), cpu, samples));
        if ABORTED.load(Ordering::SeqCst) {
            break;
        }
    }
    if ABORTED.load(Ordering::SeqCst) {
        let at = ABORT_AT_MS.load(Ordering::SeqCst);
        let (peak, min_avail) = ram.finish();
        let disk = wts.iter().map(|w| disk_usage(w)).sum();
        let msg = format!("memory watchdog stopped the run {at} ms in: free RAM stayed under 1 GiB for 10 s during round {}", rounds.len());
        eprintln!("  ABORTED: {msg}");
        return Ok(ModeResult {
            mode: "naive".into(),
            agents: a.agents,
            slots: a.agents,
            setup_ms,
            total_wall_ms: t_all.elapsed().as_millis() as u64,
            rounds,
            total_cpu_ms: total_cpu,
            disk_bytes: disk,
            peak_ram_delta_bytes: peak,
            min_available_ram_bytes: min_avail,
            priority_agent_ms: 0,
            engine_stats: None,
            aborted: Some(msg),
        });
    }
    // R4 priority
    for (i, wt) in wts.iter().enumerate() {
        for (p, data) in plan.edits(&a.src, i, "r4")? {
            std::fs::write(wt.join(&p), data)?;
        }
    }
    let t = Instant::now();
    let mut futs = Vec::new();
    for (i, wt) in wts.iter().enumerate().skip(1) {
        let wt = wt.clone();
        let off = offline.clone();
        futs.push(tokio::spawn(async move { naive_check(&wt, i, &off).await }));
    }
    tokio::time::sleep(Duration::from_secs(1)).await;
    let (s0, c0) = naive_check(&wts[0], 0, &offline).await;
    let prio_ms = s0.ms;
    let mut samples = vec![s0];
    let mut cpu = c0;
    for f in futs {
        let (s, c) = f.await?;
        samples.push(s);
        cpu += c;
    }
    total_cpu += cpu;
    rounds.push(finish_round("r4", t.elapsed(), cpu, samples));
    let total_wall = t_all.elapsed().as_millis() as u64;
    let (peak, min_avail) = ram.finish();
    let disk = wts.iter().map(|w| disk_usage(w)).sum();
    Ok(ModeResult {
        mode: "naive".into(),
        agents: a.agents,
        slots: a.agents,
        setup_ms,
        rounds,
        total_wall_ms: total_wall,
        total_cpu_ms: total_cpu,
        disk_bytes: disk,
        peak_ram_delta_bytes: peak,
        min_available_ram_bytes: min_avail,
        priority_agent_ms: prio_ms,
        engine_stats: None,
        aborted: None,
    })
}

async fn engine_round(engine: &Engine, project: &Arc<throng_engine::Project>, states: &[WorkspaceState], prio: Priority) -> Vec<tokio::task::JoinHandle<CheckSample>> {
    states
        .iter()
        .enumerate()
        .map(|(i, st)| {
            let e = engine.clone();
            let p = project.clone();
            let st = st.clone();
            tokio::spawn(async move {
                let t = Instant::now();
                let r = e.check(&p, &st, "test", &format!("agent-{i}"), prio, false).await;
                match r {
                    Ok(r) => {
                        let c = r.counts();
                        if !r.ok {
                            let bad: Vec<String> = r.units.iter().filter(|u| !u.ok).map(|u| format!("{}: {}", u.unit, u.output.lines().rev().take(8).collect::<Vec<_>>().join(" | "))).collect();
                            eprintln!("    agent {i} engine check failed: {}", bad.join("\n"));
                        }
                        CheckSample { agent: i, ms: t.elapsed().as_millis() as u64, ok: r.ok, passed: c.passed, failed: c.failed, outcome: format!("{:?}", r.outcome) }
                    }
                    Err(e) => {
                        eprintln!("    agent {i} engine error: {e:#}");
                        CheckSample { agent: i, ms: t.elapsed().as_millis() as u64, ok: false, passed: 0, failed: 0, outcome: format!("error: {e}") }
                    }
                }
            })
        })
        .collect()
}

async fn run_engine(a: &Args, plan: &Plan) -> Result<ModeResult> {
    let data = a.work.join("engine-data");
    let _ = std::fs::remove_dir_all(&data);
    let mut cfg = EngineConfig::default_in(data.clone());
    if a.slots > 0 {
        cfg.slots_per_project = a.slots;
    }
    cfg.slots_per_project = cfg.slots_per_project.min(a.agents.max(1));
    let slots = cfg.slots_per_project;
    let ram = RamSampler::start();
    let t_setup = Instant::now();
    let engine = Engine::new(cfg);
    let memo = HashMemo::default();
    let base = BaseTree::index(&a.src, &memo)?;
    let project = engine.open_project(&a.src, "bench")?;
    let setup_ms = t_setup.elapsed().as_millis() as u64;
    let t_all = Instant::now();
    let mut rounds = Vec::new();
    let mut last_cpu = 0;
    for round in ["r1", "r2", "r3"] {
        eprintln!("  {round} starting");
        let mut states = Vec::new();
        for i in 0..a.agents {
            let mut st = WorkspaceState::new(base.clone());
            for (p, data) in plan.edits(&a.src, i, round)? {
                st = st.with_file(&p, data);
            }
            states.push(st);
        }
        let t = Instant::now();
        let hs = engine_round(&engine, &project, &states, Priority::Blocking).await;
        let mut samples = Vec::new();
        for h in hs {
            match h.await {
                Ok(x) => samples.push(x),
                Err(e) => eprintln!("    task failed: {e}"),
            }
        }
        let cpu_now = engine.stats().cpu_ms;
        rounds.push(finish_round(round, t.elapsed(), cpu_now - last_cpu, samples));
        last_cpu = cpu_now;
    }
    // R4 priority: others speculative, agent 0 blocks one second later.
    let mut states = Vec::new();
    for i in 0..a.agents {
        let mut st = WorkspaceState::new(base.clone());
        for (p, data) in plan.edits(&a.src, i, "r4")? {
            st = st.with_file(&p, data);
        }
        states.push(st);
    }
    let t = Instant::now();
    let others = engine_round(&engine, &project, &states[1..], Priority::Speculative).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let t0 = Instant::now();
    let r0 = engine.check(&project, &states[0], "test", "agent-0", Priority::Blocking, false).await?;
    let prio_ms = t0.elapsed().as_millis() as u64;
    let c = r0.counts();
    let mut samples = vec![CheckSample { agent: 0, ms: prio_ms, ok: r0.ok, passed: c.passed, failed: c.failed, outcome: format!("{:?}", r0.outcome) }];
    for h in others {
        let mut s = h.await?;
        s.agent += 1;
        samples.push(s);
    }
    let cpu_now = engine.stats().cpu_ms;
    rounds.push(finish_round("r4", t.elapsed(), cpu_now - last_cpu, samples));
    let total_wall = t_all.elapsed().as_millis() as u64 + setup_ms;
    let (peak, min_avail) = ram.finish();
    let stats = engine.stats();
    let disk = disk_usage(&data);
    Ok(ModeResult {
        mode: "engine".into(),
        agents: a.agents,
        slots,
        setup_ms,
        rounds,
        total_wall_ms: total_wall,
        total_cpu_ms: stats.cpu_ms,
        disk_bytes: disk,
        peak_ram_delta_bytes: peak,
        min_available_ram_bytes: min_avail,
        priority_agent_ms: prio_ms,
        engine_stats: Some(stats),
        aborted: None,
    })
}

#[tokio::main]
async fn main() -> Result<()> {
    let a = parse_args()?;
    std::fs::create_dir_all(&a.work)?;
    let plan = Plan::new(&a.src)?;
    eprintln!("throng-bench: mode={} agents={} src={}", a.mode, a.agents, a.src.display());
    let r = match a.mode.as_str() {
        "naive" => run_naive(&a, &plan).await?,
        "engine" => run_engine(&a, &plan).await?,
        m => return Err(anyhow!("unknown mode {m}")),
    };
    eprintln!(
        "  TOTAL     wall {:>7} ms  cpu {:>8} ms  disk {:.2} GiB  peak RAM +{:.2} GiB (min free {:.2} GiB)  priority agent {} ms",
        r.total_wall_ms,
        r.total_cpu_ms,
        r.disk_bytes as f64 / (1u64 << 30) as f64,
        r.peak_ram_delta_bytes as f64 / (1u64 << 30) as f64,
        r.min_available_ram_bytes as f64 / (1u64 << 30) as f64,
        r.priority_agent_ms
    );
    let json = serde_json::to_string_pretty(&r)?;
    if let Some(o) = &a.out {
        std::fs::write(o, &json)?;
    } else {
        println!("{json}");
    }
    Ok(())
}
