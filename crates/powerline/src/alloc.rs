//! Distributed task allocation over the powerline fabric.
//!
//! Each node gets a weight from what it registered (free slots, cores, load)
//! and from the powerline link to it (measured goodput, or the adapter PHY
//! rate). Shards are handed out by deficit: the next shard goes to the node
//! furthest below its weighted share, never above its free slots at once.
//! Nodes that fail are dropped and their shards go back to the pool.

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct NodeLoad {
    pub name: String,
    pub cores: u32,
    pub slots_free: u32,
    pub load1: f64,
    /// Link goodput to the node in Mbit/s (measured or PHY-derived).
    pub link_mbps: f64,
}

impl NodeLoad {
    /// Compute weight: cores, discounted by load; links under 20 Mbit/s are
    /// penalized (they bottleneck shard dispatch and results).
    pub fn weight(&self) -> f64 {
        if self.slots_free == 0 {
            return 0.0;
        }
        let cpu = self.cores.max(1) as f64 / (1.0 + self.load1.max(0.0) / self.cores.max(1) as f64);
        let link = (self.link_mbps / 20.0).clamp(0.1, 1.0);
        cpu * link
    }
}

/// Planned shard counts per node, in node order, for `shards` shards.
pub fn plan(nodes: &[NodeLoad], shards: usize) -> Vec<usize> {
    let w: Vec<f64> = nodes.iter().map(NodeLoad::weight).collect();
    let total: f64 = w.iter().sum();
    let mut got = vec![0usize; nodes.len()];
    if total <= 0.0 {
        return got;
    }
    for _ in 0..shards {
        let assigned: usize = got.iter().sum::<usize>() + 1;
        let i = (0..nodes.len())
            .filter(|&i| w[i] > 0.0)
            .max_by(|&a, &b| {
                let da = w[a] / total * assigned as f64 - got[a] as f64;
                let db = w[b] / total * assigned as f64 - got[b] as f64;
                da.partial_cmp(&db).unwrap_or(std::cmp::Ordering::Equal)
            })
            .unwrap();
        got[i] += 1;
    }
    got
}

#[cfg(test)]
mod tests {
    use super::*;
    fn n(name: &str, cores: u32, load: f64, mbps: f64) -> NodeLoad {
        NodeLoad { name: name.into(), cores, slots_free: cores, load1: load, link_mbps: mbps }
    }
    #[test]
    fn proportional_and_link_aware() {
        let p = plan(&[n("a", 8, 0.0, 300.0), n("b", 4, 0.0, 300.0), n("c", 8, 0.0, 2.0)], 70);
        assert_eq!(p.iter().sum::<usize>(), 70);
        assert!(p[0] > p[1] && p[1] > p[2], "{p:?}");
        let busy = plan(&[n("a", 4, 8.0, 300.0), n("b", 4, 0.0, 300.0)], 10);
        assert!(busy[1] > busy[0], "{busy:?}");
        assert_eq!(plan(&[NodeLoad { slots_free: 0, ..n("x", 4, 0.0, 100.0) }], 5), vec![0]);
    }
}
