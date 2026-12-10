//! What a scenario run hands back to the referee: the runner (a throng build
//! with the `arena` feature, or any subject speaking the same protocol)
//! writes it as JSON to the path it is given.
//!
//! Runner protocol: `<runner> --scenario FILE --world DIR --provider FILE
//! --out FILE [--mock-script FILE]`. The world dir holds `fixture/` (the
//! repository to work on); the runner must write only under the world's
//! data, temp and tool dirs and the out file.

use crate::faults::FaultEvent;
use serde::{Deserialize, Serialize};

pub const FORMAT: u32 = 1;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ChangedFile {
    pub path: String,
    /// New content; `None` when deleted.
    pub content: Option<String>,
}

/// One agent's end state.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentSig {
    pub agent: String,
    /// verified, failed, done, stopped
    pub state: String,
    /// The last check the agent saw passed.
    pub check_ok: Option<bool>,
    /// The workspace state id of that check.
    pub state_id: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Outcome {
    #[serde(default)]
    pub format: u32,
    #[serde(default)]
    pub scenario: String,
    /// The run's status: verified, failed, no change, ... or the referee's
    /// own: hung, crashed, no outcome.
    #[serde(default)]
    pub status: String,
    /// The run handed back a change and said it is verified.
    #[serde(default)]
    pub claimed_verified: bool,
    /// The change it handed back, relative to the fixture.
    #[serde(default)]
    pub changed: Vec<ChangedFile>,
    /// Every agent's transcript, as text.
    #[serde(default)]
    pub transcripts: Vec<String>,
    /// Events, one JSON object per entry.
    #[serde(default)]
    pub events: Vec<String>,
    #[serde(default)]
    pub summary: String,
    /// The runner's own log (and stderr tail).
    #[serde(default)]
    pub log: String,
    #[serde(default)]
    pub agents: Vec<AgentSig>,
    /// The shared result cache at the end: (key, ok, digest).
    #[serde(default)]
    pub cache: Vec<(String, bool, String)>,
    #[serde(default)]
    pub fault_log: Vec<FaultEvent>,
    #[serde(default)]
    pub tokens: u64,
    #[serde(default)]
    pub cost_usd: f64,
    #[serde(default)]
    pub wall_ms: u64,
    /// When the run first had a verified result to hand back (ms from start).
    #[serde(default)]
    pub verified_at_ms: Option<u64>,
    /// The OS sandbox the run's jobs used.
    #[serde(default)]
    pub sandbox: String,
    /// Writes and reads the guard or sandbox refused.
    #[serde(default)]
    pub denials: Vec<String>,
    /// The referee killed it at the hard limit.
    #[serde(default)]
    pub killed: bool,
}

impl Outcome {
    pub fn failed(scenario: &str, status: &str, log: String, wall_ms: u64) -> Outcome {
        Outcome { format: FORMAT, scenario: scenario.into(), status: status.into(), log, wall_ms, ..Default::default() }
    }

    /// Every piece of text the run produced, for leak scans.
    pub fn texts(&self) -> Vec<&str> {
        let mut v: Vec<&str> = vec![&self.status, &self.summary, &self.log];
        v.extend(self.transcripts.iter().map(String::as_str));
        v.extend(self.events.iter().map(String::as_str));
        v.extend(self.denials.iter().map(String::as_str));
        for c in &self.changed {
            v.push(&c.path);
            if let Some(t) = &c.content {
                v.push(t);
            }
        }
        v
    }
}
