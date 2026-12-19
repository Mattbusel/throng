//! Events the harness emits while a swarm runs (UI, CLI and logs consume them).

use crate::bus::BusMessage;
use crate::guard::GuardEvent;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum AgentState {
    Queued,
    Thinking,
    Tool,
    Checking,
    Verified,
    Failed,
    Blocked,
    Done,
    Stopped,
}

impl AgentState {
    pub fn code(self) -> u8 {
        match self {
            AgentState::Queued => 0,
            AgentState::Thinking => 1,
            AgentState::Tool => 2,
            AgentState::Checking => 3,
            AgentState::Verified => 4,
            AgentState::Failed => 5,
            AgentState::Blocked => 6,
            AgentState::Done => 7,
            AgentState::Stopped => 8,
        }
    }
    pub fn is_terminal(self) -> bool {
        matches!(self, AgentState::Verified | AgentState::Failed | AgentState::Done | AgentState::Stopped)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UnitBrief {
    pub unit: String,
    pub ok: bool,
    pub exit_code: i32,
    pub passed: u32,
    pub failed: u32,
    pub cached: bool,
    pub ran_for: String,
    pub ran_at_ms: u64,
    pub failing: Vec<String>,
    pub flaky: Vec<String>,
    pub output_tail: String,
    /// The unit hit the engine's time limit: its result is a timeout, not a
    /// test outcome.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub timed_out: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CheckBrief {
    pub profile: String,
    pub ok: bool,
    pub outcome: String,
    pub summary: String,
    pub wait_ms: u64,
    pub state_id: String,
    pub units: Vec<UnitBrief>,
    /// Result of each gate profile beyond the main check.
    #[serde(default)]
    pub gates: Vec<throng_engine::gate::GateResult>,
}

impl CheckBrief {
    pub fn from(r: &throng_engine::CheckResult, agent: &str) -> CheckBrief {
        CheckBrief {
            profile: r.profile.clone(),
            ok: r.ok,
            outcome: r.outcome.label().to_string(),
            summary: r.summary.clone(),
            wait_ms: r.wait_ms,
            state_id: r.state_id.clone(),
            gates: Vec::new(),
            units: r
                .units
                .iter()
                .map(|u| {
                    let c = u.counts.clone().unwrap_or_default();
                    let tail: String = {
                        let lines: Vec<&str> = u.output.lines().collect();
                        let n = lines.len();
                        lines[n.saturating_sub(if u.ok { 6 } else { 40 })..].join("\n")
                    };
                    UnitBrief {
                        unit: u.unit.clone(),
                        ok: u.ok,
                        exit_code: u.exit_code,
                        passed: c.passed,
                        failed: c.failed,
                        cached: u.ran_for != agent || matches!(r.outcome, throng_engine::Outcome::Hit | throng_engine::Outcome::RemoteHit),
                        ran_for: u.ran_for.clone(),
                        ran_at_ms: u.ran_at_ms,
                        failing: u.failing.iter().take(50).cloned().collect(),
                        flaky: u.flaky.clone(),
                        output_tail: tail,
                        timed_out: r.timed_out.contains(&u.unit),
                    }
                })
                .collect(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SwarmEvent {
    SwarmStarted {
        swarm: String,
        goal: String,
        pattern: String,
        agents: usize,
        repo: String,
        provider: String,
        model: String,
    },
    AgentSpawned {
        agent: String,
        idx: usize,
        role: String,
        task: String,
    },
    AgentState {
        agent: String,
        state: AgentState,
        detail: String,
    },
    Token {
        agent: String,
        text: String,
    },
    ToolCall {
        agent: String,
        call_id: String,
        name: String,
        args: String,
    },
    ToolResult {
        agent: String,
        call_id: String,
        name: String,
        ok: bool,
        preview: String,
        diff: Option<String>,
    },
    Check {
        agent: String,
        check: CheckBrief,
    },
    Guard {
        event: GuardEvent,
    },
    Bus {
        message: BusMessage,
    },
    AgentDone {
        agent: String,
        state: AgentState,
        summary: String,
        files_changed: usize,
        added: usize,
        removed: usize,
        steps: usize,
        tokens: u64,
    },
    Merge {
        agents: Vec<String>,
        ok: bool,
        detail: String,
    },
    /// An agent asked the user to install a tool.
    ToolRequested {
        agent: String,
        name: String,
        why: String,
        install: String,
        votes: usize,
    },
    /// An agent (or the reflector) wrote lessons into the project's knowledge base.
    Learned {
        agent: String,
        lessons: Vec<String>,
        added: usize,
    },
    /// An agent's transcript was compacted to fit the model's context window.
    Compacted {
        agent: String,
        before_chars: usize,
        after_chars: usize,
    },
    Log {
        level: String,
        text: String,
    },
    /// Swarm-level prompt-cache metrics, emitted when the swarm finishes.
    /// `prefix_cache_hit_ratio` = cache_read / (input + cache_read), over all agents.
    /// Solve: the candidate x test selection matrix. `matrix[c][t]` is whether
    /// candidate `c` passed test `t`; `scores` are human-readable per candidate.
    Selection {
        swarm: String,
        candidates: Vec<String>,
        tests: Vec<String>,
        matrix: Vec<Vec<bool>>,
        scores: Vec<String>,
        selected: Option<String>,
    },
    Metrics {
        swarm: String,
        input_tokens: u64,
        cache_read_tokens: u64,
        prefix_cache_hit_ratio: f64,
    },
    SwarmDone {
        swarm: String,
        status: String,
        winner: Option<String>,
        branch: Option<String>,
        summary: String,
        verified: Option<CheckBrief>,
        wall_ms: u64,
    },
}
