//! `throng eval`: strategies ("arms") over benchmark suites under matched
//! budgets, with provenance-carrying results. See docs/eval.md.
//!
//! * `suite`    suite.toml and tasks.jsonl
//! * `checkers` answer extraction and scoring (the only reader of hidden tests)
//! * `python`   model code in a temp folder, inside a job that kills the tree
//! * `arms`     the `Arm` trait, the registry and `single`, `sc:k`, `bon:k`
//! * `agent`    `agent` and `sc-agent:k`: native-harness sessions with Python
//! * `cluster`  grouping final answers by mathematical equivalence
//! * `evidence` model-written scripts that throng executes itself
//! * `ladder`   `ladder[:turns]`: cheapest model first, throng checks every answer
//!   on the public tests and escalates on a failure; no verified answer, no answer
//! * `collective` the `refute:k`, `claims:k` and `collective:k` arms
//! * `runner`   arm x task x trial, resume, output files and result rows
//! * `formula` `fsamp:k` and `fsamp-eg:k`: formula search with and without e-graph dedupe
//! * `report`   summary.md from results.jsonl
//! * `heldout`  the lock on `split = "test"` suites
//! * `sweep`    one arm at several sizes: pass rate against spend

pub mod agent;
pub mod arms;
pub mod checkers;
pub mod cluster;
pub mod collective;
pub mod evidence;
pub mod failure;
pub mod formula;
pub mod heldout;
pub mod ladder;
pub mod python;
pub mod report;
pub mod runner;
pub mod suite;
pub mod sweep;

pub use arms::{arm, register_arm, Arm, ArmCtx, ArmOutput, Limits, ModelRef};
pub use checkers::Verdict;
pub use runner::{rescore, run, RunConfig, RunReport};
pub use suite::{Checker, Split, Suite, Task};
pub use sweep::{sweep, SweepConfig, SweepReport};
