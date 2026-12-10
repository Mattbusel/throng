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
    CreateProcessW, DeleteProcThreadAttributeList, GetExitCodeProcess, InitializeProcThreadAttributeList, UpdateProcThreadAttribute, WaitForSingleObject, CREATE_NO_WINDOW, CREATE_SUSPENDED,
    CREATE_UNICODE_ENVIRONMENT, EXTENDED_STARTUPINFO_PRESENT, INFINITE, LPPROC_THREAD_ATTRIBUTE_LIST, PROCESS_INFORMATION, PROC_THREAD_ATTRIBUTE_HANDLE_LIST, STARTF_USESTDHANDLES, STARTUPINFOEXW,
};

pub const DESKTOP_NAME: &str = "throng-jobs";

#[allow(dead_code)]
struct Desk(HDESK);
unsafe impl Send for Desk {}
unsafe impl Sync for Desk {}

/// Create (once) the private desktop. The handle stays open for the life of
/// the process so the desktop outlives every job. Returns None if Windows
/// refuses, in which case processes fall back to the normal desktop.
pub fn desktop() -> Option<&'static str> {
    static D: OnceLock<Option<Desk>> = OnceLock::new();
    let d = D.get_or_init(|| {
        if std::env::var_os("THRONG_VISIBLE_JOBS").is_some() {
            return None;
        }
        let name = wide(OsStr::new(DESKTOP_NAME));
        // GENERIC_ALL on the desktop object.
        let h = unsafe { CreateDesktopW(name.as_ptr(), std::ptr::null(), std::ptr::null(), 0, 0x1000_0000, std::ptr::null()) };
        if h.is_null() {
            tracing::warn!("could not create the hidden job desktop: {}", std::io::Error::last_os_error());
            None
        } else {
            Some(Desk(h))
        }
    });
    d.as_ref().map(|_| DESKTOP_NAME)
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

fn env_block(overrides: &[(String, String)]) -> Vec<u16> {
    let mut vars: Vec<(String, String)> = std::env::vars_os().map(|(k, v)| (k.to_string_lossy().to_string(), v.to_string_lossy().to_string())).collect();
    for (k, v) in overrides {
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

pub fn spawn_suspended(program: &str, args: &[String], cwd: &Path, env: &[(String, String)]) -> Result<HiddenChild> {
    let exe = resolve(program, env).ok_or_else(|| anyhow!("spawn {program}: program not found on PATH"))?;
    let is_script = exe.extension().map(|e| e.eq_ignore_ascii_case("bat") || e.eq_ignore_ascii_case("cmd")).unwrap_or(false);
    let (app, cmdline) = if is_script {
        let comspec = std::env::var("ComSpec").unwrap_or_else(|_| r"C:\Windows\System32\cmd.exe".into());
        let inner = command_line(&exe.to_string_lossy(), args);
        (PathBuf::from(&comspec), format!("\"{comspec}\" /d /s /c \"{inner}\""))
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
        let mut desk_w = desktop().map(|d| wide(OsStr::new(d)));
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
        let env_w = env_block(env);
        let cwd_w = wide(cwd.as_os_str());
        let mut pi: PROCESS_INFORMATION = std::mem::zeroed();
        let ok = CreateProcessW(
            app_w.as_ptr(),
            cmd_w.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            1,
            CREATE_SUSPENDED | CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT | EXTENDED_STARTUPINFO_PRESENT,
            env_w.as_ptr() as *const _,
            cwd_w.as_ptr(),
            &si.StartupInfo,
            &mut pi,
        );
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

    #[test]
    fn resolves_cmd_on_path() {
        let p = resolve("cmd", &[]).expect("cmd.exe on PATH");
        assert!(p.to_string_lossy().to_lowercase().ends_with("cmd.exe"));
    }
}
