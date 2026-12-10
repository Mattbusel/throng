//! Message bus: agents post findings to each other and to the coordinator.

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct BusMessage {
    pub seq: u64,
    pub ts_ms: u64,
    pub from: String,
    /// "all", "coordinator", or an agent id.
    pub to: String,
    pub text: String,
}

#[derive(Default)]
pub struct Bus {
    log: Mutex<Vec<BusMessage>>,
    cursors: Mutex<HashMap<String, usize>>,
}

impl Bus {
    pub fn post(&self, from: &str, to: &str, text: &str) -> BusMessage {
        let mut log = self.log.lock();
        let m = BusMessage {
            seq: log.len() as u64 + 1,
            ts_ms: SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0),
            from: from.to_string(),
            to: if to.is_empty() { "all".into() } else { to.to_string() },
            text: text.chars().take(2000).collect(),
        };
        log.push(m.clone());
        m
    }

    /// Unread messages for `agent` (broadcasts and direct), advancing its cursor.
    pub fn inbox(&self, agent: &str) -> Vec<BusMessage> {
        let log = self.log.lock();
        let mut cur = self.cursors.lock();
        let start = *cur.get(agent).unwrap_or(&0);
        let out: Vec<BusMessage> = log[start..].iter().filter(|m| m.from != agent && (m.to == "all" || m.to == agent)).cloned().collect();
        cur.insert(agent.to_string(), log.len());
        out
    }

    pub fn for_coordinator(&self) -> Vec<BusMessage> {
        self.inbox("coordinator")
    }

    pub fn all(&self) -> Vec<BusMessage> {
        self.log.lock().clone()
    }

    pub fn len(&self) -> usize {
        self.log.lock().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routing_and_cursors() {
        let b = Bus::default();
        b.post("a1", "all", "found the bug in parser.rs");
        b.post("a2", "a1", "thanks");
        b.post("a3", "coordinator", "done with item 3");
        assert_eq!(b.inbox("a1").len(), 1);
        assert_eq!(b.inbox("a1").len(), 0);
        assert_eq!(b.inbox("a2").len(), 1);
        assert_eq!(b.for_coordinator().len(), 2);
    }
}
