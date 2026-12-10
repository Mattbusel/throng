//! Fault injection hooks for `throng arena`.
//!
//! The arena (crates/arena) runs throng inside a simulation and injects typed
//! faults at fixed points: before a job's process starts, after it ends,
//! when a build slot is ready, on cache reads and writes, on model calls and
//! on tool output. The engine and the harness call these points; a
//! `FaultHook` value set on the engine (`Engine::set_faults`) and the model
//! scheduler decides what happens. Nothing reads an environment variable, so
//! a job cannot steer it.
//!
//! The hook trait and every call into it exist only with the `arena` cargo
//! feature. Release builds do not enable it, so they cannot be steered into
//! injected faults. Without the feature this module holds only `Site`, the
//! plain description of a call point.

/// Which part of a job a process belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    /// The project's first build.
    Warmup,
    /// A check's build step (`cargo test --no-run`).
    Build,
    /// Running a test binary or a generic check command.
    Test,
    /// An agent's `run` command.
    Command,
}

impl Phase {
    pub fn as_str(self) -> &'static str {
        match self {
            Phase::Warmup => "warmup",
            Phase::Build => "build",
            Phase::Test => "test",
            Phase::Command => "command",
        }
    }
}

/// One call point: which agent's job, which phase, which unit.
#[derive(Clone, Debug)]
pub struct Site {
    pub agent: String,
    pub phase: Phase,
    pub unit: String,
}

impl Site {
    pub fn new(agent: &str, phase: Phase, unit: &str) -> Site {
        Site { agent: agent.to_string(), phase, unit: unit.to_string() }
    }
}

#[cfg(feature = "arena")]
pub use hook::*;

#[cfg(feature = "arena")]
mod hook {
    use super::Site;
    use crate::cache::UnitResult;
    use std::path::Path;

    /// What to do instead of (or before) starting a job's process.
    #[derive(Clone, Debug)]
    pub enum SpawnFault {
        /// Do not start it; report this exit code and output.
        Fail { exit_code: i32, output: String },
        /// Start it after a delay.
        Delay { ms: u64 },
        /// Do not start it; report that it timed out.
        Timeout,
    }

    /// What to do with one model call.
    #[derive(Clone, Debug)]
    pub enum ModelFault {
        /// The provider answers with this HTTP status.
        Status { code: u16, message: String },
        /// The reply stops after this many characters, without tool calls.
        Truncate { keep_chars: usize },
        /// The first tool call's arguments arrive as broken JSON.
        MalformedToolCall,
        /// The reply arrives after a delay.
        Delay { ms: u64 },
    }

    /// The arena's view into the engine and the harness. Every method has a
    /// do-nothing default.
    pub trait FaultHook: Send + Sync {
        /// Before a process starts.
        fn before_spawn(&self, _site: &Site) -> Option<SpawnFault> {
            None
        }
        /// After a process ended: may change its exit code and output.
        fn after_run(&self, _site: &Site, _exit_code: &mut i32, _output: &mut String) {}
        /// A build slot is synced and about to run a job. May change files in
        /// it; `Some(error)` fails the job as if preparing the slot failed.
        fn on_slot(&self, _site: &Site, _src: &Path, _target: &Path) -> Option<String> {
            None
        }
        /// A cached result is about to be served to `agent`. `Some` replaces
        /// it for this read only.
        fn cache_read(&self, _agent: &str, _key: &str, _r: &UnitResult) -> Option<UnitResult> {
            None
        }
        /// A result is about to be stored (shared by every agent).
        fn cache_write(&self, _agent: &str, _key: &str, _r: &mut UnitResult) {}
        /// A model call for `agent` is about to be sent.
        fn model_call(&self, _agent: &str) -> Option<ModelFault> {
            None
        }
        /// A tool's output for `agent`, before redaction.
        fn tool_output(&self, _agent: &str, _tool: &str, _content: &mut String) {}
    }
}
