//! Windows: jobs run at low integrity level.
//!
//! A low-integrity process may not write any file, folder, registry key or
//! process of medium integrity (everything the user owns by default). The
//! job's own directories get a low label (inherited by everything created in
//! them), so the job can write there and nowhere else. The user's secret
//! files get a medium label with no-read-up, so a low-integrity job cannot
//! read them either; the user's own programs (medium) are not affected. A
//! low-integrity process also cannot open throng's process or read its
//! memory and environment.
//!
//! Not isolated on Windows: network (the offline environment is all that
//! stands in the way), reads elsewhere (strict behaves like standard), and
//! secret files created after the first job ran.
//!
//! Shared folders are never labelled low: that would let every
//! low-integrity process write them. A job that must write the cargo home
//! (the warm-up `cargo fetch`, a command granted the network) therefore runs
//! at normal integrity, with the secret environment still removed.

use super::{warn_once, Level, Policy};
use std::collections::HashSet;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use windows_sys::Win32::Foundation::{CloseHandle, LocalFree, HANDLE};
use windows_sys::Win32::Security::Authorization::{
    ConvertSecurityDescriptorToStringSecurityDescriptorW, ConvertStringSecurityDescriptorToSecurityDescriptorW, ConvertStringSidToSidW, GetNamedSecurityInfoW, SetNamedSecurityInfoW, SetSecurityInfo,
    SDDL_REVISION_1, SE_FILE_OBJECT, SE_WINDOW_OBJECT,
};
use windows_sys::Win32::Security::{
    DuplicateTokenEx, GetSecurityDescriptorSacl, SecurityImpersonation, SetTokenInformation, TokenIntegrityLevel, TokenPrimary, ACL, LABEL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
    TOKEN_ADJUST_DEFAULT, TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE, TOKEN_MANDATORY_LABEL, TOKEN_QUERY,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

/// SE_GROUP_INTEGRITY: the SID in a TOKEN_MANDATORY_LABEL is an integrity level.
const SE_GROUP_INTEGRITY: u32 = 0x20;

fn wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(std::iter::once(0)).collect()
}

pub(crate) fn describe(level: Level, offline: bool) -> String {
    let _ = level;
    let mut s = if low_token().is_some() { String::from("low integrity, secrets no-read-up") } else { String::from("low integrity unavailable: files not isolated") };
    if offline {
        s.push_str(", network not isolated");
    }
    s
}

/// A primary token like throng's own, at low integrity. Made once.
pub(crate) fn low_token() -> Option<HANDLE> {
    struct Tok(isize);
    static T: OnceLock<Option<Tok>> = OnceLock::new();
    T.get_or_init(|| unsafe {
        let mut own: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_DUPLICATE | TOKEN_QUERY | TOKEN_ADJUST_DEFAULT | TOKEN_ASSIGN_PRIMARY, &mut own) == 0 {
            warn_once("no-low-token", || format!("could not open throng's token: {}; jobs run at normal integrity", std::io::Error::last_os_error()));
            return None;
        }
        let mut dup: HANDLE = std::ptr::null_mut();
        let ok = DuplicateTokenEx(own, TOKEN_DUPLICATE | TOKEN_QUERY | TOKEN_ADJUST_DEFAULT | TOKEN_ASSIGN_PRIMARY, std::ptr::null(), SecurityImpersonation, TokenPrimary, &mut dup);
        CloseHandle(own);
        if ok == 0 {
            warn_once("no-low-token", || format!("could not copy throng's token: {}; jobs run at normal integrity", std::io::Error::last_os_error()));
            return None;
        }
        let mut sid: PSID = std::ptr::null_mut();
        let low = wide(OsStr::new("S-1-16-4096"));
        if ConvertStringSidToSidW(low.as_ptr(), &mut sid) == 0 {
            CloseHandle(dup);
            return None;
        }
        let mut tml: TOKEN_MANDATORY_LABEL = std::mem::zeroed();
        tml.Label.Sid = sid;
        tml.Label.Attributes = SE_GROUP_INTEGRITY;
        let len = std::mem::size_of::<TOKEN_MANDATORY_LABEL>() as u32 + windows_sys::Win32::Security::GetLengthSid(sid);
        let ok = SetTokenInformation(dup, TokenIntegrityLevel, &tml as *const _ as *const core::ffi::c_void, len);
        LocalFree(sid as _);
        if ok == 0 {
            warn_once("no-low-token", || format!("could not lower the job token: {}; jobs run at normal integrity", std::io::Error::last_os_error()));
            CloseHandle(dup);
            return None;
        }
        Some(Tok(dup as isize))
    })
    .as_ref()
    .map(|t| t.0 as HANDLE)
}

/// The SACL of an SDDL string such as `S:(ML;OICI;NW;;;LW)`, with the
/// descriptor that owns it (free with LocalFree).
unsafe fn label_acl(sddl: &str) -> Option<(PSECURITY_DESCRIPTOR, *mut ACL)> {
    let w = wide(OsStr::new(sddl));
    let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    if ConvertStringSecurityDescriptorToSecurityDescriptorW(w.as_ptr(), SDDL_REVISION_1, &mut sd, std::ptr::null_mut()) == 0 {
        return None;
    }
    let (mut present, mut defaulted) = (0, 0);
    let mut acl: *mut ACL = std::ptr::null_mut();
    if GetSecurityDescriptorSacl(sd, &mut present, &mut acl, &mut defaulted) == 0 || present == 0 {
        LocalFree(sd as _);
        return None;
    }
    Some((sd, acl))
}

/// The mandatory label of a file or folder as SDDL (`S:(ML;OICI;NW;;;LW)`),
/// empty when it has none.
fn current_label(path: &Path) -> Option<String> {
    unsafe {
        let w = wide(path.as_os_str());
        let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        let r = GetNamedSecurityInfoW(w.as_ptr(), SE_FILE_OBJECT, LABEL_SECURITY_INFORMATION, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), &mut sd);
        if r != 0 {
            return None;
        }
        let mut out: windows_sys::core::PWSTR = std::ptr::null_mut();
        let mut len = 0u32;
        let ok = ConvertSecurityDescriptorToStringSecurityDescriptorW(sd, SDDL_REVISION_1, LABEL_SECURITY_INFORMATION, &mut out, &mut len);
        LocalFree(sd as _);
        if ok == 0 || out.is_null() {
            return None;
        }
        let s = String::from_utf16_lossy(std::slice::from_raw_parts(out, len as usize)).trim_end_matches('\0').to_string();
        LocalFree(out as _);
        Some(s)
    }
}

/// Set a mandatory label on a file or folder; on a folder it is inherited
/// by everything below, including what is already there.
fn set_label(path: &Path, sddl: &str) -> std::io::Result<()> {
    unsafe {
        let Some((sd, acl)) = label_acl(sddl) else { return Err(std::io::Error::other("bad label")) };
        let w = wide(path.as_os_str());
        let r = SetNamedSecurityInfoW(w.as_ptr(), SE_FILE_OBJECT, LABEL_SECURITY_INFORMATION, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null(), acl);
        LocalFree(sd as _);
        if r != 0 {
            return Err(std::io::Error::from_raw_os_error(r as i32));
        }
        Ok(())
    }
}

/// Setting a label needs WRITE_OWNER. A folder made outside the user profile
/// (e.g. a data dir at `C:\\work`) inherits only Modify for Authenticated
/// Users, so labelling failed and every low-integrity job found no writable
/// temp dir ("No usable temporary directory found"). The owner may always
/// change the DACL: grant the current user full control on the folder, then
/// label it.
fn grant_owner_then_label(w: &Path, first: std::io::Error) -> std::io::Result<()> {
    if first.raw_os_error() != Some(5) {
        return Err(first);
    }
    let user = match (std::env::var("USERDOMAIN"), std::env::var("USERNAME")) {
        (Ok(d), Ok(u)) if !d.is_empty() && !u.is_empty() => format!("{d}\\{u}"),
        (_, Ok(u)) if !u.is_empty() => u,
        _ => return Err(first),
    };
    let ok = std::process::Command::new("icacls")
        .arg(w.to_string_lossy().trim_start_matches(r"\\?\"))
        .args(["/grant", &format!("{user}:(OI)(CI)F"), "/Q"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        return Err(first);
    }
    set_label(w, "S:(ML;OICI;NW;;;LW)")
}

/// Give throng's separate low-integrity job desktop a low label so jobs can
/// start on it. Never called on the shared desktop of normal jobs.
pub(crate) fn label_desktop(desk: isize) {
    unsafe {
        if let Some((sd, acl)) = label_acl("S:(ML;;NW;;;LW)") {
            SetSecurityInfo(desk as HANDLE, SE_WINDOW_OBJECT, LABEL_SECURITY_INFORMATION, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null(), acl);
            LocalFree(sd as _);
        }
    }
}

/// A folder other programs share: the cargo home, the home itself or a
/// folder above it. Never labelled low.
fn is_shared(dir: &Path) -> bool {
    let canon = |p: PathBuf| std::fs::canonicalize(&p).unwrap_or(p);
    let cargo = super::cargo_home_dir().map(canon);
    let home = super::home_dir().map(canon);
    cargo.as_deref() == Some(dir) || home.as_deref().is_some_and(|h| h.starts_with(dir)) || dir.parent().is_none()
}

/// Can `p`'s jobs run at low integrity? Not when they must write a shared
/// folder.
pub(crate) fn low_ok(p: &Policy) -> bool {
    let ok = !p.write.iter().any(|w| is_shared(w));
    if !ok {
        warn_once("medium-jobs", || "jobs that download (warm-up fetch, commands granted the network) write the cargo home and run at normal integrity on Windows".into());
    }
    ok
}

/// Remember a labelled path so `throng sandbox --reset-labels` can undo it.
fn record(p: &Policy, path: &Path) {
    use std::io::Write;
    let Some(file) = &p.record else { return };
    if let Some(dir) = file.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(file) {
        let _ = writeln!(f, "{}", path.display());
    }
}

/// Give `path` no label at all (its state before throng labelled it). On a
/// folder, labels its children inherited go too.
fn clear_label(path: &Path) -> std::io::Result<()> {
    unsafe {
        // An empty ACL, 8-byte aligned.
        let mut buf = [0u64; 8];
        let acl = buf.as_mut_ptr() as *mut ACL;
        if windows_sys::Win32::Security::InitializeAcl(acl, 64, 2) == 0 {
            return Err(std::io::Error::last_os_error());
        }
        let w = wide(path.as_os_str());
        let r = SetNamedSecurityInfoW(w.as_ptr(), SE_FILE_OBJECT, LABEL_SECURITY_INFORMATION, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null(), acl);
        if r != 0 {
            return Err(std::io::Error::from_raw_os_error(r as i32));
        }
        Ok(())
    }
}

/// Remove the label from `path` and everything below it.
fn clear_tree(path: &Path) -> std::io::Result<()> {
    clear_label(path)?;
    if path.is_dir() && !std::fs::symlink_metadata(path).map(|m| m.file_type().is_symlink()).unwrap_or(true) {
        if let Ok(rd) = std::fs::read_dir(path) {
            for e in rd.flatten() {
                let p = e.path();
                // Inherited labels went with the parent's; explicit ones stay until cleared.
                if current_label(&p).is_some_and(|l| l.contains("ML;")) || p.is_dir() {
                    let _ = clear_tree(&p);
                }
            }
        }
    }
    Ok(())
}

/// Undo every label recorded in `file`. Returns the paths cleared.
pub(crate) fn reset_labels(file: &Path) -> std::io::Result<Vec<PathBuf>> {
    let txt = match std::fs::read_to_string(file) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => return Err(e),
    };
    let mut paths: Vec<PathBuf> = txt.lines().map(str::trim).filter(|l| !l.is_empty()).map(PathBuf::from).collect();
    paths.sort();
    paths.dedup();
    let mut done = Vec::new();
    for p in paths {
        if p.exists() {
            clear_tree(&p)?;
            done.push(p);
        }
    }
    std::fs::remove_file(file)?;
    Ok(done)
}

/// Label the job's directories low (once each) and the user's secrets
/// no-read-up (once per process). Every label is recorded (see `record`).
pub(crate) fn prepare(p: &Policy) {
    p.prepared.get_or_init(|| {
        static DONE: parking_lot::Mutex<Option<HashSet<PathBuf>>> = parking_lot::Mutex::new(None);
        for w in &p.write {
            if DONE.lock().get_or_insert_with(HashSet::new).contains(w) || is_shared(w) {
                continue;
            }
            let _ = std::fs::create_dir_all(w);
            let low = current_label(w).is_some_and(|l| l.contains("LW") && l.contains("OICI"));
            if !low {
                record(p, w);
                if let Err(e) = set_label(w, "S:(ML;OICI;NW;;;LW)").or_else(|e| grant_owner_then_label(w, e)) {
                    warn_once("label-low", || format!("could not let jobs write {}: {e}", w.display()));
                    continue;
                }
            }
            DONE.lock().get_or_insert_with(HashSet::new).insert(w.clone());
        }
        for d in p.deny_read.iter().filter(|_| p.label_secrets) {
            if DONE.lock().get_or_insert_with(HashSet::new).contains(d) || !d.exists() {
                continue;
            }
            let guarded = current_label(d).is_some_and(|l| l.contains("NR"));
            if !guarded {
                record(p, d);
                let sddl = if d.is_dir() { "S:(ML;OICI;NWNR;;;ME)" } else { "S:(ML;;NWNR;;;ME)" };
                if let Err(e) = set_label(d, sddl) {
                    warn_once("label-secret", || format!("could not hide {} from jobs: {e}", d.display()));
                    continue;
                }
            }
            DONE.lock().get_or_insert_with(HashSet::new).insert(d.clone());
        }
    });
}
