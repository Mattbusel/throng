//! macOS: a Seatbelt profile run through `/usr/bin/sandbox-exec`.
//!
//! The profile starts from `(allow default)` so toolchains keep working
//! (process launch, Mach lookups, sysctls) and then takes away: file writes
//! outside the job's directories, reads and writes of the user's secrets,
//! (strict) file contents under the home outside the repo and toolchains,
//! and (offline) outbound network except loopback and Unix sockets.
//! Seatbelt applies the last matching rule, so the secret rules come last.

#[cfg(target_os = "macos")]
use super::warn_once;
#[cfg_attr(not(target_os = "macos"), allow(unused_imports))]
use super::{Level, Policy};
use std::path::Path;

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";

/// Quote a path for a Seatbelt string literal.
fn lit(p: &Path) -> String {
    let s = p.to_string_lossy();
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        if c == '"' || c == '\\' {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    out
}

/// The Seatbelt profile for `p`.
pub(crate) fn profile(p: &Policy) -> String {
    let mut s = String::from("(version 1)\n(allow default)\n");
    s.push_str("(deny file-write*)\n(allow file-write*\n");
    for w in &p.write {
        s.push_str(&format!("  (subpath {})\n", lit(w)));
    }
    for d in ["/dev/null", "/dev/zero", "/dev/tty", "/dev/dtracehelper", "/dev/ptmx", "/dev/random", "/dev/urandom"] {
        s.push_str(&format!("  (literal \"{d}\")\n"));
    }
    s.push_str("  (subpath \"/dev/fd\")\n  (regex #\"^/dev/ttys[0-9]+$\"))\n");
    if let (Some(roots), Some(home)) = (&p.read, &p.home) {
        // Strict: nothing under the home but the repo and the toolchains.
        // Metadata stays readable so paths still resolve. One deny rule
        // with the exceptions inside it: an allow rule here would compete
        // with the secret rule below (CI showed the allow winning).
        s.push_str(&format!("(deny file-read-data (require-all (subpath {}) (require-not (require-any\n", lit(home)));
        for r in roots.iter().chain(p.write.iter()) {
            s.push_str(&format!("  (subpath {})\n", lit(r)));
        }
        s.push_str("))))\n");
    }
    if p.loopback_only {
        s.push_str("(deny network-outbound)\n(allow network-outbound (remote ip \"localhost:*\"))\n(allow network-outbound (remote unix-socket))\n");
    }
    if !p.deny_read.is_empty() {
        s.push_str("(deny file-read* file-write*\n");
        for d in &p.deny_read {
            s.push_str(&format!("  (subpath {})\n", lit(d)));
        }
        s.push_str(")\n");
    }
    s
}

/// Does `sandbox-exec` work here? It fails inside another sandbox.
#[cfg(target_os = "macos")]
pub(crate) fn available() -> bool {
    static OK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *OK.get_or_init(|| {
        let ok = std::process::Command::new(SANDBOX_EXEC)
            .args(["-p", "(version 1)(allow default)", "/usr/bin/true"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if !ok {
            warn_once("no-seatbelt", || format!("{SANDBOX_EXEC} does not work here (already inside a sandbox?): jobs run without the OS sandbox"));
        }
        ok
    })
}

/// The program and arguments that run `program args` inside `p`'s sandbox.
#[cfg(target_os = "macos")]
pub(crate) fn wrap(p: &Policy, program: &str, args: &[String]) -> Option<(String, Vec<String>)> {
    if !available() {
        return None;
    }
    let mut a = vec!["-p".to_string(), profile(p), program.to_string()];
    a.extend(args.iter().cloned());
    Some((SANDBOX_EXEC.to_string(), a))
}

#[cfg(target_os = "macos")]
pub(crate) fn describe(level: Level, offline: bool) -> String {
    if !available() {
        return "seatbelt unavailable: not enforced".into();
    }
    let mut s = String::from("seatbelt");
    if offline {
        s.push_str(", loopback only");
    }
    if level == Level::Strict {
        s.push_str(", home reads limited");
    }
    s
}

#[cfg(test)]
mod tests {
    use super::super::{JobDirs, Policy};
    use super::*;

    #[test]
    fn profile_denies_secrets_last_and_limits_network() {
        let d = tempfile::tempdir().unwrap();
        let dirs = JobDirs { work: d.path().join("w\"x"), home: Some(d.path().join("home")), ..Default::default() };
        let p = Policy::new(Level::Strict, &dirs, true).unwrap();
        let s = profile(&p);
        assert!(s.starts_with("(version 1)\n(allow default)\n(deny file-write*)"), "{s}");
        assert!(s.contains("w\\\"x"), "quotes are escaped: {s}");
        assert!(s.contains("(allow network-outbound (remote ip \"localhost:*\"))"), "{s}");
        assert!(s.contains("(deny file-read-data (require-all (subpath"), "{s}");
        assert!(!s.contains("(allow file-read"), "no read allows that could beat the secret rule: {s}");
        let secrets = s.rfind("(deny file-read* file-write*").unwrap();
        assert!(secrets > s.find("(deny file-read-data").unwrap(), "secret rules come last: {s}");
        assert!(s[secrets..].contains(".ssh"), "{s}");
    }
}
