//! agentguard: a static (no-LLM) security scanner for repositories that use
//! AI coding agents.
//!
//! The binary is a thin wrapper around [`cli::run`]; the library surface is
//! exposed so integration tests (and embedders) can drive scans directly.

pub mod cli;
pub mod config;
pub mod finding;
pub mod git;
pub mod registry;
pub mod report;
pub mod rules;
pub mod scan;
pub mod secrets;
pub mod text;

/// Version string baked in from Cargo.toml.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Placeholder project URL used for SARIF `informationUri` / `helpUri`.
/// Change this when the repository gets its permanent home.
pub const PROJECT_URL: &str = "https://github.com/OWNER/agentguard";
