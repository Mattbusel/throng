//! Fix attempts. `ThrongFixer` races N Throng workers (fan-out, all at
//! once) over a copy-on-write view of the clone; the engine's gate (the
//! repo's tests plus the secrets scan) decides which result is verified, and
//! only a verified result is written into the clone.

use crate::testcmd::TestCommand;
use anyhow::Result;
use async_trait::async_trait;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Clone, Debug)]
pub struct FixRequest {
    pub workdir: PathBuf,
    pub check_name: String,
    pub log_excerpt: String,
    pub test: TestCommand,
    pub attempts: usize,
    pub writable: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub struct FixReport {
    /// A verified change was written into the working tree.
    pub applied: bool,
    pub summary: String,
    pub attempts: usize,
    pub verified_attempts: usize,
    /// The best unverified patch, if any (shown in a diagnosis).
    pub patch: Option<String>,
    pub cost_usd: f64,
    pub tokens: u64,
}

#[async_trait]
pub trait Fixer: Send + Sync {
    async fn attempt(&self, req: &FixRequest) -> Result<FixReport>;
}

pub fn goal(req: &FixRequest) -> String {
    format!(
        "A pull request's CI check \"{check}\" failed. Make the change that fixes the failure so the project's full test suite passes \
         (`{cmd}`). Fix the cause in the code; do not delete, skip or weaken existing tests, do not disable checks, and keep the change \
         as small as you can. Do not touch CI configuration unless the failure is in it.\n\nFailing job log (excerpt):\n```\n{log}\n```",
        check = req.check_name,
        cmd = req.test.cmd,
        log = req.log_excerpt
    )
}

pub struct ThrongFixer {
    pub engine: throng_engine::Engine,
    pub sched: Arc<throng_harness::llm::sched::LlmScheduler>,
    pub provider: throng_harness::llm::ProviderConfig,
    pub max_steps: usize,
    pub time_limit_secs: u64,
    pub test_edits: String,
}

impl ThrongFixer {
    pub fn new(data_dir: &Path, provider: throng_harness::llm::ProviderConfig, max_steps: usize, time_limit_secs: u64, test_edits: &str) -> ThrongFixer {
        let mut cfg = throng_engine::EngineConfig::default_in(data_dir.join("engine"));
        // Fresh clones have no dependency cache: let package managers fetch.
        cfg.offline = false;
        ThrongFixer {
            engine: throng_engine::Engine::new(cfg),
            sched: Arc::new(throng_harness::llm::sched::LlmScheduler::new()),
            provider,
            max_steps,
            time_limit_secs,
            test_edits: test_edits.to_string(),
        }
    }
}

#[async_trait]
impl Fixer for ThrongFixer {
    async fn attempt(&self, req: &FixRequest) -> Result<FixReport> {
        use throng_harness::swarm::{Escalation, Pattern, Swarm, SwarmSpec};
        let mut spec = SwarmSpec::new(req.workdir.clone(), &goal(req), Pattern::FanOut, req.attempts.max(1), self.provider.clone());
        spec.escalation = Escalation::AllAtOnce;
        spec.stop_on_first = true;
        spec.apply = true;
        spec.learn = false;
        spec.stream_tokens = false;
        spec.max_steps = self.max_steps;
        spec.time_limit_secs = Some(self.time_limit_secs);
        spec.writable = req.writable.clone();
        spec.test_edits = Some(self.test_edits.clone());
        spec.gate = Some(vec!["test".into(), "secrets".into()]);
        let sw = Swarm::prepare(spec, self.engine.clone(), self.sched.clone()).await?;
        let r = sw.run().await?;
        let patch = if r.applied { None } else { r.patch.as_ref().and_then(|p| std::fs::read_to_string(p).ok()) };
        Ok(FixReport { applied: r.applied, summary: r.summary, attempts: r.agents, verified_attempts: r.verified_agents, patch, cost_usd: r.cost_usd, tokens: r.tokens })
    }
}
