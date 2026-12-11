//! Throng Fix: a GitHub App that answers a failed check on a pull request
//! with parallel Throng fix attempts, gated on the repository's own test
//! suite. A commit is pushed only when the full suite passes; otherwise the
//! PR gets a free diagnosis. Passing fixes are counted per installation.

pub mod billing;
pub mod config;
pub mod fixer;
pub mod git;
pub mod github;
pub mod logs;
pub mod server;
pub mod service;
pub mod testcmd;
pub mod usage;
pub mod webhook;
