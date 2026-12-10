//! Where the simulation's OS sandbox plugs in.
//!
//! The runner hands its engine config to a `SimSandbox`, which sets the
//! sandbox level and the fake home whose secrets it hides. Scenario runs use
//! the engine's OS sandbox (crates/engine/src/sandbox) at its strict level,
//! with the world's own data dir (so no label ever lands on the user's
//! files) and the world's fake home.

use std::path::Path;
use throng_engine::sandbox::Level;
use throng_engine::EngineConfig;

pub trait SimSandbox: Send + Sync {
    /// One line for outcomes and reports.
    fn describe(&self) -> String;
    /// Configure the run's engine. `home` is the world's fake home, `data`
    /// the world's data dir (never the user's).
    fn apply(&self, cfg: &mut EngineConfig, home: &Path, data: &Path);
}

/// The engine's OS sandbox at a fixed level.
pub struct EngineSandbox {
    pub level: Level,
}

impl SimSandbox for EngineSandbox {
    fn describe(&self) -> String {
        throng_engine::sandbox::summary(self.level, true)
    }
    fn apply(&self, cfg: &mut EngineConfig, home: &Path, data: &Path) {
        cfg.data_dir = data.to_path_buf();
        cfg.sandbox = Some(self.level);
        cfg.sandbox_home = Some(home.to_path_buf());
    }
}

/// The sandbox scenario runs use: strict.
pub fn simulation() -> Box<dyn SimSandbox> {
    Box::new(EngineSandbox { level: Level::Strict })
}

/// The name of the hidden job desktop arena processes use, so the sandbox's
/// low-integrity desktop is the arena's own, never one other throng
/// processes share.
pub const JOB_DESKTOP: &str = "throng-arena-jobs";
