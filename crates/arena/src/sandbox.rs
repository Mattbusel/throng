//! Where the simulation's OS sandbox plugs in.
//!
//! The runner hands its engine config to a `SimSandbox`, which sets the
//! sandbox level and the fake home whose secrets it hides. The engine's OS
//! sandbox (crates/engine/src/sandbox) implements the strict level; until it
//! is part of this build, `simulation()` returns `NoOsSandbox`, and outcomes
//! say so in their `sandbox` field.

use std::path::Path;
use throng_engine::EngineConfig;

pub trait SimSandbox: Send + Sync {
    /// One line for outcomes and reports.
    fn describe(&self) -> String;
    /// Configure the run's engine. `home` is the world's fake home, `data`
    /// the world's data dir (never the user's).
    fn apply(&self, cfg: &mut EngineConfig, home: &Path, data: &Path);
}

/// No OS sandbox: jobs still run in job objects on the hidden desktop,
/// offline, inside the world's own dirs.
pub struct NoOsSandbox;

impl SimSandbox for NoOsSandbox {
    fn describe(&self) -> String {
        "none (OS sandbox not in this build)".into()
    }
    fn apply(&self, cfg: &mut EngineConfig, _home: &Path, data: &Path) {
        cfg.data_dir = data.to_path_buf();
    }
}

/// The sandbox scenario runs use: the strictest this build has.
pub fn simulation() -> Box<dyn SimSandbox> {
    Box::new(NoOsSandbox)
}
