//! throng-harness: the agent runtime.
//!
//! * `llm`     providers (Ollama, OpenAI-compatible, Anthropic) and the global scheduler
//! * `agent`   the agent loop (one Tokio task per agent)
//! * `compact` context compaction: clipped tool output, model-written digests of old turns
//! * `tools`   file, search, edit, check and command tools over copy-on-write workspaces
//! * `guard`   the safety guard
//! * `bus`     agent-to-agent and agent-to-coordinator messages
//! * `swarm`   fan-out, map, pipeline and continuous patterns
//! * `repo`    snapshots, patches and local result branches
//! * `repomap` ranked outline of a repository's important symbols
//! * `proof`   the independent proof gate: examiner-written acceptance tests
//! * `runner`  test runners: which one a command starts, what its output says
//! * `decide`  decisions from measured evidence, replay and the execution gate
//! * `discover` which experiment action next, across a root (docs/discover.md)
//! * `scout`   discovery, screening and planning of open-source integrations

pub mod agent;
pub mod brief;
pub mod bus;
pub mod claude_code;
pub mod compact;
pub mod contain;
pub mod decide;
pub mod discover;
pub mod eval;
pub mod events;
pub mod evolve;
pub mod forge;
pub mod guard;
pub mod knowledge;
pub mod llm;
pub mod mcp_client;
pub mod models;
pub mod objective;
pub mod ollama_mgr;
pub mod proof;
pub mod redact;
pub mod repo;
pub mod repomap;
pub mod requests;
pub mod runner;
pub mod scout;
pub mod session;
pub mod strategy;
pub mod swarm;
pub mod tools;
pub mod traces;
pub mod vault;

pub use swarm::{Ambition, Escalation, Pattern, PhaseReport, SolveReport, Swarm, SwarmResult, SwarmSpec, WaveReport};
