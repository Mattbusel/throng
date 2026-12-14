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
//! * [`node`]: one tick (crond runs it; each tick exits).
//!
//! See docs/economy.md.

pub mod actions;
pub mod cli;
pub mod config;
pub mod connectors;
pub mod coordinator;
pub mod discovery;
pub mod http;
pub mod ledger;
pub mod node;
pub mod policy;
pub mod strategy;
pub mod util;
