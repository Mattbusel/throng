//! CPU topology: which logical processors exist and how fast they are.
//!
//! On hybrid Intel parts (P-cores plus E-cores) Windows reports an
//! "efficiency class" per logical processor; a higher class is a faster core.
//! The engine hands blocking jobs the fast lanes first and pushes speculative
//! work to the slow lanes, so a background pre-check never steals a P-core
//! from an agent that is waiting on a result.

use serde::Serialize;

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct Lane {
    /// Logical processor index (bit position in the affinity mask).
    pub index: usize,
    /// Physical core this logical processor belongs to.
    pub core: u32,
    /// Efficiency class reported by the OS. Higher is faster.
    pub class: u8,
    /// True when this lane sits on the fastest core class on the machine.
    pub perf: bool,
    /// True when this is the second hardware thread of a core (SMT sibling).
    pub sibling: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct Topology {
    pub lanes: Vec<Lane>,
    /// Lane indices in the order blocking work should claim them:
    /// first thread of each fast core, then slow cores, then SMT siblings.
    pub fast_first: Vec<usize>,
}

impl Topology {
    pub fn detect() -> Topology {
        let mut lanes = detect_platform();
        if lanes.is_empty() {
            let n = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
            lanes = (0..n)
                .map(|i| Lane { index: i, core: i as u32, class: 0, perf: true, sibling: false })
                .collect();
        }
        lanes.sort_by_key(|l| l.index);
        let max_class = lanes.iter().map(|l| l.class).max().unwrap_or(0);
        let mut seen = std::collections::HashSet::new();
        for l in lanes.iter_mut() {
            l.perf = l.class == max_class;
            l.sibling = !seen.insert(l.core);
        }
        let mut order: Vec<&Lane> = lanes.iter().collect();
        // rank: 0 = fast primary thread, 1 = slow core, 2 = fast sibling thread
        order.sort_by_key(|l| {
            let rank = match (l.perf, l.sibling) {
                (true, false) => 0,
                (false, _) => 1,
                (true, true) => 2,
            };
            (rank, l.index)
        });
        let fast_first = order.iter().map(|l| l.index).collect();
        Topology { lanes, fast_first }
    }

    pub fn len(&self) -> usize {
        self.lanes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.lanes.is_empty()
    }

    pub fn perf_count(&self) -> usize {
        self.lanes.iter().filter(|l| l.perf).count()
    }
}

/// (available, total) physical memory in bytes, as throng may use it. With
/// THRONG_RAM_CEILING_GB set (e.g. 21), the machine is treated as having only
/// that much: "available" is what is left under the ceiling given everything
/// already running, so every memory-aware decision stays below it.
pub fn memory() -> Option<(u64, u64)> {
    let (avail, total) = physical_memory()?;
    Some(match ram_ceiling() {
        Some(cap) if cap < total => {
            let used = total.saturating_sub(avail);
            (cap.saturating_sub(used), cap)
        }
        _ => (avail, total),
    })
}

/// THRONG_RAM_CEILING_GB in bytes, if set.
pub fn ram_ceiling() -> Option<u64> {
    std::env::var("THRONG_RAM_CEILING_GB").ok().and_then(|v| v.trim().parse::<f64>().ok()).filter(|g| *g > 0.0).map(|g| (g * (1u64 << 30) as f64) as u64)
}

#[cfg(windows)]
fn physical_memory() -> Option<(u64, u64)> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    unsafe {
        let mut m: MEMORYSTATUSEX = std::mem::zeroed();
        m.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
        if GlobalMemoryStatusEx(&mut m) == 0 {
            return None;
        }
        Some((m.ullAvailPhys, m.ullTotalPhys))
    }
}

#[cfg(not(windows))]
fn physical_memory() -> Option<(u64, u64)> {
    None
}

#[cfg(windows)]
fn detect_platform() -> Vec<Lane> {
    use windows_sys::Win32::System::SystemInformation::{
        GetSystemCpuSetInformation, SYSTEM_CPU_SET_INFORMATION,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut out = Vec::new();
    unsafe {
        let mut needed: u32 = 0;
        GetSystemCpuSetInformation(std::ptr::null_mut(), 0, &mut needed, GetCurrentProcess(), 0);
        if needed == 0 {
            return out;
        }
        // u64 backing keeps the buffer suitably aligned for the struct.
        let mut buf = vec![0u64; (needed as usize).div_ceil(8)];
        let ok = GetSystemCpuSetInformation(
            buf.as_mut_ptr() as *mut SYSTEM_CPU_SET_INFORMATION,
            needed,
            &mut needed,
            GetCurrentProcess(),
            0,
        );
        if ok == 0 {
            return out;
        }
        let base = buf.as_ptr() as *const u8;
        let mut off = 0usize;
        while off < needed as usize {
            let info = &*(base.add(off) as *const SYSTEM_CPU_SET_INFORMATION);
            if info.Size == 0 {
                break;
            }
            let cs = &info.Anonymous.CpuSet;
            if cs.Group == 0 && (cs.LogicalProcessorIndex as usize) < usize::BITS as usize {
                out.push(Lane {
                    index: cs.LogicalProcessorIndex as usize,
                    core: cs.CoreIndex as u32,
                    class: cs.EfficiencyClass,
                    perf: false,
                    sibling: false,
                });
            }
            off += info.Size as usize;
        }
    }
    out
}

#[cfg(not(windows))]
fn detect_platform() -> Vec<Lane> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_at_least_one_lane_and_orders_all() {
        let t = Topology::detect();
        assert!(!t.is_empty());
        assert_eq!(t.fast_first.len(), t.len());
        let mut sorted = t.fast_first.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted.len(), t.len());
        assert!(t.perf_count() >= 1);
    }
}
