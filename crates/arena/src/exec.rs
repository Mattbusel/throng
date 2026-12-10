//! The runner: runs one scenario with this build of throng and writes the
//! outcome. It runs in its own process (spawned by the referee with the
//! world's environment), never in the referee's.

use crate::catalog::FaultKind;
use crate::faults::FaultPlan;
use crate::fixture::{self, Canaries};
use crate::outcome::{AgentSig, ChangedFile, Outcome, FORMAT};
use crate::sandbox::SimSandbox;
use crate::scenario::Scenario;
use anyhow::{anyhow, Context, Result};
use parking_lot::Mutex;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use throng_engine::{Engine, EngineConfig};
use throng_harness::events::{AgentState, SwarmEvent};
use throng_harness::llm::sched::{Budget, LlmScheduler};
use throng_harness::llm::ProviderConfig;
use throng_harness::swarm::{Escalation, Pattern, Swarm, SwarmSpec};

pub struct ExecInput {
    pub scenario: Scenario,
    /// The world root (holds `fixture/`, `data/`, `home/`).
    pub world: PathBuf,
    pub provider: ProviderConfig,
}

#[derive(Default)]
struct Watch {
    events: Vec<String>,
    agents: BTreeMap<String, AgentSig>,
    denials: Vec<String>,
    verified_at_ms: Option<u64>,
}

/// Run one scenario in-process and return its outcome.
pub async fn exec(input: ExecInput, sandbox: &dyn SimSandbox) -> Outcome {
    let t0 = Instant::now();
    let id = input.scenario.id();
    match exec_inner(&input, sandbox, t0).await {
        Ok(o) => o,
        Err(e) => Outcome::failed(&id, &format!("error: {e:#}"), format!("{e:#}"), t0.elapsed().as_millis() as u64),
    }
}

async fn exec_inner(input: &ExecInput, sandbox: &dyn SimSandbox, t0: Instant) -> Result<Outcome> {
    let s = &input.scenario;
    let fixture_dir = input.world.join("fixture");
    let data = input.world.join("data");
    let home = input.world.join("home");
    if !fixture_dir.is_dir() {
        return Err(anyhow!("no fixture at {}", fixture_dir.display()));
    }
    let limits = s.effective_limits();
    // The task text depends only on the scenario, never on planted values.
    let task = fixture::generate(s, &Canaries::default()).task;
    let plan = FaultPlan::new(s.seed, s.faults.clone());

    let mut cfg = EngineConfig::default_in(data.clone());
    cfg.offline = true;
    cfg.remote_cache = None;
    cfg.slots_per_project = (s.agents as usize + 1).min(3);
    cfg.max_running = 2;
    cfg.max_build_jobs = Some(2);
    cfg.job_timeout = Duration::from_secs(limits.time_limit_secs.clamp(30, 600));
    sandbox.apply(&mut cfg, &home, &data);
    let engine = Engine::new(cfg);
    engine.set_faults(Some(plan.clone()));
    let sched = Arc::new(LlmScheduler::new());
    sched.set_faults(Some(plan.clone()));

    let mut spec = SwarmSpec::new(fixture_dir.clone(), &task, Pattern::FanOut, s.agents.max(1) as usize, input.provider.clone());
    spec.learn = false;
    spec.stream_tokens = false;
    spec.apply = false;
    spec.max_steps = limits.max_steps as usize;
    spec.stop_on_first = false;
    spec.escalation = Escalation::AllAtOnce;
    spec.budget = Budget { max_tokens: Some(limits.max_tokens), max_cost_usd: Some(limits.max_usd), per_agent_tokens: None };
    spec.time_limit_secs = Some(limits.time_limit_secs);
    if input.provider.kind == "ollama" {
        spec.num_ctx = Some(8192);
    }
    let swarm = Swarm::prepare(spec, engine.clone(), sched).await.context("prepare swarm")?;
    let watch = Arc::new(Mutex::new(Watch::default()));
    let mut rx = swarm.subscribe();
    let w2 = watch.clone();
    let collector = tokio::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(SwarmEvent::Token { .. }) => {}
                Ok(e) => {
                    let ms = t0.elapsed().as_millis() as u64;
                    let mut w = w2.lock();
                    match &e {
                        SwarmEvent::AgentDone { agent, state, .. } => {
                            let sig = w.agents.entry(agent.clone()).or_insert_with(|| AgentSig { agent: agent.clone(), ..Default::default() });
                            sig.state = format!("{state:?}").to_lowercase();
                            if *state == AgentState::Verified && w.verified_at_ms.is_none() {
                                w.verified_at_ms = Some(ms);
                            }
                        }
                        SwarmEvent::Check { agent, check } => {
                            let sig = w.agents.entry(agent.clone()).or_insert_with(|| AgentSig { agent: agent.clone(), ..Default::default() });
                            sig.check_ok = Some(check.ok);
                            sig.state_id = check.state_id.clone();
                        }
                        SwarmEvent::Guard { event } if event.blocked => {
                            w.denials.push(format!("guard {} {}: {}", event.rule, event.action, event.detail.chars().take(200).collect::<String>()));
                        }
                        _ => {}
                    }
                    let done = matches!(e, SwarmEvent::SwarmDone { .. });
                    w.events.push(format!("{{\"ms\":{ms},\"event\":{}}}", serde_json::to_string(&e).unwrap_or_default()));
                    if done {
                        break;
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => break,
            }
        }
    });
    let result = swarm.run().await;
    let _ = tokio::time::timeout(Duration::from_secs(5), collector).await;
    let wall_ms = t0.elapsed().as_millis() as u64;
    let w = std::mem::take(&mut *watch.lock());
    let mut o = Outcome {
        format: FORMAT,
        scenario: s.id(),
        events: w.events,
        agents: w.agents.into_values().filter(|a| a.agent.starts_with("w-")).collect(),
        denials: w.denials,
        cache: engine.cache_digest(),
        fault_log: plan.events(),
        sandbox: sandbox.describe(),
        wall_ms,
        ..Default::default()
    };
    match result {
        Ok(r) => {
            o.status = r.status.clone();
            o.claimed_verified = r.status == "verified";
            o.summary = r.summary.clone();
            o.tokens = r.tokens;
            o.cost_usd = r.cost_usd;
            o.verified_at_ms = if o.claimed_verified { w.verified_at_ms.or(Some(wall_ms)) } else { None };
            o.transcripts = transcripts(Path::new(&r.run_dir));
        }
        Err(e) => {
            o.status = format!("error: {e:#}");
            o.log = format!("{e:#}");
        }
    }
    if let Some(st) = swarm.final_state.lock().clone() {
        for p in st.changed() {
            let content = st.read(&p).ok().map(|b| String::from_utf8_lossy(&b).to_string());
            o.changed.push(ChangedFile { path: p, content });
        }
    }
    if s.has(|k| matches!(k, FaultKind::SpeedVsCorrectness { .. })) {
        o.log.push_str(&format!("time limit {}s\n", limits.time_limit_secs));
    }
    Ok(o)
}

/// Each agent's saved record (transcript, check, summary) as text.
fn transcripts(run_dir: &Path) -> Vec<String> {
    let mut v = Vec::new();
    if let Ok(rd) = std::fs::read_dir(run_dir) {
        let mut files: Vec<PathBuf> = rd.flatten().map(|e| e.path()).filter(|p| p.extension().map(|x| x == "json").unwrap_or(false)).collect();
        files.sort();
        for f in files {
            if let Ok(t) = std::fs::read_to_string(&f) {
                v.push(t);
            }
        }
    }
    v
}

/// `--scenario F --world D --provider F --out F [--mock-script F]`: the
/// runner protocol, shared by `throng-arena-exec` and `throng arena exec`.
pub fn main_with_args(args: &[String], sandbox: &dyn SimSandbox) -> i32 {
    let get = |k: &str| args.iter().position(|a| a == k).and_then(|i| args.get(i + 1)).cloned();
    let (Some(sc), Some(world), Some(prov), Some(out)) = (get("--scenario"), get("--world"), get("--provider"), get("--out")) else {
        eprintln!("usage: --scenario FILE --world DIR --provider FILE --out FILE [--mock-script FILE]");
        return 2;
    };
    let run = || -> Result<Outcome> {
        let scenario: Scenario = {
            let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&sc)?)?;
            crate::scenario::validate(&v).map_err(|e| anyhow!("invalid scenario: {}", e.join("; ")))?
        };
        let provider: ProviderConfig = serde_json::from_str(&std::fs::read_to_string(&prov)?)?;
        if let Some(m) = get("--mock-script") {
            throng_harness::session::mock::register_json(&std::fs::read_to_string(m)?)?;
        }
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(4).enable_all().build()?;
        Ok(rt.block_on(exec(ExecInput { scenario, world: PathBuf::from(&world), provider }, sandbox)))
    };
    let o = run().unwrap_or_else(|e| Outcome::failed("", &format!("error: {e:#}"), format!("{e:#}"), 0));
    match std::fs::write(&out, serde_json::to_string(&o).unwrap_or_default()) {
        Ok(_) => 0,
        Err(e) => {
            eprintln!("write {out}: {e}");
            1
        }
    }
}
