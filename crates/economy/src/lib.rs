//! throng Economic Node: an always-on node whose only success metric is
//! realized net earnings, read from real payment sources.
//!
//! * [`ledger`]: the hash-chained earnings ledger (the only score).
//! * [`connectors`]: read-only Stripe, x402-on-Base, Apify, fixed-cost and
//!   model-spend connectors that feed it.
//! * [`discovery`]: existing demand with a payment path, validated with
//!   evidence before any work.
//! * [`policy`] and [`actions`]: the policy engine (pre-authorized limits and
//!   hard forbids, no human gate) and the hash-chained actions log;
//!   [`actions::Cleared`] is the only way an action reaches a worker.
//! * [`strategy`]: budgets, kill and scale rules driven by the ledger.
//! * [`coordinator`]: the narrow interface to throng's router coordinator.
//! * [`executor`]: runs cleared jobs on throng's router and feeds the
//!   outcomes back; outward side effects only through the policy gate.
//! * [`node`]: one tick (crond runs it; each tick exits).
//! * [`toolbox`]: the container userland (Python, Node, Rust, Chromium) for
//!   services, capabilities and the browser; [`capabilities`]: the library
//!   of tools the node develops, verifies, measures and rolls back;
//!   [`owner`]: the owner-actions queue; [`broker`]: the credential broker.
//!
//! See docs/economy.md.

pub mod actions;
pub mod broker;
pub mod capabilities;
pub mod cli;
pub mod config;
pub mod connectors;
pub mod coordinator;
pub mod discovery;
pub mod effectors;
pub mod executor;
pub mod http;
pub mod ledger;
pub mod node;
pub mod owner;
pub mod policy;
pub mod runner;
pub mod spend;
pub mod strategy;
pub mod toolbox;
pub mod util;
