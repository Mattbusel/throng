//! Convergers: a computational entity above agents.
//!
//! AI reasons. Agents execute. Convergers construct and evolve counterfactual
//! realities toward which agent execution converges.
//!
//! An agent receives a task and has tools to execute it. A Converger
//! receives an immutable terminal objective and has primitives for building
//! realities in which that objective already holds: [`reality`] (observed,
//! terminal and counterfactual realities, causal variables and
//! dependencies, experiments, evidence, the convergence distance), the
//! [`ledger`] that persists them, the [`world`] it measures and forks, a
//! [`reasoner`] (any model; Claude Haiku by default) that proposes them, and
//! [`delegate`]s (ordinary throng agents) that carry out its experiments.
//! [`runtime`] runs the loop and enforces its invariants.
//!
//! The model is interchangeable and holds no state: every belief lives in
//! Rust data, every claim about the world is a probe the runtime executes,
//! and every prediction is scored against an observation.

pub mod delegate;
pub mod ledger;
pub mod reality;
pub mod reasoner;
pub mod runtime;
pub mod world;

pub use runtime::{Config, Converger};
