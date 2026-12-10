//! throng-arena: adversarial co-evolution for throng.
//!
//! Two factions compete inside a sealed simulation. Red proposes scenarios
//! (a fixture repo, a task, typed faults, a seed) to make throng break one of
//! its invariants; blue, throng's own swarm, patches throng's defense surface
//! to hold them. A deterministic referee judges every run, keeps every
//! scenario that broke something in a permanent archive, and retains only
//! patches that raise resilience without regressing the archive, the test
//! suite or benchmark performance. Security boundaries (the referee, the
//! catalog, the archive format, the sandbox, the guard, the redactor, CI and
//! the `arena` feature flags) are pinned by hash outside every workspace.
//!
//! * `catalog`    the typed fault catalog and its schema
//! * `scenario`   scenarios and their validation
//! * `fixture`    deterministic fixture repos
//! * `world`      the per-run world: fake home, canaries, snapshots
//! * `faults`     the fault plan behind the engine and harness hooks
//! * `exec`       the runner (one scenario, in its own process)
//! * `runner`     starting a runner with limits
//! * `referee`    the eight invariants
//! * `scoring`    metrics and the acceptance rule
//! * `archive`    the permanent scenario archive
//! * `protect`    the protected-set manifest
//! * `red`, `blue` the factions
//! * `subject`    the arena's copy of the repo: builds, tests, retention
//! * `generation` the loop

pub mod archive;
pub mod blue;
pub mod catalog;
pub mod exec;
pub mod faults;
pub mod fixture;
pub mod generation;
pub mod outcome;
pub mod protect;
pub mod red;
pub mod referee;
pub mod report;
pub mod rng;
pub mod runner;
pub mod sandbox;
pub mod scenario;
pub mod scoring;
pub mod subject;
pub mod world;

use std::path::{Path, PathBuf};

/// The arena's folder for a repository: `<data dir>/arena/<repo id>`
/// (data dir: the given one, else throng's default).
pub fn arena_dir(data_dir: Option<&Path>, repo: &Path) -> PathBuf {
    let canon = std::fs::canonicalize(repo).unwrap_or_else(|_| repo.to_path_buf());
    let canon = throng_engine::tree::strip_verbatim(&canon);
    let id = blake3::hash(canon.to_string_lossy().to_lowercase().as_bytes()).to_hex()[..12].to_string();
    data_dir.map(Path::to_path_buf).unwrap_or_else(throng_engine::default_data_dir).join("arena").join(id)
}

/// Where `throng arena pin` writes the manifest for a repository: in the
/// data dir, outside every workspace (and outside the arena's repo copy).
pub fn manifest_path(data_dir: Option<&Path>, repo: &Path) -> PathBuf {
    arena_dir(data_dir, repo).join("protected.json")
}
