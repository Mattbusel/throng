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

use anyhow::{anyhow, Result};
use std::path::Path;
#[cfg(not(windows))]
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};
#[cfg(not(windows))]
use tokio::io::{AsyncBufReadExt, BufReader};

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
pub async fn run_in_job(job: &Arc<JobObject>, spec: Spawn<'_>, cancel: &tokio_util_cancel::Token) -> Result<Captured> {
    let start = Instant::now();
    let mut child = crate::hidden::spawn_suspended(spec.program, spec.args, spec.cwd, spec.env)?;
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

#[cfg(not(windows))]
pub async fn run_in_job(job: &Arc<JobObject>, spec: Spawn<'_>, cancel: &tokio_util_cancel::Token) -> Result<Captured> {
    let mut cmd = tokio::process::Command::new(spec.program);
    cmd.args(spec.args)
        .current_dir(spec.cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    for (k, v) in spec.env {
        cmd.env(k, v);
    }
    let start = Instant::now();
    let mut child = cmd.spawn().map_err(|e| anyhow!("spawn {}: {e}", spec.program))?;
    job.adopt(&child)?;
    let clip = Arc::new(parking_lot::Mutex::new(Clip::new(16 * 1024, 1024 * 1024)));
    let out = child.stdout.take().unwrap();
    let err = child.stderr.take().unwrap();
    let c1 = clip.clone();
    let t1 = tokio::spawn(async move {
        let mut r = BufReader::new(out).lines();
        while let Ok(Some(l)) = r.next_line().await {
            c1.lock().push(&l);
        }
    });
    let c2 = clip.clone();
    let t2 = tokio::spawn(async move {
        let mut r = BufReader::new(err).lines();
        while let Ok(Some(l)) = r.next_line().await {
            c2.lock().push(&l);
        }
    });
    let mut killed = false;
    let mut timed_out = false;
    let status = tokio::select! {
        s = child.wait() => s.ok(),
        _ = tokio::time::sleep(spec.timeout) => { timed_out = true; job.terminate(); child.wait().await.ok() }
        _ = cancel.cancelled() => { killed = true; job.terminate(); child.wait().await.ok() }
    };
    let _ = tokio::time::timeout(Duration::from_secs(5), t1).await;
    let _ = tokio::time::timeout(Duration::from_secs(5), t2).await;
    let (output, truncated) = std::mem::replace(&mut *clip.lock(), Clip::new(0, 0)).finish();
    let exit_code = status.and_then(|s| s.code()).unwrap_or(-1);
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
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Thread32First, Thread32Next, TH32CS_SNAPTHREAD, THREADENTRY32,
    };
    use windows_sys::Win32::System::JobObjects::*;
    use windows_sys::Win32::System::Threading::{OpenThread, ResumeThread, THREAD_SUSPEND_RESUME};

    pub struct JobObject {
        handle: HANDLE,
        state: parking_lot::Mutex<(usize, bool)>,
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
            let j = JobObject { handle, state: parking_lot::Mutex::new((affinity, below_normal)) };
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
                SetInformationJobObject(
                    self.handle,
                    JobObjectBasicUIRestrictions,
                    &ui as *const _ as *const core::ffi::c_void,
                    std::mem::size_of::<JOBOBJECT_BASIC_UI_RESTRICTIONS>() as u32,
                );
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

#[cfg(not(windows))]
mod imp {
    use super::*;
    pub struct JobObject {
        pids: parking_lot::Mutex<Vec<u32>>,
        affinity: parking_lot::Mutex<usize>,
    }
    impl JobObject {
        pub fn new(affinity: usize, _below_normal: bool) -> Result<JobObject> {
            Ok(JobObject { pids: Default::default(), affinity: parking_lot::Mutex::new(affinity) })
        }
        pub fn set_affinity(&self, mask: usize) -> Result<()> {
            *self.affinity.lock() = mask;
            Ok(())
        }
        pub fn affinity(&self) -> usize {
            *self.affinity.lock()
        }
        pub fn adopt(&self, child: &tokio::process::Child) -> Result<()> {
            if let Some(p) = child.id() {
                self.pids.lock().push(p);
            }
            Ok(())
        }
        pub fn terminate(&self) {
            for p in self.pids.lock().iter() {
                let _ = std::process::Command::new("kill").arg("-9").arg(p.to_string()).status();
            }
        }
        pub fn cpu_time(&self) -> Duration {
            Duration::ZERO
        }
        pub fn peak_memory(&self) -> u64 {
            0
        }
    }
}

pub use imp::JobObject;

pub fn mask_of(lanes: &[usize]) -> usize {
    lanes.iter().fold(0usize, |m, &i| if i < usize::BITS as usize { m | (1usize << i) } else { m })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn runs_captures_and_accounts() {
        let job = Arc::new(JobObject::new(mask_of(&[0]), true).unwrap());
        let (prog, args): (&str, Vec<String>) = if cfg!(windows) {
            ("cmd", vec!["/C".into(), "echo hello && echo oops 1>&2 && exit 3".into()])
        } else {
            ("sh", vec!["-c".into(), "echo hello; echo oops 1>&2; exit 3".into()])
        };
        let dir = std::env::temp_dir();
        let tok = tokio_util_cancel::Token::default();
        let c = run_in_job(&job, Spawn { program: prog, args: &args, cwd: &dir, env: &[], timeout: Duration::from_secs(30) }, &tok)
            .await
            .unwrap();
        assert_eq!(c.exit_code, 3);
        assert!(c.output.contains("hello"));
        assert!(c.output.contains("oops"));
        job.set_affinity(mask_of(&[0, 1])).unwrap();
    }

    #[tokio::test]
    async fn cancel_kills_tree() {
        let job = Arc::new(JobObject::new(0, true).unwrap());
        let (prog, args): (&str, Vec<String>) = if cfg!(windows) {
            ("cmd", vec!["/C".into(), "ping -n 30 127.0.0.1 >NUL".into()])
        } else {
            ("sh", vec!["-c".into(), "sleep 30".into()])
        };
        let dir = std::env::temp_dir();
        let tok = tokio_util_cancel::Token::default();
        let t2 = tok.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            t2.cancel();
        });
        let c = run_in_job(&job, Spawn { program: prog, args: &args, cwd: &dir, env: &[], timeout: Duration::from_secs(60) }, &tok)
            .await
            .unwrap();
        assert!(c.killed);
        assert!(c.wall < Duration::from_secs(10));
    }
}

#[cfg(all(test, windows))]
mod desktop_tests {
    use super::*;

    /// The child reports the desktop it was started on; it must be throng's.
    #[tokio::test]
    async fn jobs_run_on_the_hidden_desktop() {
        let job = Arc::new(JobObject::new(0, false).unwrap());
        let script = r#"Add-Type -Namespace T -Name D -MemberDefinition '[DllImport("user32.dll")] public static extern IntPtr GetThreadDesktop(uint id); [DllImport("kernel32.dll")] public static extern uint GetCurrentThreadId(); [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern bool GetUserObjectInformationW(IntPtr h, int i, System.Text.StringBuilder b, int n, out int need);'; $b = New-Object System.Text.StringBuilder 256; $n = 0; [void][T.D]::GetUserObjectInformationW([T.D]::GetThreadDesktop([T.D]::GetCurrentThreadId()), 2, $b, 512, [ref]$n); 'DESKTOP=' + $b.ToString()"#;
        let args: Vec<String> = vec!["-NoProfile".into(), "-NonInteractive".into(), "-Command".into(), script.into()];
        let tok = tokio_util_cancel::Token::default();
        let c = run_in_job(&job, Spawn { program: "powershell", args: &args, cwd: &std::env::temp_dir(), env: &[], timeout: Duration::from_secs(60) }, &tok).await.unwrap();
        assert!(c.output.contains(&format!("DESKTOP={}", crate::hidden::DESKTOP_NAME)), "child reported: {}", c.output);
    }
}

#[cfg(all(test, windows))]
mod isolation_probe {
    use super::*;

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
