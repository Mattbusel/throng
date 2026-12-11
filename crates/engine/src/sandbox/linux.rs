//! Linux: Landlock for the filesystem (and, when needed, TCP ports, signals
//! and abstract sockets), a user + network namespace for loopback-only
//! network, and a seccomp denylist (strict).
//!
//! Everything that allocates or touches the filesystem happens in the parent
//! before fork (`ChildSetup::new`). Between fork and exec the child only
//! makes system calls (`ChildSetup::apply`).
//!
//! Landlock only grants: a rule on a directory covers everything below it.
//! "Read everywhere except the secrets" is therefore built by granting every
//! sibling along the path to each secret (`grant`), computed per job. A file
//! created later directly in one of those parent folders (`/`, `/home`, the
//! home itself) is not readable by that job.
//!
//! Landlock filters TCP by port, not address. Loopback-only network comes
//! from a fresh network namespace with only `lo` up. Where unprivileged user
//! namespaces are off (Ubuntu's AppArmor restriction, Docker's default
//! seccomp profile), Landlock refuses TCP connects to ports below 1024 and to
//! 1080, 3128 and 9418 instead: the web, SSH, git and the usual proxies.

use super::{warn_once, Level, Policy};
use landlock::{Access, AccessFs, AccessNet, BitFlags, NetPort, PathBeneath, PathFd, Ruleset, RulesetAttr, RulesetCreated, RulesetCreatedAttr, RulesetError, Scope, ABI};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// The newest Landlock ABI throng asks for. Older kernels enforce what they
/// support (best effort).
const ABI_WANTED: ABI = ABI::V9;

/// High ports refused under the Landlock network fallback: SOCKS, the usual
/// HTTP proxy port, git.
const BLOCKED_HIGH_PORTS: &[u16] = &[1080, 3128, 9418];

/// What this kernel lets an unprivileged process do.
pub(crate) struct Caps {
    /// Landlock ABI version (0: not available).
    pub landlock: i32,
    /// A user + network namespace can be created and its loopback brought up.
    pub netns: bool,
    /// seccomp filters work on this architecture.
    pub seccomp: bool,
}

pub(crate) fn caps() -> &'static Caps {
    static C: OnceLock<Caps> = OnceLock::new();
    C.get_or_init(|| {
        let landlock = unsafe { libc::syscall(libc::SYS_landlock_create_ruleset, std::ptr::null::<u8>(), 0usize, 1u32) };
        let landlock = if landlock > 0 { landlock as i32 } else { 0 };
        let netns = std::env::var_os("THRONG_SANDBOX_NO_NETNS").is_none() && probe_netns();
        let seccomp = arch().is_some() && unsafe { libc::prctl(libc::PR_GET_SECCOMP, 0, 0, 0, 0) } >= 0;
        Caps { landlock, netns, seccomp }
    })
}

pub(crate) fn describe(level: Level, offline: bool) -> String {
    let c = caps();
    let mut parts = vec![if c.landlock > 0 { format!("landlock v{}", c.landlock) } else { "no landlock: files not isolated".into() }];
    if offline {
        parts.push(
            if c.netns {
                "userns, netns loopback only"
            } else if c.landlock >= 4 {
                "landlock tcp ports"
            } else {
                "network not isolated"
            }
            .into(),
        );
    }
    if level == Level::Strict {
        parts.push(if c.seccomp { "seccomp" } else { "no seccomp" }.into());
    }
    parts.join(", ")
}

fn arch() -> Option<seccompiler::TargetArch> {
    seccompiler::TargetArch::try_from(std::env::consts::ARCH).ok()
}

/// uid_map and gid_map lines for the namespace: the user maps to itself.
#[derive(Clone, Copy)]
struct Maps {
    uid: [u8; 40],
    uid_len: usize,
    gid: [u8; 40],
    gid_len: usize,
}

impl Maps {
    fn current() -> Maps {
        fn line(id: u32) -> ([u8; 40], usize) {
            let s = format!("{id} {id} 1\n");
            let mut b = [0u8; 40];
            b[..s.len()].copy_from_slice(s.as_bytes());
            (b, s.len())
        }
        let (uid, uid_len) = line(unsafe { libc::getuid() });
        let (gid, gid_len) = line(unsafe { libc::getgid() });
        Maps { uid, uid_len, gid, gid_len }
    }
}

/// Enter a new user namespace (the job can no longer read throng's
/// environment or memory through /proc) and, with `net`, a new network
/// namespace whose only interface is a live loopback. System calls only:
/// runs between fork and exec.
unsafe fn enter_ns(m: &Maps, net: bool) -> io::Result<()> {
    let flags = libc::CLONE_NEWUSER | if net { libc::CLONE_NEWNET } else { 0 };
    if libc::unshare(flags) != 0 {
        return Err(io::Error::last_os_error());
    }
    // An unprivileged process must give up setgroups before writing
    // gid_map. The file is missing before Linux 3.19.
    let _ = write_proc(c"/proc/self/setgroups", b"deny");
    write_proc(c"/proc/self/uid_map", &m.uid[..m.uid_len])?;
    write_proc(c"/proc/self/gid_map", &m.gid[..m.gid_len])?;
    if net {
        loopback_up()?;
    }
    Ok(())
}

/// Without user namespaces a job shares throng's, and /proc/<pid>/environ
/// only asks for read-mode ptrace access, which Landlock does not refuse.
/// A non-dumpable throng needs CAP_SYS_PTRACE to be read that way.
fn protect_parent() {
    static DONE: OnceLock<()> = OnceLock::new();
    DONE.get_or_init(|| unsafe {
        libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0);
    });
}

/// CAP_SYS_PTRACE (linux/capability.h).
const CAP_SYS_PTRACE: libc::c_ulong = 19;

unsafe fn write_proc(path: &std::ffi::CStr, data: &[u8]) -> io::Result<()> {
    let fd = libc::open(path.as_ptr(), libc::O_WRONLY | libc::O_CLOEXEC);
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let n = libc::write(fd, data.as_ptr().cast(), data.len());
    let err = io::Error::last_os_error();
    libc::close(fd);
    if n != data.len() as isize {
        return Err(err);
    }
    Ok(())
}

#[repr(C)]
struct IfReq {
    name: [libc::c_char; libc::IFNAMSIZ],
    flags: libc::c_short,
    _pad: [u8; 22],
}

unsafe fn loopback_up() -> io::Result<()> {
    let fd = libc::socket(libc::AF_INET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0);
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let mut ifr: IfReq = std::mem::zeroed();
    ifr.name[0] = b'l' as libc::c_char;
    ifr.name[1] = b'o' as libc::c_char;
    let mut r = libc::ioctl(fd, libc::SIOCGIFFLAGS as _, &mut ifr as *mut IfReq);
    if r == 0 {
        ifr.flags |= (libc::IFF_UP | libc::IFF_RUNNING) as libc::c_short;
        r = libc::ioctl(fd, libc::SIOCSIFFLAGS as _, &ifr as *const IfReq);
    }
    let err = io::Error::last_os_error();
    libc::close(fd);
    if r != 0 {
        return Err(err);
    }
    Ok(())
}

/// Can this process put a child in its own network namespace? Forks a child
/// that tries exactly what jobs do.
fn probe_netns() -> bool {
    let maps = Maps::current();
    unsafe {
        let pid = libc::fork();
        if pid == 0 {
            let ok = enter_ns(&maps, true).is_ok();
            libc::_exit(if ok { 0 } else { 1 });
        }
        if pid < 0 {
            return false;
        }
        let mut status = 0;
        loop {
            let r = libc::waitpid(pid, &mut status, 0);
            if r == pid {
                break;
            }
            if r == -1 && io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
                return false;
            }
        }
        libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0
    }
}

/// The per-policy part, built once per job and shared by all its processes.
pub(crate) struct Prepared {
    fs: Option<RulesetCreated>,
}

pub(crate) fn prepared(p: &Policy) -> Result<&Prepared, String> {
    p.prepared.get_or_init(|| build_fs(p).map(|fs| Prepared { fs }).map_err(|e| format!("landlock rules: {e}"))).as_ref().map_err(|e| e.clone())
}

fn fs_rights() -> (BitFlags<AccessFs>, BitFlags<AccessFs>) {
    // Device ioctls are left alone: isatty() and pty tests need them, and
    // they are not a way out of the sandbox.
    let mut all = AccessFs::from_all(ABI_WANTED);
    all.remove(AccessFs::IoctlDev);
    (all, AccessFs::from_read(ABI_WANTED))
}

fn build_fs(p: &Policy) -> Result<Option<RulesetCreated>, RulesetError> {
    let abi = caps().landlock;
    if abi < 1 {
        warn_once("no-landlock", || "this kernel has no Landlock (Linux 5.13+ with landlock in the LSM list): jobs can write anywhere the user can and read the user's secrets".into());
        return Ok(None);
    }
    let (all, read) = fs_rights();
    let write = all & !read;
    let mut rs = Ruleset::default().handle_access(all)?;
    if abi >= 6 {
        // A job may not signal processes outside the sandbox (`kill -9 -1`
        // stays inside) or reach abstract sockets of the user's session.
        rs = rs.scope(Scope::Signal | Scope::AbstractUnixSocket)?;
    }
    let mut rc = rs.create()?;
    // A secret that does not exist cannot be read; skipping it keeps the
    // folders above it fully readable.
    let deny: Vec<PathBuf> = p.deny_read.iter().filter(|d| std::fs::symlink_metadata(d).is_ok()).cloned().collect();
    let deny = &deny;
    for w in &p.write {
        if deny.iter().any(|d| w.starts_with(d)) {
            continue;
        }
        rc = add(rc, w, write)?;
        rc = grant(rc, w, read, deny, 0)?;
    }
    for dev in ["/dev/null", "/dev/zero", "/dev/full", "/dev/random", "/dev/urandom", "/dev/tty", "/dev/ptmx", "/dev/pts", "/dev/shm"] {
        rc = add(rc, Path::new(dev), all)?;
    }
    match &p.read {
        None => rc = grant(rc, Path::new("/"), read, deny, 0)?,
        Some(roots) => {
            for r in roots {
                rc = grant(rc, r, read, deny, 0)?;
            }
        }
    }
    Ok(Some(rc))
}

/// Grant `access` on `dir`, except under the denied paths: a folder that
/// holds one can be listed, and everything in it but the secret is granted.
fn grant(mut rc: RulesetCreated, dir: &Path, access: BitFlags<AccessFs>, deny: &[PathBuf], depth: usize) -> Result<RulesetCreated, RulesetError> {
    if deny.iter().any(|d| dir.starts_with(d)) {
        return Ok(rc);
    }
    let holds_secret = deny.iter().any(|d| d.starts_with(dir) && d.as_path() != dir);
    if !holds_secret || depth > 40 {
        return add(rc, dir, access);
    }
    rc = add(rc, dir, access & AccessFs::ReadDir)?;
    let entries: Vec<PathBuf> = match std::fs::read_dir(dir) {
        Ok(rd) => rd.flatten().map(|e| e.path()).collect(),
        // A folder the user may enter but not list (`/root` with o+x):
        // grant at least the way down to each secret.
        Err(_) => {
            let mut next: Vec<PathBuf> = deny.iter().filter_map(|d| d.strip_prefix(dir).ok()?.components().next().map(|c| dir.join(c))).collect();
            next.sort();
            next.dedup();
            next
        }
    };
    for path in entries {
        let Ok(real) = std::fs::canonicalize(&path) else { continue };
        if deny.iter().any(|d| real.starts_with(d)) {
            continue;
        }
        // A link to a folder that holds a secret (or to the home itself).
        if real != path && deny.iter().any(|d| d.starts_with(&real)) {
            continue;
        }
        rc = if real.is_dir() { grant(rc, &real, access, deny, depth + 1)? } else { add(rc, &real, access)? };
    }
    Ok(rc)
}

fn add(rc: RulesetCreated, path: &Path, access: BitFlags<AccessFs>) -> Result<RulesetCreated, RulesetError> {
    let Ok(meta) = std::fs::metadata(path) else { return Ok(rc) };
    let access = if meta.is_dir() { access } else { access & AccessFs::from_file(ABI_WANTED) };
    if access.is_empty() {
        return Ok(rc);
    }
    let Ok(fd) = PathFd::new(path) else { return Ok(rc) };
    rc.add_rule(PathBeneath::new(fd, access))
}

/// The network fallback (no user namespaces): TCP connects only to ports
/// 1024 and up, minus `BLOCKED_HIGH_PORTS`. Built once; every job stacks it.
fn net_ruleset() -> Option<&'static RulesetCreated> {
    static R: OnceLock<Option<RulesetCreated>> = OnceLock::new();
    R.get_or_init(|| {
        if caps().landlock < 4 {
            warn_once("no-net-isolation", || {
                "no user namespaces and no Landlock network rules (Linux 6.7+): offline jobs can still open network connections; only the dead proxy environment stands in the way".into()
            });
            return None;
        }
        warn_once("net-fallback", || {
            "user namespaces are off: offline jobs get Landlock TCP port rules (ports below 1024, 1080, 3128 and 9418 refused) instead of a loopback-only network namespace".into()
        });
        let build = || -> Result<RulesetCreated, RulesetError> {
            // A layer that does not handle Refer still refuses every
            // cross-folder rename and link (rustc writes files that way), so
            // this layer handles it and grants it everywhere: the
            // filesystem layer decides.
            let mut rc = Ruleset::default().handle_access(AccessNet::ConnectTcp)?.handle_access(AccessFs::Refer)?.create()?;
            rc = add(rc, Path::new("/"), BitFlags::from(AccessFs::Refer))?;
            for port in 1024..=u16::MAX {
                if !BLOCKED_HIGH_PORTS.contains(&port) {
                    rc = rc.add_rule(NetPort::new(port, AccessNet::ConnectTcp))?;
                }
            }
            Ok(rc)
        };
        match build() {
            Ok(r) => Some(r),
            Err(e) => {
                warn_once("net-rules-failed", || format!("could not build the Landlock network rules: {e}"));
                None
            }
        }
    })
    .as_ref()
}

/// System calls a strict job may not make: other processes' memory and
/// tracing, mounts, kernel modules and kexec, BPF, the kernel keyring,
/// perf events, file handles that bypass paths, swap and reboot.
// `c_long` is i32 on 32-bit targets; the conversions are not useless there.
#[allow(clippy::useless_conversion)]
fn denied_syscalls() -> Vec<i64> {
    let mut v: Vec<libc::c_long> = vec![
        libc::SYS_process_vm_readv,
        libc::SYS_process_vm_writev,
        libc::SYS_mount,
        libc::SYS_umount2,
        libc::SYS_pivot_root,
        libc::SYS_kexec_load,
        libc::SYS_bpf,
        libc::SYS_init_module,
        libc::SYS_finit_module,
        libc::SYS_delete_module,
        libc::SYS_keyctl,
        libc::SYS_add_key,
        libc::SYS_request_key,
        libc::SYS_perf_event_open,
        libc::SYS_open_by_handle_at,
        libc::SYS_swapon,
        libc::SYS_swapoff,
        libc::SYS_reboot,
        libc::SYS_acct,
    ];
    // libc has no SYS_kexec_file_load for aarch64 musl; the number is 294 there (asm-generic).
    #[cfg(not(all(target_arch = "aarch64", target_env = "musl")))]
    v.push(libc::SYS_kexec_file_load);
    #[cfg(all(target_arch = "aarch64", target_env = "musl"))]
    v.push(294);
    #[cfg(target_arch = "x86_64")]
    v.extend([libc::SYS_iopl, libc::SYS_ioperm]);
    v.into_iter().map(i64::from).collect()
}

#[allow(clippy::useless_conversion)]
fn seccomp_filter() -> Option<&'static seccompiler::BpfProgram> {
    use seccompiler::{SeccompAction, SeccompCmpArgLen, SeccompCmpOp, SeccompCondition, SeccompFilter, SeccompRule};
    static F: OnceLock<Option<seccompiler::BpfProgram>> = OnceLock::new();
    F.get_or_init(|| {
        if !caps().seccomp {
            warn_once("no-seccomp", || format!("seccomp is not available here ({}): strict jobs run without the syscall filter", std::env::consts::ARCH));
            return None;
        }
        let build = || -> seccompiler::Result<seccompiler::BpfProgram> {
            let mut rules: std::collections::BTreeMap<i64, Vec<SeccompRule>> = denied_syscalls().into_iter().map(|n| (n, vec![])).collect();
            // ptrace: a test may ask to be traced (PTRACE_TRACEME); nothing else.
            rules.insert(i64::from(libc::SYS_ptrace), vec![SeccompRule::new(vec![SeccompCondition::new(0, SeccompCmpArgLen::Dword, SeccompCmpOp::Ne, libc::PTRACE_TRACEME as u64)?])?]);
            let arch = arch().ok_or(seccompiler::Error::EmptyFilter)?;
            SeccompFilter::new(rules, SeccompAction::Allow, SeccompAction::Errno(libc::EPERM as u32), arch)?.try_into().map_err(seccompiler::Error::Backend)
        };
        match build() {
            Ok(b) => Some(b),
            Err(e) => {
                warn_once("seccomp-failed", || format!("could not build the seccomp filter: {e}"));
                None
            }
        }
    })
    .as_ref()
}

/// What a child does between fork and exec. Built in the parent.
pub(crate) struct ChildSetup {
    /// Enter a user namespace (and a network one when the bool is true).
    userns: Option<(Maps, bool)>,
    /// Root: drop CAP_SYS_PTRACE from the job.
    drop_ptrace: bool,
    fs: Option<RulesetCreated>,
    net: Option<RulesetCreated>,
    bpf: Option<seccompiler::BpfProgram>,
}

impl ChildSetup {
    pub(crate) fn new(p: &Policy) -> io::Result<ChildSetup> {
        let prep = prepared(p).map_err(io::Error::other)?;
        let fs = prep.fs.as_ref().map(|r| r.try_clone()).transpose()?;
        let (mut userns, mut net) = (None, None);
        if caps().netns {
            userns = Some((Maps::current(), p.loopback_only));
        } else {
            protect_parent();
            if p.loopback_only {
                if let Some(r) = net_ruleset() {
                    net = Some(r.try_clone()?);
                }
            }
        }
        let drop_ptrace = unsafe { libc::geteuid() } == 0;
        let bpf = if p.seccomp { seccomp_filter().cloned() } else { None };
        Ok(ChildSetup { userns, drop_ptrace, fs, net, bpf })
    }

    /// Runs in the child between fork and exec: system calls only, no
    /// allocation.
    pub(crate) fn apply(&mut self) -> io::Result<()> {
        if self.drop_ptrace {
            // Root keeps CAP_SYS_PTRACE otherwise, and with it throng's
            // environment. Out of the bounding set, exec cannot give it back.
            unsafe { libc::prctl(libc::PR_CAPBSET_DROP, CAP_SYS_PTRACE, 0, 0, 0) };
        }
        if let Some((m, net)) = &self.userns {
            unsafe { enter_ns(m, *net)? };
        }
        let fail = |e: &dyn std::error::Error| -> io::Error {
            let _ = e;
            let os = io::Error::last_os_error();
            if os.raw_os_error().unwrap_or(0) != 0 {
                os
            } else {
                io::Error::from_raw_os_error(libc::EPERM)
            }
        };
        if let Some(r) = self.fs.take() {
            r.restrict_self().map_err(|e| fail(&e))?;
        }
        if let Some(r) = self.net.take() {
            r.restrict_self().map_err(|e| fail(&e))?;
        }
        if let Some(b) = &self.bpf {
            seccompiler::apply_filter(b).map_err(|e| fail(&e))?;
        }
        Ok(())
    }
}
