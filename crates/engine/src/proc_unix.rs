//! Unix: a process tree as a job.
//!
//! Windows gets whole-tree control, accounting and an invisible desktop from
//! job objects (see `proc.rs` and `hidden.rs`). This is the Unix equivalent:
//!
//! * Whole tree: every command leads its own session (`setsid`), so its
//!   process group is the tree. A stop, a timeout or dropping the job kills
//!   the group, plus (Linux) any descendant that started a session of its own.
//!   When a command exits, whatever it left running in its group is killed,
//!   so a server a test forgot to stop cannot hold the output pipe open.
//! * Accounting: the thread that starts a command also reaps it with `wait4`,
//!   which reports CPU time and peak memory for it and every descendant it
//!   waited for. Linux also samples live group memory from /proc.
//! * Nothing reaches the screen: no controlling terminal, stdin is /dev/null,
//!   DISPLAY and WAYLAND_DISPLAY are removed, the session D-Bus is
//!   unreachable, and BROWSER plus the usual openers (xdg-open, open,
//!   sensible-browser, wslview, ...) resolve to no-op scripts.
//!   THRONG_VISIBLE_JOBS=1 turns this off, as on Windows.
//! * Limits: lanes pin with sched_setaffinity (Linux; macOS has no affinity
//!   API), below-normal jobs run at nice 10, core dumps are off, CPU time per
//!   process is capped at timeout x cores (an escaped process cannot spin
//!   forever, and nothing inside the job can reach the cap before the wall
//!   timeout), and THRONG_JOB_MEMORY_GB caps each process's address space.
//! * On Linux the command also dies with throng (PR_SET_PDEATHSIG). The signal
//!   follows the thread that forked, so the thread that waits for the command
//!   is the one that starts it.
//! * OS sandbox (`crate::sandbox`): on Linux the child applies Landlock, the
//!   network namespace and seccomp just before exec; on macOS the command
//!   runs under `sandbox-exec`. Secret environment variables are removed.

use super::{tokio_util_cancel, Captured, Clip, Spawn};
use anyhow::{anyhow, Result};
use parking_lot::Mutex;
use std::ffi::OsString;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

/// Lower a soft resource limit, never above the hard limit. A macro because
/// the resource type differs between libcs. Runs between fork and exec.
macro_rules! soft_limit {
    ($resource:expr, $value:expr) => {{
        let mut cur = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
        if libc::getrlimit($resource, &mut cur) == 0 {
            let v: libc::rlim_t = if cur.rlim_max == libc::RLIM_INFINITY { $value } else { $value.min(cur.rlim_max) };
            if cur.rlim_cur == libc::RLIM_INFINITY || v < cur.rlim_cur {
                let new = libc::rlimit { rlim_cur: v, rlim_max: cur.rlim_max };
                libc::setrlimit($resource, &new);
            }
        }
    }};
}

#[derive(Clone, Copy, Debug)]
struct Member {
    pid: i32,
    /// True when `pid` leads its own process group (signal `-pid`).
    group: bool,
}

struct Shared {
    members: Mutex<Vec<Member>>,
    affinity: Mutex<usize>,
    sandbox: Mutex<Option<Arc<crate::sandbox::Policy>>>,
    below_normal: bool,
    cpu_ns: AtomicU64,
    peak: AtomicU64,
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    sampled: Mutex<Option<Instant>>,
}

pub struct JobObject {
    s: Arc<Shared>,
}

impl JobObject {
    pub fn new(affinity: usize, below_normal: bool) -> Result<JobObject> {
        Ok(JobObject {
            s: Arc::new(Shared {
                members: Mutex::new(Vec::new()),
                affinity: Mutex::new(affinity),
                sandbox: Mutex::new(None),
                below_normal,
                cpu_ns: AtomicU64::new(0),
                peak: AtomicU64::new(0),
                sampled: Mutex::new(None),
            }),
        })
    }

    /// Re-pin every process in the job to a new set of cores, live (Linux).
    /// Mask 0 means no pinning: every core throng itself may use.
    pub fn set_affinity(&self, mask: usize) -> Result<()> {
        *self.s.affinity.lock() = mask;
        #[cfg(target_os = "linux")]
        {
            let set = if mask == 0 { linux::own_cpu_set() } else { linux::cpu_set(mask) };
            if let Some(set) = set {
                let members = self.s.members.lock().clone();
                if !members.is_empty() {
                    let procs = linux::snapshot();
                    for pid in linux::tree(&members, &procs) {
                        linux::pin(pid, &set);
                    }
                }
            }
        }
        Ok(())
    }

    pub fn affinity(&self) -> usize {
        *self.s.affinity.lock()
    }

    /// Memory caps are applied per process with `proc::limit_memory` before
    /// the command starts; there is nothing to set on the job itself.
    pub fn set_memory_limit(&self, _per_process: u64, _per_job: u64) -> Result<()> {
        Ok(())
    }

    /// Unix cannot tell when a process hit its limit: always 0.
    pub fn memory_events(&self) -> u64 {
        0
    }

    /// Run every process this job starts from now on inside `policy`
    /// (`None`: no OS sandbox).
    pub fn set_sandbox(&self, policy: Option<Arc<crate::sandbox::Policy>>) {
        *self.s.sandbox.lock() = policy;
    }

    pub fn sandbox(&self) -> Option<Arc<crate::sandbox::Policy>> {
        self.s.sandbox.lock().clone()
    }

    /// Track a child started elsewhere (Claude Code workers, a managed
    /// Ollama). Start it with `proc::own_group` so the whole tree it starts
    /// goes with it.
    pub fn adopt(&self, child: &tokio::process::Child) -> Result<()> {
        let pid = child.id().ok_or_else(|| anyhow!("child has no pid"))? as i32;
        let group = unsafe { libc::getpgid(pid) } == pid;
        if !group {
            tracing::warn!("process {pid} does not lead its own process group; only it, not its children, will be stopped with the job");
        }
        self.s.members.lock().push(Member { pid, group });
        Ok(())
    }

    pub fn terminate(&self) {
        self.s.kill_all();
    }

    /// CPU time (user + system) of every command the job has finished,
    /// including the descendants each one waited for.
    pub fn cpu_time(&self) -> Duration {
        Duration::from_nanos(self.s.cpu_ns.load(Ordering::Relaxed))
    }

    /// Peak memory of the job, in bytes: the largest resident set reported
    /// by `wait4`, and on Linux the largest sampled total of the live tree.
    pub fn peak_memory(&self) -> u64 {
        #[cfg(target_os = "linux")]
        self.s.sample();
        self.s.peak.load(Ordering::Relaxed)
    }
}

impl Drop for JobObject {
    /// Like a Windows job object with KILL_ON_JOB_CLOSE: when the job goes,
    /// everything still running in it goes too.
    fn drop(&mut self) {
        self.s.kill_all();
    }
}

impl Shared {
    fn kill_all(&self) {
        let members = self.members.lock();
        if members.is_empty() {
            return;
        }
        // Descendants that left the group (setsid) are found through their parents.
        #[cfg(target_os = "linux")]
        let strays = linux::tree(&members, &linux::snapshot());
        for m in members.iter() {
            if m.pid > 1 {
                unsafe {
                    libc::kill(if m.group { -m.pid } else { m.pid }, libc::SIGKILL);
                }
            }
        }
        #[cfg(target_os = "linux")]
        for pid in strays {
            if pid > 1 {
                unsafe {
                    libc::kill(pid, libc::SIGKILL);
                }
            }
        }
    }

    #[cfg(target_os = "linux")]
    fn sample(&self) {
        {
            let mut last = self.sampled.lock();
            if last.is_some_and(|t| t.elapsed() < Duration::from_millis(500)) {
                return;
            }
            *last = Some(Instant::now());
        }
        let members = self.members.lock().clone();
        if members.is_empty() {
            return;
        }
        let procs = linux::snapshot();
        let tree = linux::tree(&members, &procs);
        let page = linux::page_size();
        let total: u64 = procs.iter().filter(|p| tree.contains(&p.pid)).map(|p| p.rss_pages * page).sum();
        self.peak.fetch_max(total, Ordering::Relaxed);
    }

    fn account(&self, ru: &libc::rusage) {
        let ns = |t: libc::timeval| (t.tv_sec as u64).saturating_mul(1_000_000_000).saturating_add(t.tv_usec as u64 * 1_000);
        self.cpu_ns.fetch_add(ns(ru.ru_utime).saturating_add(ns(ru.ru_stime)), Ordering::Relaxed);
        // ru_maxrss is in kilobytes on Linux and in bytes on macOS.
        let rss = if cfg!(target_os = "macos") { ru.ru_maxrss as u64 } else { (ru.ru_maxrss as u64).saturating_mul(1024) };
        self.peak.fetch_max(rss, Ordering::Relaxed);
    }

    /// Runs on a blocking thread: start the command, hand its output pipe
    /// back, wait for it, clean up its group, reap it. Returns the exit code
    /// (-1 when it was killed by a signal or could not be waited for).
    fn spawn_and_reap(&self, mut cmd: Command, program: &str, started: tokio::sync::oneshot::Sender<Result<std::io::PipeReader>>) -> i32 {
        let pipe = std::io::pipe().and_then(|(r, w)| {
            let w2 = w.try_clone()?;
            Ok((r, w, w2))
        });
        let (reader, out, err) = match pipe {
            Ok(p) => p,
            Err(e) => {
                let _ = started.send(Err(anyhow!("spawn {program}: could not create a pipe: {e}")));
                return -1;
            }
        };
        // stdout and stderr share one pipe, so their lines interleave as written.
        cmd.stdin(Stdio::null()).stdout(Stdio::from(out)).stderr(Stdio::from(err));
        let spawned = cmd.spawn();
        // The command holds our copies of the write end; drop it so the
        // reader sees end-of-file once the tree is done.
        drop(cmd);
        let child = match spawned {
            Ok(c) => c,
            Err(e) => {
                let _ = started.send(Err(anyhow!("spawn {program}: {e}")));
                return -1;
            }
        };
        let pid = child.id() as i32;
        self.members.lock().push(Member { pid, group: true });
        if started.send(Ok(reader)).is_err() {
            // Nobody is waiting for this command any more.
            unsafe {
                libc::kill(-pid, libc::SIGKILL);
            }
        }
        // Linux: wait for the exit but leave the leader a zombie, so its pid
        // (and so the group id) cannot be reused while the group is killed.
        // Elsewhere the leader is reaped first; the group id is then free for
        // the few microseconds until the kill below.
        #[cfg(target_os = "linux")]
        linux::wait_exit(pid);
        #[cfg(not(target_os = "linux"))]
        let reaped = reap(pid);
        {
            let mut members = self.members.lock();
            unsafe {
                libc::kill(-pid, libc::SIGKILL);
            }
            members.retain(|m| m.pid != pid);
        }
        #[cfg(target_os = "linux")]
        let reaped = reap(pid);
        let (code, usage) = reaped;
        if let Some(ru) = usage {
            self.account(&ru);
        }
        drop(child);
        code
    }
}

/// Reap `pid` with `wait4`: (exit code, resource usage of it and the
/// descendants it waited for).
fn reap(pid: i32) -> (i32, Option<libc::rusage>) {
    loop {
        let mut status: libc::c_int = 0;
        let mut ru: libc::rusage = unsafe { std::mem::zeroed() };
        let r = unsafe { libc::wait4(pid, &mut status, 0, &mut ru) };
        if r == pid {
            let code = if libc::WIFEXITED(status) { libc::WEXITSTATUS(status) } else { -1 };
            return (code, Some(ru));
        }
        if r == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
            continue;
        }
        return (-1, None);
    }
}

/// THRONG_JOB_MEMORY_GB in bytes, if set: the address-space cap for every
/// process a job starts.
fn job_memory_limit() -> Option<u64> {
    std::env::var("THRONG_JOB_MEMORY_GB").ok().and_then(|v| v.trim().parse::<f64>().ok()).filter(|g| *g > 0.0).map(|g| (g * (1u64 << 30) as f64) as u64)
}

fn build_command(spec: &Spawn<'_>, s: &Shared) -> Result<Command> {
    let policy = s.sandbox.lock().clone();
    #[cfg(target_os = "macos")]
    let mut cmd = match policy.as_deref().and_then(|p| crate::sandbox::macos::wrap(p, spec.program, spec.args)) {
        Some((prog, args)) => {
            let mut c = Command::new(prog);
            c.args(args);
            c
        }
        None => {
            let mut c = Command::new(spec.program);
            c.args(spec.args);
            c
        }
    };
    #[cfg(not(target_os = "macos"))]
    let mut cmd = {
        let mut c = Command::new(spec.program);
        c.args(spec.args);
        c
    };
    cmd.current_dir(spec.cwd);
    for (k, v) in spec.env {
        cmd.env(k, v);
    }
    if let Some(p) = &policy {
        let (set, remove) = p.job_env(spec.env);
        for k in remove {
            cmd.env_remove(k);
        }
        for (k, v) in set {
            cmd.env(k, v);
        }
    }
    headless(&mut cmd, spec.env);
    #[cfg(target_os = "linux")]
    let mut setup = match &policy {
        Some(p) => Some(crate::sandbox::linux::ChildSetup::new(p).map_err(|e| anyhow!("spawn {}: sandbox: {e}", spec.program))?),
        None => None,
    };
    let below_normal = s.below_normal;
    let cores = std::thread::available_parallelism().map(|n| n.get() as u64).unwrap_or(1);
    let cpu_secs: libc::rlim_t = spec.timeout.as_secs().saturating_add(60).saturating_mul(cores) as libc::rlim_t;
    let mem_bytes = job_memory_limit().map(|b| b as libc::rlim_t);
    #[cfg(target_os = "linux")]
    let cpuset = linux::cpu_set(*s.affinity.lock());
    #[cfg(target_os = "linux")]
    let parent = unsafe { libc::getpid() };
    // Only async-signal-safe calls between fork and exec.
    unsafe {
        cmd.pre_exec(move || {
            // Own session: own process group, no controlling terminal.
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            #[cfg(target_os = "linux")]
            {
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL as libc::c_ulong);
                if libc::getppid() != parent {
                    // throng is already gone.
                    libc::_exit(137);
                }
                if let Some(set) = &cpuset {
                    libc::sched_setaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), set);
                }
            }
            if below_normal {
                libc::setpriority(libc::PRIO_PROCESS, 0, 10);
            }
            let no_core = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
            libc::setrlimit(libc::RLIMIT_CORE, &no_core);
            soft_limit!(libc::RLIMIT_CPU, cpu_secs);
            if let Some(m) = mem_bytes {
                soft_limit!(libc::RLIMIT_AS, m);
            }
            // Last: Landlock and seccomp also restrict the steps above.
            #[cfg(target_os = "linux")]
            if let Some(s) = setup.as_mut() {
                s.apply()?;
            }
            Ok(())
        });
    }
    Ok(cmd)
}

/// The Unix stand-in for the hidden desktop: nothing a job starts can find a
/// display, a session bus or a browser.
fn headless(cmd: &mut Command, env: &[(String, String)]) {
    if std::env::var_os("THRONG_VISIBLE_JOBS").is_some() {
        return;
    }
    let given = |k: &str| env.iter().any(|(ek, _)| ek == k);
    for k in ["DISPLAY", "WAYLAND_DISPLAY", "WAYLAND_SOCKET", "MIR_SOCKET"] {
        if !given(k) {
            cmd.env_remove(k);
        }
    }
    if !given("DBUS_SESSION_BUS_ADDRESS") {
        // Set, not removed: unset, D-Bus clients fall back to $XDG_RUNTIME_DIR/bus.
        cmd.env("DBUS_SESSION_BUS_ADDRESS", "unix:path=/nonexistent/throng-no-session-bus");
    }
    if let Some(dir) = no_open_dir() {
        if !given("BROWSER") {
            cmd.env("BROWSER", dir.join("no-browser"));
        }
        let path: OsString = env.iter().rev().find(|(k, _)| k == "PATH").map(|(_, v)| OsString::from(v)).or_else(|| std::env::var_os("PATH")).unwrap_or_default();
        if let Ok(joined) = std::env::join_paths(std::iter::once(dir.to_path_buf()).chain(std::env::split_paths(&path))) {
            cmd.env("PATH", joined);
        }
    }
}

/// Programs that open a browser, a file manager or a desktop app. Inside a
/// job each one is a script that does nothing.
const OPENERS: &[&str] =
    &["no-browser", "xdg-open", "sensible-browser", "x-www-browser", "www-browser", "gnome-open", "gvfs-open", "kde-open", "kde-open5", "kde-open6", "exo-open", "wslview", "explorer.exe", "open"];
const NO_OP: &str = "#!/bin/sh\n# throng: jobs never open browsers or windows. THRONG_VISIBLE_JOBS=1 allows it.\nexit 0\n";

/// A directory of no-op openers, put first on every job's PATH. It lives in
/// the user's own runtime or cache directory, never in a shared /tmp.
fn no_open_dir() -> Option<&'static Path> {
    static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    DIR.get_or_init(|| {
        let base = std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .filter(|p| p.is_dir())
            .or_else(|| std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from).filter(|p| p.is_absolute()))
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))?;
        let dir = base.join("throng").join("no-open");
        match write_openers(&dir) {
            Ok(()) => Some(dir),
            Err(e) => {
                tracing::warn!("could not write the no-op openers in {}: {e}", dir.display());
                None
            }
        }
    })
    .as_deref()
}

fn write_openers(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(dir)?;
    for name in OPENERS {
        let p = dir.join(name);
        let current = std::fs::read(&p).map(|b| b == NO_OP.as_bytes()).unwrap_or(false);
        let executable = std::fs::metadata(&p).map(|m| m.permissions().mode() & 0o111 != 0).unwrap_or(false);
        if current && executable {
            continue;
        }
        // Write then rename, so a concurrent throng never runs a half-written script.
        let tmp = dir.join(format!(".{name}.{}", std::process::id()));
        std::fs::write(&tmp, NO_OP)?;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))?;
        std::fs::rename(&tmp, &p)?;
    }
    Ok(())
}

/// Run a process tree inside `job`, capturing merged stdout+stderr.
pub async fn run_in_job(job: &Arc<JobObject>, spec: Spawn<'_>, cancel: &tokio_util_cancel::Token) -> Result<Captured> {
    let start = Instant::now();
    let cmd = build_command(&spec, &job.s)?;
    let shared = job.s.clone();
    let program = spec.program.to_string();
    let (tx, rx) = tokio::sync::oneshot::channel();
    let mut wait = tokio::task::spawn_blocking(move || shared.spawn_and_reap(cmd, &program, tx));
    let output = match rx.await {
        Ok(Ok(r)) => r,
        Ok(Err(e)) => {
            let _ = wait.await;
            return Err(e);
        }
        Err(_) => {
            let _ = wait.await;
            return Err(anyhow!("spawn {}: the process thread ended early", spec.program));
        }
    };
    let clip = Arc::new(Mutex::new(Clip::new(16 * 1024, 1024 * 1024)));
    let c1 = clip.clone();
    let reader = tokio::task::spawn_blocking(move || {
        use std::io::BufRead;
        let mut r = std::io::BufReader::new(output);
        let mut buf = Vec::new();
        loop {
            buf.clear();
            match r.read_until(b'\n', &mut buf) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    let l = String::from_utf8_lossy(&buf);
                    c1.lock().push(l.trim_end_matches(['\r', '\n']));
                }
            }
        }
    });
    let mut killed = false;
    let mut timed_out = false;
    let code = tokio::select! {
        c = &mut wait => c.unwrap_or(-1),
        _ = tokio::time::sleep(spec.timeout) => { timed_out = true; job.terminate(); wait.await.unwrap_or(-1) }
        _ = cancel.cancelled() => { killed = true; job.terminate(); wait.await.unwrap_or(-1) }
    };
    // A descendant that left the group (setsid) can still hold the pipe.
    let _ = tokio::time::timeout(Duration::from_secs(5), reader).await;
    let (output, truncated) = std::mem::replace(&mut *clip.lock(), Clip::new(0, 0)).finish();
    let exit_code = if killed || timed_out { -1 } else { code };
    Ok(Captured { exit_code, output, truncated, wall: start.elapsed(), killed, timed_out })
}

#[cfg(target_os = "linux")]
mod linux {
    use super::Member;
    use std::collections::HashSet;

    pub struct Proc {
        pub pid: i32,
        pub ppid: i32,
        pub pgrp: i32,
        pub rss_pages: u64,
    }

    /// Every process on the machine, from /proc/<pid>/stat.
    pub fn snapshot() -> Vec<Proc> {
        let Ok(rd) = std::fs::read_dir("/proc") else { return Vec::new() };
        rd.flatten()
            .filter_map(|e| e.file_name().to_str()?.parse::<i32>().ok())
            .filter_map(|pid| {
                let s = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
                // The command name is in parentheses and may contain spaces.
                let rest = s.get(s.rfind(')')? + 1..)?;
                let f: Vec<&str> = rest.split_whitespace().collect();
                // proc(5) fields 4 (ppid), 5 (pgrp) and 24 (rss), counted from 3 (state).
                Some(Proc { pid, ppid: f.get(1)?.parse().ok()?, pgrp: f.get(2)?.parse().ok()?, rss_pages: f.get(21)?.parse().ok()? })
            })
            .collect()
    }

    /// The live processes of the job: its groups, the members themselves,
    /// and every descendant of those (including ones that called setsid).
    pub fn tree(members: &[Member], procs: &[Proc]) -> HashSet<i32> {
        let groups: HashSet<i32> = members.iter().filter(|m| m.group).map(|m| m.pid).collect();
        let roots: HashSet<i32> = members.iter().map(|m| m.pid).collect();
        let mut set: HashSet<i32> = procs.iter().filter(|p| groups.contains(&p.pgrp) || roots.contains(&p.pid)).map(|p| p.pid).collect();
        loop {
            let before = set.len();
            for p in procs {
                if set.contains(&p.ppid) {
                    set.insert(p.pid);
                }
            }
            if set.len() == before {
                break;
            }
        }
        set.retain(|&p| p > 1);
        set
    }

    pub fn page_size() -> u64 {
        let p = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        if p > 0 {
            p as u64
        } else {
            4096
        }
    }

    /// Block until `pid` exits, leaving it unreaped (a zombie).
    pub fn wait_exit(pid: i32) {
        loop {
            let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
            let r = unsafe { libc::waitid(libc::P_PID, pid as libc::id_t, &mut info, libc::WEXITED | libc::WNOWAIT) };
            if r == 0 || std::io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
                return;
            }
        }
    }

    pub fn cpu_set(mask: usize) -> Option<libc::cpu_set_t> {
        if mask == 0 {
            return None;
        }
        unsafe {
            let mut s: libc::cpu_set_t = std::mem::zeroed();
            libc::CPU_ZERO(&mut s);
            for i in 0..usize::BITS as usize {
                if mask & (1usize << i) != 0 {
                    libc::CPU_SET(i, &mut s);
                }
            }
            Some(s)
        }
    }

    /// The cores throng itself may run on.
    pub fn own_cpu_set() -> Option<libc::cpu_set_t> {
        unsafe {
            let mut s: libc::cpu_set_t = std::mem::zeroed();
            if libc::sched_getaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &mut s) == 0 {
                Some(s)
            } else {
                None
            }
        }
    }

    /// Pin every thread of `pid`.
    pub fn pin(pid: i32, set: &libc::cpu_set_t) {
        let Ok(rd) = std::fs::read_dir(format!("/proc/{pid}/task")) else { return };
        for tid in rd.flatten().filter_map(|e| e.file_name().to_str()?.parse::<i32>().ok()) {
            unsafe {
                libc::sched_setaffinity(tid, std::mem::size_of::<libc::cpu_set_t>(), set);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sh(script: &str) -> Vec<String> {
        vec!["-c".into(), script.into()]
    }

    async fn run(job: &Arc<JobObject>, args: &[String], env: &[(String, String)], timeout: Duration) -> Captured {
        let tok = tokio_util_cancel::Token::default();
        run_in_job(job, Spawn { program: "sh", args, cwd: &std::env::temp_dir(), env, timeout }, &tok).await.unwrap()
    }

    /// The command leads its own session and process group (setsid), so the
    /// group is the tree and there is no controlling terminal.
    #[tokio::test]
    async fn jobs_lead_their_own_group() {
        let job = Arc::new(JobObject::new(0, true).unwrap());
        let c = run(&job, &sh("echo pid=$$; echo pgid=$(ps -o pgid= -p $$ | tr -d ' '); echo nice=$(ps -o nice= -p $$ | tr -d ' ')"), &[], Duration::from_secs(30)).await;
        assert_eq!(c.exit_code, 0, "{}", c.output);
        let field = |k: &str| c.output.lines().find_map(|l| l.strip_prefix(k)).unwrap_or_default().to_string();
        assert_eq!(field("pgid="), field("pid="), "{}", c.output);
        assert_eq!(field("nice="), "10", "below-normal jobs run at nice 10: {}", c.output);
        assert!(job.peak_memory() > 0);
    }

    #[tokio::test]
    async fn jobs_see_no_display_and_no_browser() {
        let job = Arc::new(JobObject::new(0, false).unwrap());
        // DISPLAY may be set in the parent; the job must not see it.
        let c = run(&job, &sh("echo display=${DISPLAY:-none} wayland=${WAYLAND_DISPLAY:-none}; echo browser=$BROWSER; command -v xdg-open"), &[], Duration::from_secs(30)).await;
        assert!(c.output.contains("display=none wayland=none"), "{}", c.output);
        if no_open_dir().is_some() {
            assert!(c.output.contains("no-open/no-browser"), "{}", c.output);
            assert!(c.output.contains("no-open/xdg-open"), "{}", c.output);
        }
    }

    /// A background process left behind by the command is killed when the
    /// command exits, so it cannot hold the output pipe (or the machine).
    #[tokio::test]
    async fn stragglers_die_with_the_command() {
        let job = Arc::new(JobObject::new(0, false).unwrap());
        let t0 = Instant::now();
        let c = run(&job, &sh("sleep 60 & echo started"), &[], Duration::from_secs(30)).await;
        assert_eq!(c.exit_code, 0);
        assert!(c.output.contains("started"));
        assert!(t0.elapsed() < Duration::from_secs(10), "waited for the background sleep");
    }

    #[tokio::test]
    async fn timeout_kills_the_tree() {
        let job = Arc::new(JobObject::new(0, false).unwrap());
        let c = run(&job, &sh("sleep 60; echo unreachable"), &[], Duration::from_millis(500)).await;
        assert!(c.timed_out);
        assert_eq!(c.exit_code, -1);
        assert!(c.wall < Duration::from_secs(10));
        assert!(!c.output.contains("unreachable"));
    }

    #[tokio::test]
    async fn core_dumps_are_off() {
        let job = Arc::new(JobObject::new(0, false).unwrap());
        let c = run(&job, &sh("ulimit -c"), &[], Duration::from_secs(30)).await;
        assert_eq!(c.output.trim(), "0", "{}", c.output);
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn pins_to_the_job_lanes() {
        let own = linux::own_cpu_set().unwrap();
        let first = (0..usize::BITS as usize).find(|&i| unsafe { libc::CPU_ISSET(i, &own) }).unwrap();
        let job = Arc::new(JobObject::new(1usize << first, false).unwrap());
        let c = run(&job, &sh("grep Cpus_allowed_list /proc/self/status"), &[], Duration::from_secs(30)).await;
        assert!(c.output.trim().ends_with(&format!("\t{first}")), "{}", c.output);
    }
}
