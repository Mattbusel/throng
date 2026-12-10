//! CPU topology: which logical processors exist and how fast they are.
//!
//! On hybrid Intel parts (P-cores plus E-cores) Windows reports an
//! "efficiency class" per logical processor; a higher class is a faster core.
//! Linux gets the same from sysfs (Intel `cpu_core`/`cpu_atom`, ARM
//! `cpu_capacity`), macOS from the `hw.perflevel*` sysctls (Apple Silicon P
//! and E clusters). Elsewhere every lane is one class.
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

/// (resident, private) bytes of this process. Linux reads /proc/self/status
/// (VmRSS, RssAnon); macOS reports only the resident size, so it is both.
/// Windows: the app reads it with GetProcessMemoryInfo.
#[cfg(target_os = "linux")]
pub fn process_memory() -> Option<(u64, u64)> {
    let s = std::fs::read_to_string("/proc/self/status").ok()?;
    let kb = |k: &str| s.lines().find_map(|l| l.strip_prefix(k)?.split_whitespace().next()?.parse::<u64>().ok()).map(|v| v * 1024);
    let rss = kb("VmRSS:")?;
    Some((rss, kb("RssAnon:").unwrap_or(rss)))
}

#[cfg(target_os = "macos")]
pub fn process_memory() -> Option<(u64, u64)> {
    unsafe {
        let mut info: libc::proc_taskinfo = std::mem::zeroed();
        let size = std::mem::size_of::<libc::proc_taskinfo>() as libc::c_int;
        let n = libc::proc_pidinfo(libc::getpid(), libc::PROC_PIDTASKINFO, 0, &mut info as *mut libc::proc_taskinfo as *mut libc::c_void, size);
        if n != size {
            return None;
        }
        Some((info.pti_resident_size, info.pti_resident_size))
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn process_memory() -> Option<(u64, u64)> {
    None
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

#[cfg(target_os = "linux")]
fn physical_memory() -> Option<(u64, u64)> {
    linux::memory()
}

#[cfg(target_os = "macos")]
fn physical_memory() -> Option<(u64, u64)> {
    macos::memory()
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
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

#[cfg(target_os = "linux")]
fn detect_platform() -> Vec<Lane> {
    linux::lanes()
}

#[cfg(target_os = "macos")]
fn detect_platform() -> Vec<Lane> {
    macos::lanes()
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn detect_platform() -> Vec<Lane> {
    Vec::new()
}

#[cfg(target_os = "linux")]
mod linux {
    use super::Lane;
    use std::collections::{HashMap, HashSet};
    use std::path::{Path, PathBuf};

    const CPU: &str = "/sys/devices/system/cpu";

    fn read(p: impl AsRef<Path>) -> Option<String> {
        std::fs::read_to_string(p).ok().map(|s| s.trim().to_string())
    }

    /// "0-3,8,10-11" -> [0, 1, 2, 3, 8, 10, 11]
    pub fn parse_list(s: &str) -> Vec<usize> {
        let mut out = Vec::new();
        for part in s.trim().split(',').map(str::trim).filter(|p| !p.is_empty()) {
            match part.split_once('-') {
                Some((a, b)) => {
                    if let (Ok(a), Ok(b)) = (a.parse::<usize>(), b.parse::<usize>()) {
                        out.extend(a..=b);
                    }
                }
                None => out.extend(part.parse::<usize>().ok()),
            }
        }
        out
    }

    /// CPUs this process may run on (a container or taskset may limit them).
    fn allowed() -> Vec<usize> {
        unsafe {
            let mut set: libc::cpu_set_t = std::mem::zeroed();
            if libc::sched_getaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &mut set) == 0 {
                let bits = 8 * std::mem::size_of::<libc::cpu_set_t>();
                return (0..bits).filter(|&i| libc::CPU_ISSET(i, &set)).collect();
            }
        }
        read(format!("{CPU}/online")).map(|s| parse_list(&s)).unwrap_or_default()
    }

    /// (physical id, core id) per processor from /proc/cpuinfo, for systems
    /// without sysfs topology.
    fn cpuinfo_cores() -> HashMap<usize, (u32, u32)> {
        let mut out = HashMap::new();
        let Some(text) = read("/proc/cpuinfo") else { return out };
        for block in text.split("\n\n") {
            let field = |k: &str| {
                block.lines().find_map(|l| {
                    let (key, v) = l.split_once(':')?;
                    (key.trim() == k).then(|| v.trim().to_string())
                })
            };
            if let Some(p) = field("processor").and_then(|v| v.parse::<usize>().ok()) {
                let phys = field("physical id").and_then(|v| v.parse().ok()).unwrap_or(0);
                let core = field("core id").and_then(|v| v.parse().ok()).unwrap_or(p as u32);
                out.insert(p, (phys, core));
            }
        }
        out
    }

    pub fn lanes() -> Vec<Lane> {
        let cpus: Vec<usize> = allowed().into_iter().filter(|&i| i < usize::BITS as usize).collect();
        if cpus.is_empty() {
            return Vec::new();
        }
        let topo = |i: usize, f: &str| -> PathBuf { PathBuf::from(format!("{CPU}/cpu{i}/topology/{f}")) };
        // Intel hybrid: the kernel lists the P-cores under cpu_core.
        let p_cores: Option<HashSet<usize>> = read("/sys/devices/cpu_core/cpus").map(|s| parse_list(&s).into_iter().collect());
        // ARM big.LITTLE and others: relative capacity per CPU (1024 = fastest).
        let caps: Vec<Option<u32>> = cpus.iter().map(|i| read(format!("{CPU}/cpu{i}/cpu_capacity")).and_then(|s| s.parse().ok())).collect();
        let mut distinct: Vec<u32> = caps.iter().flatten().copied().collect();
        distinct.sort_unstable();
        distinct.dedup();
        let info = cpuinfo_cores();
        let mut first_of: HashMap<(u32, u32), u32> = HashMap::new();
        cpus.iter()
            .zip(caps)
            .map(|(&i, cap)| {
                // A physical core is named by the first CPU among its hardware threads.
                let core = read(topo(i, "core_cpus_list"))
                    .or_else(|| read(topo(i, "thread_siblings_list")))
                    .and_then(|s| parse_list(&s).first().copied())
                    .map(|c| c as u32)
                    .or_else(|| info.get(&i).map(|k| *first_of.entry(*k).or_insert(i as u32)))
                    .unwrap_or(i as u32);
                let class = match (&p_cores, cap) {
                    (Some(p), _) => p.contains(&i) as u8,
                    (None, Some(c)) => distinct.iter().position(|d| *d == c).unwrap_or(0) as u8,
                    (None, None) => 0,
                };
                Lane { index: i, core, class, perf: false, sibling: false }
            })
            .collect()
    }

    /// (available, total) from /proc/meminfo, tightened by a cgroup memory
    /// limit when one applies (containers, CI runners, systemd slices).
    pub fn memory() -> Option<(u64, u64)> {
        let text = read("/proc/meminfo")?;
        let kb = |name: &str| -> Option<u64> { text.lines().find_map(|l| l.strip_prefix(name)?.strip_prefix(':')?.split_whitespace().next()?.parse::<u64>().ok()).map(|v| v * 1024) };
        let total = kb("MemTotal")?;
        let avail = kb("MemAvailable").or_else(|| Some(kb("MemFree")? + kb("Buffers").unwrap_or(0) + kb("Cached").unwrap_or(0)))?;
        let (mut avail, mut total) = (avail.min(total), total);
        if let Some((limit, headroom)) = cgroup_limit() {
            if limit < total {
                total = limit;
            }
            avail = avail.min(headroom);
        }
        Some((avail, total))
    }

    /// (tightest limit, smallest headroom) over this process's cgroup and
    /// its ancestors.
    fn cgroup_limit() -> Option<(u64, u64)> {
        let mut best: Option<(u64, u64)> = None;
        let mut take = |limit: u64, used: u64| {
            let headroom = limit.saturating_sub(used);
            best = Some(match best {
                Some((l, h)) => (l.min(limit), h.min(headroom)),
                None => (limit, headroom),
            });
        };
        let groups = read("/proc/self/cgroup")?;
        if let Some(path) = groups.lines().find_map(|l| l.strip_prefix("0::")) {
            // cgroup v2
            let root = Path::new("/sys/fs/cgroup");
            let mut dir = root.join(path.trim_start_matches('/'));
            loop {
                let limit = read(dir.join("memory.max")).and_then(|v| v.parse::<u64>().ok());
                let used = read(dir.join("memory.current")).and_then(|v| v.parse::<u64>().ok());
                if let (Some(l), Some(u)) = (limit, used) {
                    take(l, u);
                }
                if dir == root || !dir.pop() || !dir.starts_with(root) {
                    break;
                }
            }
        } else {
            // cgroup v1: "no limit" is a huge number, which the caller ignores.
            let limit = read("/sys/fs/cgroup/memory/memory.limit_in_bytes").and_then(|v| v.parse::<u64>().ok());
            let used = read("/sys/fs/cgroup/memory/memory.usage_in_bytes").and_then(|v| v.parse::<u64>().ok());
            if let (Some(l), Some(u)) = (limit, used) {
                if l < (1u64 << 60) {
                    take(l, u);
                }
            }
        }
        best
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn parses_cpu_lists() {
            assert_eq!(super::parse_list("0-3,8,10-11\n"), vec![0, 1, 2, 3, 8, 10, 11]);
            assert_eq!(super::parse_list("5"), vec![5]);
            assert!(super::parse_list("").is_empty());
        }

        #[test]
        fn reads_memory() {
            let (avail, total) = super::memory().expect("meminfo");
            assert!(total > 0 && avail <= total);
            let (rss, private) = super::super::process_memory().expect("/proc/self/status");
            assert!(rss > 0 && private > 0);
        }
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use super::Lane;

    fn sysctl(name: &str) -> Option<u64> {
        let cname = std::ffi::CString::new(name).ok()?;
        let mut buf = [0u8; 8];
        let mut len = buf.len();
        let r = unsafe { libc::sysctlbyname(cname.as_ptr(), buf.as_mut_ptr() as *mut libc::c_void, &mut len, std::ptr::null_mut(), 0) };
        if r != 0 {
            return None;
        }
        match len {
            4 => Some(u32::from_ne_bytes([buf[0], buf[1], buf[2], buf[3]]) as u64),
            8 => Some(u64::from_ne_bytes(buf)),
            _ => None,
        }
    }

    /// Apple Silicon reports performance levels: perflevel0 is the fastest
    /// cluster. macOS has no thread affinity, so lane numbers only order work.
    pub fn lanes() -> Vec<Lane> {
        let mut groups: Vec<(u8, u64, u64)> = Vec::new(); // (class, logical, physical)
        let levels = sysctl("hw.nperflevels").unwrap_or(0);
        for l in 0..levels {
            if let Some(logical) = sysctl(&format!("hw.perflevel{l}.logicalcpu")) {
                let physical = sysctl(&format!("hw.perflevel{l}.physicalcpu")).unwrap_or(logical);
                groups.push(((levels - 1 - l) as u8, logical, physical));
            }
        }
        if groups.is_empty() {
            if let Some(logical) = sysctl("hw.logicalcpu") {
                groups.push((0, logical, sysctl("hw.physicalcpu").unwrap_or(logical)));
            }
        }
        let mut out = Vec::new();
        let mut core = 0u32;
        for (class, logical, physical) in groups {
            let per_core = (logical / physical.max(1)).max(1);
            for t in 0..logical {
                let index = out.len();
                if index >= usize::BITS as usize {
                    return out;
                }
                out.push(Lane { index, core: core + (t / per_core) as u32, class, perf: false, sibling: false });
            }
            core += logical.div_ceil(per_core) as u32;
        }
        out
    }

    /// (available, total): free plus inactive pages, the memory macOS can
    /// hand out without paging.
    #[allow(deprecated)]
    pub fn memory() -> Option<(u64, u64)> {
        use std::sync::OnceLock;
        static HOST: OnceLock<libc::mach_port_t> = OnceLock::new();
        let total = sysctl("hw.memsize")?;
        let page = sysctl("hw.pagesize").unwrap_or(16384);
        let host = *HOST.get_or_init(|| unsafe { libc::mach_host_self() });
        unsafe {
            let mut vs: libc::vm_statistics64 = std::mem::zeroed();
            let mut count = libc::HOST_VM_INFO64_COUNT;
            let r = libc::host_statistics64(host, libc::HOST_VM_INFO64, &mut vs as *mut libc::vm_statistics64 as libc::host_info64_t, &mut count);
            if r != libc::KERN_SUCCESS {
                return None;
            }
            let (free, inactive) = (vs.free_count as u64, vs.inactive_count as u64);
            Some(((free + inactive).saturating_mul(page).min(total), total))
        }
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn reads_memory_and_lanes() {
            let (avail, total) = super::memory().expect("host_statistics64");
            assert!(total > 0 && avail <= total);
            assert!(!super::lanes().is_empty());
            assert!(super::super::process_memory().expect("proc_pidinfo").0 > 0);
        }
    }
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
