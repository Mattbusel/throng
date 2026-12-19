//! Process execution inside an OS job object.
//!
//! Every engine job runs in its own Windows job object. That gives us three
//! things plain child processes do not:
//! * the whole process tree (cargo, rustc, linkers, test binaries) can be
//!   pinned to a set of cores, and that set can be changed while it runs;
//! * cancelling a stale speculative job kills the entire tree at once;
//! * exact CPU time accounting for everything the job spawned.
//!
//! Children are started with `CREATE_NO_WINDOW` on a hidden desktop, so
//! nothing ever flashes a console or opens a window on the user's screen.
//!
//! On Unix a job is a set of process groups instead; see `proc_unix.rs`.

#[cfg(windows)]
use anyhow::anyhow;
// run_in_job (the spawn-retry wrapper) is shared by both platforms.
use anyhow::Result;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
#[cfg(windows)]
use std::time::Instant;

#[derive(Clone, Debug, Default)]
pub struct Captured {
    pub exit_code: i32,
    pub output: String,
    pub truncated: bool,
    pub wall: Duration,
    pub killed: bool,
    pub timed_out: bool,
}

/// Keeps the head and the tail of a stream, which is where compiler errors
/// and test summaries live.
struct Clip {
    head: String,
    tail: std::collections::VecDeque<String>,
    tail_bytes: usize,
    head_max: usize,
    tail_max: usize,
    dropped: bool,
}

impl Clip {
    fn new(head_max: usize, tail_max: usize) -> Clip {
        Clip { head: String::new(), tail: Default::default(), tail_bytes: 0, head_max, tail_max, dropped: false }
    }
    fn push(&mut self, line: &str) {
        if self.head.len() + line.len() + 1 <= self.head_max && self.tail.is_empty() {
            self.head.push_str(line);
            self.head.push('\n');
            return;
        }
        self.tail.push_back(line.to_string());
        self.tail_bytes += line.len() + 1;
        while self.tail_bytes > self.tail_max {
            if let Some(l) = self.tail.pop_front() {
                self.tail_bytes -= l.len() + 1;
                self.dropped = true;
            } else {
                break;
            }
        }
    }
    fn finish(self) -> (String, bool) {
        let mut s = self.head;
        if self.dropped {
            s.push_str("\n... [output clipped by throng] ...\n");
        }
        for l in self.tail {
            s.push_str(&l);
            s.push('\n');
        }
        (s, self.dropped)
    }
}

#[derive(Clone, Copy)]
pub struct Spawn<'a> {
    pub program: &'a str,
    pub args: &'a [String],
    pub cwd: &'a Path,
    pub env: &'a [(String, String)],
    pub timeout: Duration,
}

/// Run a process tree inside `job`, capturing merged stdout+stderr.
///
/// On Windows the process starts on throng's hidden desktop (see `hidden`), so
/// nothing a test or command opens (browser tabs, dialogs, windows) reaches
/// the user's screen.
#[cfg(windows)]
async fn run_in_job_once(job: &Arc<JobObject>, spec: Spawn<'_>, cancel: &tokio_util_cancel::Token) -> Result<Captured> {
    let start = Instant::now();
    let sandbox = job.sandbox();
    let mut child = crate::hidden::spawn_suspended(spec.program, spec.args, spec.cwd, spec.env, sandbox.as_deref())?;
    let output = child.output.take().expect("pipe");
    let child = Arc::new(child);
    job.adopt_raw(child.process as isize, child.pid)?;
    let clip = Arc::new(parking_lot::Mutex::new(Clip::new(16 * 1024, 1024 * 1024)));
    let c1 = clip.clone();
    // Blocking reader: ends when every process holding the pipe has exited.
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
    let waiter = child.clone();
    let mut wait = tokio::task::spawn_blocking(move || waiter.wait_blocking());
    let mut killed = false;
    let mut timed_out = false;
    let code = tokio::select! {
        c = &mut wait => c.unwrap_or(-1),
        _ = tokio::time::sleep(spec.timeout) => { timed_out = true; job.terminate(); wait.await.unwrap_or(-1) }
        _ = cancel.cancelled() => { killed = true; job.terminate(); wait.await.unwrap_or(-1) }
    };
    // A grandchild that outlives the command (a server a test forgot to stop)
    // can hold the pipe open; the job object reaps it when the job ends.
    let _ = tokio::time::timeout(Duration::from_secs(5), reader).await;
    let (output, truncated) = std::mem::replace(&mut *clip.lock(), Clip::new(0, 0)).finish();
    let exit_code = if killed || timed_out { -1 } else { code };
    Ok(Captured { exit_code, output, truncated, wall: start.elapsed(), killed, timed_out })
}

/// Minimal cancellation token (avoids pulling in tokio-util).
pub mod tokio_util_cancel {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use tokio::sync::Notify;

    #[derive(Clone, Default)]
    pub struct Token {
        inner: Arc<(AtomicBool, Notify)>,
    }
    impl Token {
        pub fn cancel(&self) {
            self.inner.0.store(true, Ordering::SeqCst);
            self.inner.1.notify_waiters();
        }
        pub fn is_cancelled(&self) -> bool {
            self.inner.0.load(Ordering::SeqCst)
        }
        pub async fn cancelled(&self) {
            loop {
                let n = self.inner.1.notified();
                if self.is_cancelled() {
                    return;
                }
                n.await;
            }
        }
    }
}

#[cfg(windows)]
mod imp {
    use super::*;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, Thread32First, Thread32Next, TH32CS_SNAPTHREAD, THREADENTRY32};
    use windows_sys::Win32::System::JobObjects::*;
    use windows_sys::Win32::System::Threading::{OpenThread, ResumeThread, THREAD_SUSPEND_RESUME};

    pub struct JobObject {
        handle: HANDLE,
        state: parking_lot::Mutex<(usize, bool)>,
        sandbox: parking_lot::Mutex<Option<Arc<crate::sandbox::Policy>>>,
        /// (per-process, per-job) committed-memory caps in bytes; 0 is none.
        mem: parking_lot::Mutex<(u64, u64)>,
        /// Completion port that receives the job's memory-limit messages.
        port: parking_lot::Mutex<HANDLE>,
        mem_events: std::sync::atomic::AtomicU64,
    }
    unsafe impl Send for JobObject {}
    unsafe impl Sync for JobObject {}

    const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;

    impl JobObject {
        pub fn new(affinity: usize, below_normal: bool) -> Result<JobObject> {
            let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
            if handle.is_null() {
                return Err(anyhow!("CreateJobObjectW failed: {}", std::io::Error::last_os_error()));
            }
            let j = JobObject {
                handle,
                state: parking_lot::Mutex::new((affinity, below_normal)),
                sandbox: parking_lot::Mutex::new(None),
                mem: parking_lot::Mutex::new((0, 0)),
                port: parking_lot::Mutex::new(std::ptr::null_mut()),
                mem_events: Default::default(),
            };
            j.apply()?;
            Ok(j)
        }

        fn apply(&self) -> Result<()> {
            let (affinity, below) = *self.state.lock();
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
            let mut flags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            if affinity != 0 {
                flags |= JOB_OBJECT_LIMIT_AFFINITY;
                info.BasicLimitInformation.Affinity = affinity;
            }
            if below {
                flags |= JOB_OBJECT_LIMIT_PRIORITY_CLASS;
                info.BasicLimitInformation.PriorityClass = BELOW_NORMAL_PRIORITY_CLASS;
            }
            let (per_proc, per_job) = *self.mem.lock();
            if per_proc != 0 {
                flags |= JOB_OBJECT_LIMIT_PROCESS_MEMORY;
                info.ProcessMemoryLimit = per_proc as usize;
            }
            if per_job != 0 {
                flags |= JOB_OBJECT_LIMIT_JOB_MEMORY;
                info.JobMemoryLimit = per_job as usize;
            }
            info.BasicLimitInformation.LimitFlags = flags;
            let ok = unsafe {
                SetInformationJobObject(
                    self.handle,
                    JobObjectExtendedLimitInformation,
                    &info as *const _ as *const core::ffi::c_void,
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                )
            };
            if ok == 0 {
                return Err(anyhow!("SetInformationJobObject failed: {}", std::io::Error::last_os_error()));
            }
            // Nothing inside a job may reach a window, DDE conversation or
            // global atom owned by a process outside it. That is how a
            // `start http://...` would hand its URL to the user's running
            // browser; with this it cannot, and the hidden desktop keeps
            // anything the job opens itself out of sight.
            let ui = JOBOBJECT_BASIC_UI_RESTRICTIONS {
                UIRestrictionsClass: JOB_OBJECT_UILIMIT_HANDLES
                    | JOB_OBJECT_UILIMIT_GLOBALATOMS
                    | JOB_OBJECT_UILIMIT_DESKTOP
                    | JOB_OBJECT_UILIMIT_EXITWINDOWS
                    | JOB_OBJECT_UILIMIT_SYSTEMPARAMETERS
                    | JOB_OBJECT_UILIMIT_DISPLAYSETTINGS
                    | JOB_OBJECT_UILIMIT_READCLIPBOARD
                    | JOB_OBJECT_UILIMIT_WRITECLIPBOARD,
            };
            // Off by default: UI restrictions stop any process in the job from
            // creating nested jobs, which breaks real tools (cargo-nextest,
            // Chrome, Electron, test harnesses). The hidden desktop alone keeps
            // `start http://...` out of the user's browser (verified). Opt in
            // to the extra layer with THRONG_UI_LIMITS=1.
            if std::env::var_os("THRONG_UI_LIMITS").is_none() {
                return Ok(());
            }
            unsafe {
                SetInformationJobObject(self.handle, JobObjectBasicUIRestrictions, &ui as *const _ as *const core::ffi::c_void, std::mem::size_of::<JOBOBJECT_BASIC_UI_RESTRICTIONS>() as u32);
            }
            Ok(())
        }

        /// Re-pin every process in the job to a new set of cores, live.
        pub fn set_affinity(&self, mask: usize) -> Result<()> {
            self.state.lock().0 = mask;
            self.apply()
        }

        pub fn affinity(&self) -> usize {
            self.state.lock().0
        }

        /// Cap the committed memory of each process and of the whole job.
        /// A process that tries to go past it has the allocation refused;
        /// each such attempt is counted by [`JobObject::memory_events`].
        pub fn set_memory_limit(&self, per_process: u64, per_job: u64) -> Result<()> {
            use windows_sys::Win32::System::IO::CreateIoCompletionPort;
            *self.mem.lock() = (per_process, per_job);
            self.apply()?;
            let mut port = self.port.lock();
            if port.is_null() {
                let p = unsafe { CreateIoCompletionPort(INVALID_HANDLE_VALUE, std::ptr::null_mut(), 0, 1) };
                if p.is_null() {
                    return Err(anyhow!("CreateIoCompletionPort failed: {}", std::io::Error::last_os_error()));
                }
                let assoc = JOBOBJECT_ASSOCIATE_COMPLETION_PORT { CompletionKey: std::ptr::null_mut(), CompletionPort: p };
                let ok = unsafe {
                    SetInformationJobObject(
                        self.handle,
                        JobObjectAssociateCompletionPortInformation,
                        &assoc as *const _ as *const core::ffi::c_void,
                        std::mem::size_of::<JOBOBJECT_ASSOCIATE_COMPLETION_PORT>() as u32,
                    )
                };
                if ok == 0 {
                    unsafe { CloseHandle(p) };
                    return Err(anyhow!("could not attach a completion port: {}", std::io::Error::last_os_error()));
                }
                *port = p;
            }
            Ok(())
        }

        /// How many times a process in the job hit a memory cap so far.
        pub fn memory_events(&self) -> u64 {
            use windows_sys::Win32::System::IO::{GetQueuedCompletionStatus, OVERLAPPED};
            const PROCESS_MEMORY_LIMIT: u32 = 9;
            const JOB_MEMORY_LIMIT: u32 = 10;
            let port = *self.port.lock();
            if !port.is_null() {
                loop {
                    let (mut msg, mut key, mut ov): (u32, usize, *mut OVERLAPPED) = (0, 0, std::ptr::null_mut());
                    let ok = unsafe { GetQueuedCompletionStatus(port, &mut msg, &mut key, &mut ov, 0) };
                    if ok == 0 && ov.is_null() {
                        break;
                    }
                    if msg == PROCESS_MEMORY_LIMIT || msg == JOB_MEMORY_LIMIT {
                        self.mem_events.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    }
                }
            }
            self.mem_events.load(std::sync::atomic::Ordering::Relaxed)
        }

        /// Run every process this job starts from now on inside `policy`
        /// (`None`: no OS sandbox).
        pub fn set_sandbox(&self, policy: Option<Arc<crate::sandbox::Policy>>) {
            *self.sandbox.lock() = policy;
        }

        pub fn sandbox(&self) -> Option<Arc<crate::sandbox::Policy>> {
            self.sandbox.lock().clone()
        }

        /// Put a suspended child into the job, then let it run. Because the
        /// child is still suspended, nothing it spawns can escape the job.
        pub fn adopt(&self, child: &tokio::process::Child) -> Result<()> {
            let ph = child.raw_handle().ok_or_else(|| anyhow!("child has no handle"))? as isize;
            let pid = child.id().ok_or_else(|| anyhow!("child has no pid"))?;
            self.adopt_raw(ph, pid)
        }

        pub fn adopt_raw(&self, ph: isize, pid: u32) -> Result<()> {
            let ph = ph as HANDLE;
            let ok = unsafe { AssignProcessToJobObject(self.handle, ph) };
            if ok == 0 {
                let e = std::io::Error::last_os_error();
                resume_process(pid);
                return Err(anyhow!("AssignProcessToJobObject failed: {e}"));
            }
            resume_process(pid);
            Ok(())
        }

        pub fn terminate(&self) {
            unsafe {
                TerminateJobObject(self.handle, 1);
            }
        }

        /// Total user+kernel CPU time of every process that ever ran in the job.
        pub fn cpu_time(&self) -> Duration {
            let mut info: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = unsafe { std::mem::zeroed() };
            let ok = unsafe {
                QueryInformationJobObject(
                    self.handle,
                    JobObjectBasicAccountingInformation,
                    &mut info as *mut _ as *mut core::ffi::c_void,
                    std::mem::size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 {
                return Duration::ZERO;
            }
            let t = (info.TotalUserTime + info.TotalKernelTime).max(0) as u64;
            Duration::from_nanos(t * 100)
        }

        /// Peak committed memory of the job, in bytes.
        pub fn peak_memory(&self) -> u64 {
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
            let ok = unsafe {
                QueryInformationJobObject(
                    self.handle,
                    JobObjectExtendedLimitInformation,
                    &mut info as *mut _ as *mut core::ffi::c_void,
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 {
                0
            } else {
                info.PeakJobMemoryUsed as u64
            }
        }
    }

    impl Drop for JobObject {
        fn drop(&mut self) {
            unsafe {
                CloseHandle(self.handle);
                let port = *self.port.lock();
                if !port.is_null() {
                    CloseHandle(port);
                }
            }
        }
    }

    fn resume_process(pid: u32) {
        unsafe {
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
            if snap == INVALID_HANDLE_VALUE {
                return;
            }
            let mut te: THREADENTRY32 = std::mem::zeroed();
            te.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;
            if Thread32First(snap, &mut te) != 0 {
                loop {
                    if te.th32OwnerProcessID == pid {
                        let th = OpenThread(THREAD_SUSPEND_RESUME, 0, te.th32ThreadID);
                        if !th.is_null() {
                            ResumeThread(th);
                            CloseHandle(th);
                        }
                    }
                    if Thread32Next(snap, &mut te) == 0 {
                        break;
                    }
                }
            }
            CloseHandle(snap);
        }
    }
}

#[cfg(unix)]
#[path = "proc_unix.rs"]
mod imp;
#[cfg(unix)]
use imp::run_in_job as run_in_job_once;

pub use imp::JobObject;

/// Run a process tree inside `job`, capturing merged stdout+stderr.
///
/// A spawn that fails because the executable is momentarily locked (a linker
/// still closing it, an antivirus scan of a fresh binary: Windows "being used
/// by another process", os error 32; Unix ETXTBSY "Text file busy") is retried
/// with backoff instead of being reported as the code's failure.
pub async fn run_in_job(job: &Arc<JobObject>, spec: Spawn<'_>, cancel: &tokio_util_cancel::Token) -> Result<Captured> {
    let mut attempt = 0u32;
    loop {
        match run_in_job_once(job, spec, cancel).await {
            Err(e) if attempt < 6 && is_transient_spawn_error(&format!("{e:#}")) && !cancel.is_cancelled() => {
                attempt += 1;
                tokio::time::sleep(Duration::from_millis(50u64 << attempt)).await;
            }
            r => return r,
        }
    }
}

/// True for spawn errors caused by a file lock rather than the program.
pub fn is_transient_spawn_error(msg: &str) -> bool {
    let m = msg.to_ascii_lowercase();
    m.starts_with("spawn ")
        && (m.contains("os error 32")
            || m.contains("being used by another process")
            || m.contains("os error 26")
            || m.contains("text file busy")
            || m.contains("os error 5)")
            || m.contains("access is denied"))
}

pub fn mask_of(lanes: &[usize]) -> usize {
    lanes.iter().fold(0usize, |m, &i| if i < usize::BITS as usize { m | (1usize << i) } else { m })
}

/// Start `cmd` as the leader of its own process group (Unix), so that
/// `JobObject::adopt` followed by `terminate`, or dropping the job, stops
/// everything it started. On Windows, start the child suspended instead and
/// let `adopt` resume it inside the job.
pub fn own_group(cmd: &mut tokio::process::Command) {
    #[cfg(unix)]
    cmd.process_group(0);
    #[cfg(not(unix))]
    let _ = cmd;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[tokio::test]
    async fn runs_captures_and_accounts() {
        let job = Arc::new(JobObject::new(mask_of(&[0]), true).unwrap());
        let (prog, args): (&str, Vec<String>) =
            if cfg!(windows) { ("cmd", vec!["/C".into(), "echo hello && echo oops 1>&2 && exit 3".into()]) } else { ("sh", vec!["-c".into(), "echo hello; echo oops 1>&2; exit 3".into()]) };
        let dir = std::env::temp_dir();
        let tok = tokio_util_cancel::Token::default();
        let c = run_in_job(&job, Spawn { program: prog, args: &args, cwd: &dir, env: &[], timeout: Duration::from_secs(30) }, &tok).await.unwrap();
        assert_eq!(c.exit_code, 3);
        assert!(c.output.contains("hello"));
        assert!(c.output.contains("oops"));
        job.set_affinity(mask_of(&[0, 1])).unwrap();
    }

    /// A quoted program path and a quoted argument reach the program as
    /// written. On Windows `cmd /C` got `\"C:\...\cmd.exe\"` and failed with
    /// "is not recognized" (seen on a v1 dev task: the agent's
    /// `"C:/.../python.exe" -m pytest ...` never ran).
    #[tokio::test]
    async fn a_quoted_command_runs_as_written() {
        let job = Arc::new(JobObject::new(0, true).unwrap());
        let dir = std::env::temp_dir();
        let tok = tokio_util_cancel::Token::default();
        let (prog, line) = if cfg!(windows) {
            let comspec = std::env::var("ComSpec").unwrap_or_else(|_| r"C:\Windows\System32\cmd.exe".into());
            ("cmd", format!("\"{comspec}\" /c echo quoted ok& echo \"a b\""))
        } else {
            ("sh", "\"/bin/sh\" -c 'echo quoted ok'; echo '\"a b\"'".to_string())
        };
        let args = vec![if cfg!(windows) { "/C".to_string() } else { "-c".to_string() }, line];
        let c = run_in_job(&job, Spawn { program: prog, args: &args, cwd: &dir, env: &[], timeout: Duration::from_secs(30) }, &tok).await.unwrap();
        assert_eq!(c.exit_code, 0, "{}", c.output);
        assert!(c.output.contains("quoted ok"), "{}", c.output);
        assert!(c.output.contains("\"a b\""), "the quoted argument kept its quotes: {}", c.output);
    }

    #[tokio::test]
    async fn cancel_kills_tree() {
        let job = Arc::new(JobObject::new(0, true).unwrap());
        let (prog, args): (&str, Vec<String>) = if cfg!(windows) { ("cmd", vec!["/C".into(), "ping -n 30 127.0.0.1 >NUL".into()]) } else { ("sh", vec!["-c".into(), "sleep 30".into()]) };
        let dir = std::env::temp_dir();
        let tok = tokio_util_cancel::Token::default();
        let t2 = tok.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            t2.cancel();
        });
        let c = run_in_job(&job, Spawn { program: prog, args: &args, cwd: &dir, env: &[], timeout: Duration::from_secs(60) }, &tok).await.unwrap();
        assert!(c.killed);
        assert!(c.wall < Duration::from_secs(10));
    }
}

/// Limit the memory of the processes `cmd` starts, and of what they start.
/// Unix: `RLIMIT_DATA` (private writable memory; address space that is only
/// reserved does not count, so runtimes that reserve a lot still start).
/// Windows limits the job instead: see `JobObject::set_memory_limit`.
pub fn limit_memory(cmd: &mut tokio::process::Command, bytes: u64) {
    #[cfg(unix)]
    unsafe {
        cmd.pre_exec(move || {
            let l = libc::rlimit { rlim_cur: bytes as libc::rlim_t, rlim_max: bytes as libc::rlim_t };
            libc::setrlimit(libc::RLIMIT_DATA, &l);
            Ok(())
        });
    }
    #[cfg(not(unix))]
    let _ = (cmd, bytes);
}

#[cfg(all(test, windows))]
mod memory_tests {
    use super::*;
    use std::sync::Arc;

    /// A process that allocates past the cap is refused and counted; the
    /// runner and the job carry on.
    #[tokio::test]
    async fn allocation_past_the_cap_is_refused_and_counted() {
        let job = Arc::new(JobObject::new(0, false).unwrap());
        job.set_memory_limit(1 << 30, 1 << 30).unwrap();
        let args: Vec<String> = vec!["-NoProfile".into(), "-NonInteractive".into(), "-Command".into(), "try { $a = [byte[]]::new(1900000000); 'ALLOCATED' } catch { 'REFUSED' }".into()];
        let tok = tokio_util_cancel::Token::default();
        let c = run_in_job(&job, Spawn { program: "powershell", args: &args, cwd: &std::env::temp_dir(), env: &[], timeout: Duration::from_secs(120) }, &tok).await.unwrap();
        assert!(!c.output.contains("ALLOCATED"), "output: {}", c.output);
        assert!(job.memory_events() >= 1, "output: {}", c.output);
        // The job still runs things afterwards.
        let args: Vec<String> = vec!["/C".into(), "echo fine".into()];
        let c = run_in_job(&job, Spawn { program: "cmd", args: &args, cwd: &std::env::temp_dir(), env: &[], timeout: Duration::from_secs(30) }, &tok).await.unwrap();
        assert!(c.output.contains("fine"));
    }
}

#[cfg(all(test, windows))]
mod desktop_tests {
    use super::*;
    use std::sync::Arc;

    /// The child reports the desktop it was started on; it must be throng's.
    #[tokio::test]
    async fn jobs_run_on_the_hidden_desktop() {
        let job = Arc::new(JobObject::new(0, false).unwrap());
        let script = r#"Add-Type -Namespace T -Name D -MemberDefinition '[DllImport("user32.dll")] public static extern IntPtr GetThreadDesktop(uint id); [DllImport("kernel32.dll")] public static extern uint GetCurrentThreadId(); [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern bool GetUserObjectInformationW(IntPtr h, int i, System.Text.StringBuilder b, int n, out int need);'; $b = New-Object System.Text.StringBuilder 256; $n = 0; [void][T.D]::GetUserObjectInformationW([T.D]::GetThreadDesktop([T.D]::GetCurrentThreadId()), 2, $b, 512, [ref]$n); 'DESKTOP=' + $b.ToString()"#;
        let args: Vec<String> = vec!["-NoProfile".into(), "-NonInteractive".into(), "-Command".into(), script.into()];
        let tok = tokio_util_cancel::Token::default();
        let c = run_in_job(&job, Spawn { program: "powershell", args: &args, cwd: &std::env::temp_dir(), env: &[], timeout: Duration::from_secs(60) }, &tok).await.unwrap();
        assert!(c.output.contains(&format!("DESKTOP={}", crate::hidden::desktop_name())), "child reported: {}", c.output);
    }
}

#[cfg(all(test, windows))]
mod isolation_probe {
    use super::*;
    use std::sync::Arc;

    /// Manual probe (`cargo test -- --ignored isolation`): what EOT's web
    /// server does on start. Must not reach the user's browser.
    #[tokio::test]
    #[ignore]
    async fn start_url_stays_inside_the_job() {
        let job = Arc::new(JobObject::new(0, false).unwrap());
        let args: Vec<String> = vec!["/C".into(), "start http://127.0.0.1:9/throng-isolation-test".into()];
        let tok = tokio_util_cancel::Token::default();
        let c = run_in_job(&job, Spawn { program: "cmd", args: &args, cwd: &std::env::temp_dir(), env: &[], timeout: Duration::from_secs(30) }, &tok).await.unwrap();
        println!("cmd exit {} output {:?}", c.exit_code, c.output);
        tokio::time::sleep(Duration::from_secs(4)).await;
        println!("job cpu {:?}", job.cpu_time());
    }
}
