//! Core lane allocation.
//!
//! Given the running jobs and their priorities, decide which logical
//! processors each job's process tree may run on. Work is handed out in whole
//! physical cores (both SMT threads together) so jobs do not fight over a
//! core's shared execution units. When blocking and speculative work coexist,
//! blocking jobs share the performance cores and speculative jobs are pushed
//! to the efficiency cores; the allocation is re-applied live every time a job
//! starts, finishes or is promoted.

use crate::cpu::Topology;
use crate::Priority;
use std::collections::{BTreeMap, HashMap};

/// Physical cores as groups of lane indices, fastest cores first.
pub fn core_groups(topo: &Topology) -> Vec<(bool, Vec<usize>)> {
    let mut by_core: BTreeMap<u32, (bool, u8, Vec<usize>)> = BTreeMap::new();
    for l in &topo.lanes {
        let e = by_core.entry(l.core).or_insert((l.perf, l.class, Vec::new()));
        e.2.push(l.index);
    }
    let mut groups: Vec<(u32, bool, u8, Vec<usize>)> = by_core.into_iter().map(|(c, (p, cl, v))| (c, p, cl, v)).collect();
    groups.sort_by_key(|g| (std::cmp::Reverse(g.2), g.0));
    groups.into_iter().map(|g| (g.1, g.3)).collect()
}

fn spread(groups: &[&Vec<usize>], jobs: &[u64], out: &mut HashMap<u64, Vec<usize>>) {
    if jobs.is_empty() || groups.is_empty() {
        return;
    }
    if jobs.len() <= groups.len() {
        for (i, g) in groups.iter().enumerate() {
            out.entry(jobs[i % jobs.len()]).or_default().extend(g.iter().copied());
        }
    } else {
        // More jobs than cores: jobs share cores round-robin.
        for (i, j) in jobs.iter().enumerate() {
            out.entry(*j).or_default().extend(groups[i % groups.len()].iter().copied());
        }
    }
}

/// `jobs` must be in dispatch order (oldest first).
pub fn allocate(topo: &Topology, jobs: &[(u64, Priority)]) -> HashMap<u64, Vec<usize>> {
    let mut out: HashMap<u64, Vec<usize>> = HashMap::new();
    if jobs.is_empty() {
        return out;
    }
    let groups = core_groups(topo);
    let blocking: Vec<u64> = jobs.iter().filter(|j| j.1 == Priority::Blocking).map(|j| j.0).collect();
    let spec: Vec<u64> = jobs.iter().filter(|j| j.1 != Priority::Blocking).map(|j| j.0).collect();
    let all: Vec<&Vec<usize>> = groups.iter().map(|g| &g.1).collect();
    if blocking.is_empty() {
        spread(&all, &spec, &mut out);
    } else if spec.is_empty() {
        spread(&all, &blocking, &mut out);
    } else {
        let mut fast: Vec<&Vec<usize>> = groups.iter().filter(|g| g.0).map(|g| &g.1).collect();
        let mut slow: Vec<&Vec<usize>> = groups.iter().filter(|g| !g.0).map(|g| &g.1).collect();
        if slow.is_empty() {
            // Homogeneous CPU: reserve an eighth of the cores for speculation.
            let reserve = (fast.len() / 8).max(1).min(fast.len().saturating_sub(1)).max(1);
            let cut = fast.len().saturating_sub(reserve);
            slow = fast.split_off(cut);
            if fast.is_empty() {
                fast = slow.clone();
            }
        }
        spread(&fast, &blocking, &mut out);
        spread(&slow, &spec, &mut out);
    }
    for v in out.values_mut() {
        v.sort_unstable();
        v.dedup();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cpu::{Lane, Topology};

    fn hybrid() -> Topology {
        // 8 P-cores with 2 threads (class 1), 8 E-cores (class 0) like an i7-13700.
        let mut lanes = Vec::new();
        for c in 0..8u32 {
            lanes.push(Lane { index: (c * 2) as usize, core: c, class: 1, perf: true, sibling: false });
            lanes.push(Lane { index: (c * 2 + 1) as usize, core: c, class: 1, perf: true, sibling: true });
        }
        for e in 0..8u32 {
            lanes.push(Lane { index: 16 + e as usize, core: 8 + e, class: 0, perf: false, sibling: false });
        }
        Topology { fast_first: (0..24).collect(), lanes }
    }

    #[test]
    fn blocking_gets_p_cores_speculative_gets_e_cores() {
        let t = hybrid();
        let a = allocate(&t, &[(1, Priority::Speculative), (2, Priority::Blocking)]);
        assert!(a[&2].iter().all(|&i| i < 16), "blocking on P-cores: {:?}", a[&2]);
        assert!(a[&1].iter().all(|&i| i >= 16), "speculative on E-cores: {:?}", a[&1]);
        assert_eq!(a[&2].len(), 16);
    }

    #[test]
    fn lone_job_gets_every_lane() {
        let t = hybrid();
        let a = allocate(&t, &[(7, Priority::Speculative)]);
        assert_eq!(a[&7].len(), 24);
    }

    #[test]
    fn even_split_and_oversubscription() {
        let t = hybrid();
        let jobs: Vec<(u64, Priority)> = (0..4).map(|i| (i, Priority::Blocking)).collect();
        let a = allocate(&t, &jobs);
        let total: usize = a.values().map(|v| v.len()).sum();
        assert_eq!(total, 24);
        let many: Vec<(u64, Priority)> = (0..40).map(|i| (i, Priority::Blocking)).collect();
        let b = allocate(&t, &many);
        assert_eq!(b.len(), 40);
        assert!(b.values().all(|v| !v.is_empty()));
    }
}
