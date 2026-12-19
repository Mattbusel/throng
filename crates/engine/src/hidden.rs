//! Windows: start job processes on a private, invisible desktop.
//!
//! Test suites and agent commands sometimes open windows: a web server test
//! that runs `start http://localhost:PORT`, a GUI smoke test, an error dialog.
//! With twenty agents that is a browser tab every few seconds on the user's
//! screen. Every engine process is therefore created with
//! `STARTUPINFO.lpDesktop` pointing at a desktop throng owns and never shows.
//! Anything started from there inherits that desktop, so the browser, the
//! dialog and the window all land where nobody can see them, and the job
//! object kills them when the job ends.
//!
//! std/tokio cannot set `lpDesktop`, so this is a small CreateProcessW wrapper
//! with its own argv quoting, environment block and an explicit inheritable
//! handle list (so concurrent spawns never leak each other's pipe ends).

use anyhow::{anyhow, Result};
use std::ffi::OsStr;
use std::fs::File;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::FromRawHandle;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use windows_sys::Win32::Foundation::{CloseHandle, SetHandleInformation, GENERIC_READ, GENERIC_WRITE, HANDLE, HANDLE_FLAG_INHERIT, WAIT_OBJECT_0};
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
use windows_sys::Win32::Storage::FileSystem::{CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING};
use windows_sys::Win32::System::Pipes::CreatePipe;
use windows_sys::Win32::System::StationsAndDesktops::{CreateDesktopW, HDESK};
use windows_sys::Win32::System::Threading::{
    CreateProcessAsUserW, CreateProcessW, DeleteProcThreadAttributeList, GetExitCodeProcess, InitializeProcThreadAttributeList, UpdateProcThreadAttribute, WaitForSingleObject, CREATE_NO_WINDOW,
    CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, EXTENDED_STARTUPINFO_PRESENT, INFINITE, LPPROC_THREAD_ATTRIBUTE_LIST, PROCESS_INFORMATION, PROC_THREAD_ATTRIBUTE_HANDLE_LIST, STARTF_USESTDHANDLES,
    STARTUPINFOEXW,
};

/// Name of the hidden desktop normal jobs run on. Every throng process on
/// the machine shares it, so nothing here ever changes its security.
pub const DESKTOP_NAME: &str = "throng-jobs";

/// The hidden desktop this process uses: `THRONG_JOB_DESKTOP` when set
/// (tests use their own), else `throng-jobs`. Unit tests always get a
/// per-process name.
pub fn desktop_name() -> String {
    if let Some(n) = std::env::var("THRONG_JOB_DESKTOP").ok().map(|n| n.trim().to_string()).filter(|n| !n.is_empty() && !n.contains(['\\', '/'])) {
        return n;
    }
    if cfg!(test) {
        format!("throng-jobs-test-{}", std::process::id())
    } else {
        DESKTOP_NAME.to_string()
    }
}

#[allow(dead_code)]
struct Desk(HDESK);
unsafe impl Send for Desk {}
unsafe impl Sync for Desk {}

/// Create (once) the private desktop for normal jobs. The handle stays open
/// for the life of the process so the desktop outlives every job. Returns
/// None if Windows refuses, in which case processes fall back to the normal
/// desktop.
pub fn desktop() -> Option<&'static str> {
    static D: OnceLock<Option<(Desk, String)>> = OnceLock::new();
    D.get_or_init(|| open_desktop(desktop_name(), false)).as_ref().map(|(_, n)| n.as_str())
}

/// The separate hidden desktop for sandboxed (low-integrity) jobs,
/// `<name>-low`, labelled low so they can use it. The shared desktop of
/// normal jobs is never touched.
pub fn low_desktop() -> Option<&'static str> {
    static D: OnceLock<Option<(Desk, String)>> = OnceLock::new();
    D.get_or_init(|| open_desktop(format!("{}-low", desktop_name()), true)).as_ref().map(|(_, n)| n.as_str())
}

fn open_desktop(name: String, low: bool) -> Option<(Desk, String)> {
    if std::env::var_os("THRONG_VISIBLE_JOBS").is_some() {
        return None;
    }
    let w = wide(OsStr::new(&name));
    // GENERIC_ALL on the desktop object.
    let h = unsafe { CreateDesktopW(w.as_ptr(), std::ptr::null(), std::ptr::null(), 0, 0x1000_0000, std::ptr::null()) };
    if h.is_null() {
        tracing::warn!("could not create the hidden job desktop {name}: {}", std::io::Error::last_os_error());
        return None;
    }
    if low {
        crate::sandbox::windows::label_desktop(h as isize);
    }
    Some((Desk(h), name))
}

fn wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(std::iter::once(0)).collect()
}

/// MSVC argv quoting (the rules CommandLineToArgvW and the CRT use).
fn quote_into(arg: &str, out: &mut String) {
    if !arg.is_empty() && !arg.contains([' ', '\t', '\n', '\u{b}', '"']) {
        out.push_str(arg);
        return;
    }
    out.push('"');
    let mut bs = 0usize;
    for c in arg.chars() {
        match c {
            '\\' => bs += 1,
            '"' => {
                out.extend(std::iter::repeat('\\').take(bs * 2 + 1));
                out.push('"');
                bs = 0;
            }
            _ => {
                out.extend(std::iter::repeat('\\').take(bs));
                out.push(c);
                bs = 0;
            }
        }
    }
    out.extend(std::iter::repeat('\\').take(bs * 2));
    out.push('"');
}

pub fn command_line(program: &str, args: &[String]) -> String {
    let mut s = String::new();
    quote_into(program, &mut s);
    for a in args {
        s.push(' ');
        quote_into(a, &mut s);
    }
    s
}

/// The command line of `cmd /C <line>`: `"<cmd.exe>" /d /s /c "<line>"`.
/// cmd.exe does not read its command line by the MSVC rules: the `\"` that
/// [`command_line`] writes for a quote inside an argument is two characters to
/// it, so `"C:/py/python.exe" -m pytest` ran as `\"C:/py/python.exe\" -m
/// pytest` and failed ("is not recognized"), and `pytest -k "a or b"` passed
/// `"a` and `b"` to pytest. With /s cmd drops the first and the last quote
/// and runs the rest as it is written; /d skips AutoRun commands from the
/// registry.
pub fn cmd_c_line(cmd_exe: &str, line: &str) -> String {
    let mut s = String::new();
    quote_into(cmd_exe, &mut s);
    s.push_str(" /d /s /c \"");
    s.push_str(line);
    s.push('"');
    s
}

/// Resolve a bare program name against PATH and PATHEXT, the way a shell would,
/// using the PATH the child will see. Never searches the working directory.
pub fn resolve(program: &str, env: &[(String, String)]) -> Option<PathBuf> {
    let p = Path::new(program);
    if p.components().count() > 1 || p.is_absolute() {
        return Some(p.to_path_buf());
    }
    let path = env.iter().rev().find(|(k, _)| k.eq_ignore_ascii_case("PATH")).map(|(_, v)| v.clone()).or_else(|| std::env::var("PATH").ok()).unwrap_or_default();
    let exts: Vec<String> = if p.extension().is_some() {
        vec![String::new()]
    } else {
        std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into()).split(';').filter(|e| !e.is_empty()).map(|e| e.to_ascii_lowercase()).collect()
    };
    for dir in std::env::split_paths(&path) {
        for e in &exts {
            let cand = dir.join(format!("{program}{e}"));
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    None
}

fn env_block(overrides: &[(String, String)], sandbox: Option<&crate::sandbox::Policy>) -> Vec<u16> {
    let mut vars: Vec<(String, String)> = std::env::vars_os().map(|(k, v)| (k.to_string_lossy().to_string(), v.to_string_lossy().to_string())).collect();
    let mut overrides = overrides.to_vec();
    if let Some(p) = sandbox {
        let (set, remove) = p.job_env(&overrides);
        vars.retain(|(k, _)| !remove.iter().any(|r| r.eq_ignore_ascii_case(k)));
        overrides.extend(set);
    }
    for (k, v) in &overrides {
        vars.retain(|(ek, _)| !ek.eq_ignore_ascii_case(k));
        vars.push((k.clone(), v.clone()));
    }
    vars.sort_by(|a, b| a.0.to_uppercase().cmp(&b.0.to_uppercase()));
    let mut out = Vec::new();
    for (k, v) in vars {
        if k.is_empty() || k.contains('=') && !k.starts_with('=') {
            continue;
        }
        out.extend(OsStr::new(&format!("{k}={v}")).encode_wide());
        out.push(0);
    }
    out.push(0);
    out
}

/// A suspended child on the hidden desktop. stdout and stderr share one pipe.
pub struct HiddenChild {
    pub process: HANDLE,
    pub pid: u32,
    pub output: Option<File>,
}
unsafe impl Send for HiddenChild {}
unsafe impl Sync for HiddenChild {}

impl Drop for HiddenChild {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.process);
        }
    }
}

impl HiddenChild {
    /// Block until the process exits; returns its exit code.
    pub fn wait_blocking(&self) -> i32 {
        unsafe {
            if WaitForSingleObject(self.process, INFINITE) != WAIT_OBJECT_0 {
                return -1;
            }
            let mut code = 0u32;
            if GetExitCodeProcess(self.process, &mut code) == 0 {
                return -1;
            }
            code as i32
        }
    }
}

/// Start `program` suspended on the hidden desktop. With a sandbox policy it
/// runs at low integrity (see `sandbox::windows`), without the user's secret
/// environment variables.
pub fn spawn_suspended(program: &str, args: &[String], cwd: &Path, env: &[(String, String)], sandbox: Option<&crate::sandbox::Policy>) -> Result<HiddenChild> {
    let exe = resolve(program, env).ok_or_else(|| anyhow!("spawn {program}: program not found on PATH"))?;
    let token = match sandbox {
        Some(p) => {
            crate::sandbox::windows::prepare(p);
            if crate::sandbox::windows::low_ok(p) {
                crate::sandbox::windows::low_token()
            } else {
                None
            }
        }
        None => None,
    };
    let is_script = exe.extension().map(|e| e.eq_ignore_ascii_case("bat") || e.eq_ignore_ascii_case("cmd")).unwrap_or(false);
    let is_cmd = exe.file_name().is_some_and(|n| n.eq_ignore_ascii_case("cmd.exe"));
    let (app, cmdline) = if is_script {
        let comspec = std::env::var("ComSpec").unwrap_or_else(|_| r"C:\Windows\System32\cmd.exe".into());
        let inner = command_line(&exe.to_string_lossy(), args);
        (PathBuf::from(&comspec), format!("\"{comspec}\" /d /s /c \"{inner}\""))
    } else if let (true, [c, line]) = (is_cmd, args) {
        if c.eq_ignore_ascii_case("/c") {
            (exe.clone(), cmd_c_line(&exe.to_string_lossy(), line))
        } else {
            (exe.clone(), command_line(&exe.to_string_lossy(), args))
        }
    } else {
        (exe.clone(), command_line(&exe.to_string_lossy(), args))
    };
    unsafe {
        let mut sa: SECURITY_ATTRIBUTES = std::mem::zeroed();
        sa.nLength = std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32;
        sa.bInheritHandle = 1;
        let mut read: HANDLE = std::ptr::null_mut();
        let mut write: HANDLE = std::ptr::null_mut();
        if CreatePipe(&mut read, &mut write, &sa, 0) == 0 {
            return Err(anyhow!("CreatePipe: {}", std::io::Error::last_os_error()));
        }
        SetHandleInformation(read, HANDLE_FLAG_INHERIT, 0);
        let nul = wide(OsStr::new("NUL"));
        let stdin = CreateFileW(nul.as_ptr(), GENERIC_READ | GENERIC_WRITE, FILE_SHARE_READ | FILE_SHARE_WRITE, &sa, OPEN_EXISTING, 0, std::ptr::null_mut());
        let cleanup = |r: HANDLE, w: HANDLE, i: HANDLE| {
            CloseHandle(r);
            CloseHandle(w);
            if !i.is_null() && i as isize != -1 {
                CloseHandle(i);
            }
        };
        if stdin.is_null() || stdin as isize == -1 {
            cleanup(read, write, stdin);
            return Err(anyhow!("open NUL: {}", std::io::Error::last_os_error()));
        }
        // Only these two handles may be inherited, whatever else is inheritable right now.
        let mut inherit = [write, stdin];
        let mut size = 0usize;
        InitializeProcThreadAttributeList(std::ptr::null_mut(), 1, 0, &mut size);
        let mut attr_buf = vec![0u8; size];
        let attrs = attr_buf.as_mut_ptr() as LPPROC_THREAD_ATTRIBUTE_LIST;
        if InitializeProcThreadAttributeList(attrs, 1, 0, &mut size) == 0 {
            cleanup(read, write, stdin);
            return Err(anyhow!("InitializeProcThreadAttributeList: {}", std::io::Error::last_os_error()));
        }
        if UpdateProcThreadAttribute(attrs, 0, PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize, inherit.as_mut_ptr() as *const _, std::mem::size_of_val(&inherit), std::ptr::null_mut(), std::ptr::null())
            == 0
        {
            DeleteProcThreadAttributeList(attrs);
            cleanup(read, write, stdin);
            return Err(anyhow!("UpdateProcThreadAttribute: {}", std::io::Error::last_os_error()));
        }
        let desk = if token.is_some() { low_desktop() } else { desktop() };
        let mut desk_w = desk.map(|d| wide(OsStr::new(d)));
        let mut si: STARTUPINFOEXW = std::mem::zeroed();
        si.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
        si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        si.StartupInfo.hStdInput = stdin;
        si.StartupInfo.hStdOutput = write;
        si.StartupInfo.hStdError = write;
        if let Some(d) = desk_w.as_mut() {
            si.StartupInfo.lpDesktop = d.as_mut_ptr();
        }
        si.lpAttributeList = attrs;
        let app_w = wide(app.as_os_str());
        let mut cmd_w = wide(OsStr::new(&cmdline));
        let env_w = env_block(env, sandbox);
        let cwd_w = wide(cwd.as_os_str());
        let mut pi: PROCESS_INFORMATION = std::mem::zeroed();
        let flags = CREATE_SUSPENDED | CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT | EXTENDED_STARTUPINFO_PRESENT;
        let ok = match token {
            Some(t) => CreateProcessAsUserW(t, app_w.as_ptr(), cmd_w.as_mut_ptr(), std::ptr::null(), std::ptr::null(), 1, flags, env_w.as_ptr() as *const _, cwd_w.as_ptr(), &si.StartupInfo, &mut pi),
            None => CreateProcessW(app_w.as_ptr(), cmd_w.as_mut_ptr(), std::ptr::null(), std::ptr::null(), 1, flags, env_w.as_ptr() as *const _, cwd_w.as_ptr(), &si.StartupInfo, &mut pi),
        };
        let err = std::io::Error::last_os_error();
        DeleteProcThreadAttributeList(attrs);
        CloseHandle(write);
        CloseHandle(stdin);
        if ok == 0 {
            CloseHandle(read);
            return Err(anyhow!("spawn {program}: {err}"));
        }
        CloseHandle(pi.hThread);
        Ok(HiddenChild { process: pi.hProcess, pid: pi.dwProcessId, output: Some(File::from_raw_handle(read as _)) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting_matches_msvc_rules() {
        assert_eq!(command_line("a", &["b c".into(), "".into(), r#"x"y"#.into(), r"d\".into(), r"e\f".into()]), r#"a "b c" "" "x\"y" d\ e\f"#);
        assert_eq!(command_line("a", &[r"tail\ ".into()]), r#"a "tail\ ""#);
        assert_eq!(command_line("a", &[r#"q\"#.to_string() + " "]), r#"a "q\ ""#);
    }

    /// `cmd /C` gets its line as written: a quote inside it stays a quote.
    #[test]
    fn cmd_gets_its_line_as_written() {
        assert_eq!(
            cmd_c_line(r"C:\Windows\System32\cmd.exe", r#""C:/py env/python.exe" -m pytest -k "a or b" tests"#),
            r#"C:\Windows\System32\cmd.exe /d /s /c ""C:/py env/python.exe" -m pytest -k "a or b" tests""#
        );
        assert_eq!(cmd_c_line(r"C:\Program Files\cmd.exe", "echo hi"), r#""C:\Program Files\cmd.exe" /d /s /c "echo hi""#);
    }

    #[test]
    fn resolves_cmd_on_path() {
        let p = resolve("cmd", &[]).expect("cmd.exe on PATH");
        assert!(p.to_string_lossy().to_lowercase().ends_with("cmd.exe"));
    }
}
