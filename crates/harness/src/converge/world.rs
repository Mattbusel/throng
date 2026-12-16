//! Measuring and forking the observable world: workspace fingerprints,
//! workspace copies for concurrent experiments, probe execution and the
//! terminal probe.

use super::reality::{Probe, Reading, TerminalReading};
use anyhow::{Context, Result};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const SKIP: &[&str] = &[".git", "__pycache__", ".pytest_cache", ".throng", "target", "node_modules", ".mypy_cache", ".ruff_cache"];

fn skipped(name: &str) -> bool {
    SKIP.contains(&name)
}

fn files(root: &Path) -> Vec<PathBuf> {
    let mut out = vec![];
    let mut stack = vec![root.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if skipped(&name) {
                continue;
            }
            let p = e.path();
            match e.file_type() {
                Ok(t) if t.is_dir() => stack.push(p),
                Ok(t) if t.is_file() => out.push(p),
                _ => {}
            }
        }
    }
    out.sort();
    out
}

/// Content fingerprint of a workspace (paths and bytes; caches ignored).
pub fn fingerprint(root: &Path) -> String {
    let mut h = blake3::Hasher::new();
    for f in files(root) {
        let rel = f.strip_prefix(root).unwrap_or(&f).to_string_lossy().replace('\\', "/");
        h.update(rel.as_bytes());
        h.update(&[0]);
        if let Ok(b) = std::fs::read(&f) {
            h.update(&b);
        }
        h.update(&[1]);
    }
    h.finalize().to_hex()[..16].to_string()
}

/// Make `dst` an exact copy of `src` (files absent from `src` are removed).
pub fn mirror(src: &Path, dst: &Path) -> Result<()> {
    std::fs::create_dir_all(dst)?;
    let want: std::collections::BTreeSet<String> = files(src).iter().map(|f| f.strip_prefix(src).unwrap().to_string_lossy().to_string()).collect();
    for f in files(dst) {
        let rel = f.strip_prefix(dst).unwrap().to_string_lossy().to_string();
        if !want.contains(&rel) {
            let _ = std::fs::remove_file(&f);
        }
    }
    for rel in &want {
        let (a, b) = (src.join(rel), dst.join(rel));
        let same = std::fs::read(&b).ok().zip(std::fs::read(&a).ok()).is_some_and(|(x, y)| x == y);
        if !same {
            if let Some(p) = b.parent() {
                std::fs::create_dir_all(p)?;
            }
            std::fs::copy(&a, &b).with_context(|| format!("copy {}", a.display()))?;
        }
    }
    Ok(())
}

/// Changed paths between two workspaces.
pub fn changed(a: &Path, b: &Path) -> Vec<String> {
    let rel = |root: &Path| -> std::collections::BTreeMap<String, Vec<u8>> { files(root).into_iter().map(|f| (f.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/"), std::fs::read(&f).unwrap_or_default())).collect() };
    let (x, y) = (rel(a), rel(b));
    let mut out: Vec<String> = x.iter().filter(|(k, v)| y.get(*k) != Some(v)).map(|(k, _)| k.clone()).collect();
    out.extend(y.keys().filter(|k| !x.contains_key(*k)).cloned());
    out.sort();
    out.dedup();
    out
}

/// Unified-ish diff of changed text files, capped (shown to the reasoner).
pub fn diff_text(a: &Path, b: &Path, cap: usize) -> String {
    let mut s = String::new();
    for p in changed(a, b) {
        let old = std::fs::read_to_string(a.join(&p)).unwrap_or_default();
        let new = std::fs::read_to_string(b.join(&p)).unwrap_or_default();
        let d = similar::TextDiff::from_lines(&old, &new);
        s.push_str(&format!("--- {p}\n{}", d.unified_diff().context_radius(2)));
        if s.len() > cap {
            s.truncate(cap);
            s.push_str("\n[diff truncated]\n");
            break;
        }
    }
    s
}

pub fn tail(s: &str, n: usize) -> String {
    let c: Vec<char> = s.trim().chars().collect();
    if c.len() <= n {
        c.iter().collect()
    } else {
        c[c.len() - n..].iter().collect()
    }
}

/// Run a command with a timeout; returns (exit ok, combined output, timed out).
pub fn run_timed(mut cmd: Command, timeout: Duration) -> (Option<bool>, String) {
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return (None, format!("spawn failed: {e}")),
    };
    let mut out = child.stdout.take();
    let mut err = child.stderr.take();
    let ro = std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(o) = out.as_mut() {
            let _ = std::io::Read::read_to_string(o, &mut s);
        }
        s
    });
    let re = std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(o) = err.as_mut() {
            let _ = std::io::Read::read_to_string(o, &mut s);
        }
        s
    });
    let t0 = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) if t0.elapsed() > timeout => {
                kill_tree(&mut child);
                break None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(40)),
            Err(_) => break None,
        }
    };
    let text = format!("{}{}", ro.join().unwrap_or_default(), re.join().unwrap_or_default());
    match status {
        Some(s) => (Some(s.success()), text),
        None => (None, format!("{text}\n[timed out after {}s]", timeout.as_secs())),
    }
}

fn kill_tree(child: &mut std::process::Child) {
    #[cfg(windows)]
    {
        let _ = Command::new("taskkill").args(["/F", "/T", "/PID", &child.id().to_string()]).stdout(Stdio::null()).stderr(Stdio::null()).status();
    }
    let _ = child.kill();
    let _ = child.wait();
}

pub fn shell(cmdline: &str, cwd: &Path) -> Command {
    // cmd.exe: /S /C "..." keeps every quote inside the command line as written
    // (plain /C strips the outer pair and breaks quoted interpreter paths).
    #[cfg(windows)]
    let mut c = {
        use std::os::windows::process::CommandExt;
        let mut c = Command::new("cmd");
        c.raw_arg(format!("/S /C \"{cmdline}\""));
        c
    };
    #[cfg(not(windows))]
    let mut c = {
        let mut c = Command::new("sh");
        c.arg("-c").arg(cmdline);
        c
    };
    c.current_dir(cwd);
    c
}

/// Execute a probe against the workspace. The probe file lives outside the
/// workspace (agents cannot see or edit it); a probe that changes the
/// workspace is void.
pub fn read_probe(probe: &Probe, id: &str, ws: &Path, scratch: &Path, python: &str, timeout: Duration) -> Reading {
    read_probe_with(probe, id, ws, scratch, python, timeout, None)
}

/// [`read_probe`] with the origin world exposed as `CONVERGE_ORIGIN`.
pub fn read_probe_with(probe: &Probe, id: &str, ws: &Path, scratch: &Path, python: &str, timeout: Duration, origin: Option<&Path>) -> Reading {
    let _ = std::fs::create_dir_all(scratch);
    let before = fingerprint(ws);
    let mut cmd = if probe.lang == "shell" {
        shell(&probe.code, ws)
    } else {
        let file = scratch.join(format!("{}.py", sanitize(id)));
        if std::fs::write(&file, &probe.code).is_err() {
            return Reading { holds: None, tail: "could not write probe".into() };
        }
        let mut c = Command::new(python);
        c.arg(&file).current_dir(ws).env("PYTHONDONTWRITEBYTECODE", "1").env("PYTHONPATH", ws);
        c
    };
    if let Some(o) = origin {
        cmd.env("CONVERGE_ORIGIN", o);
    }
    let (ok, out) = run_timed(cmd, timeout);
    if fingerprint(ws) != before {
        return Reading { holds: None, tail: "probe modified the workspace; reading void".into() };
    }
    // A probe that crashes with an exception is not evidence either way,
    // unless it is an AssertionError (the condition was tested and failed).
    let holds = match ok {
        Some(true) => Some(true),
        Some(false) if out.contains("Traceback") && !out.contains("AssertionError") && !out.contains("SystemExit") => None,
        Some(false) => Some(false),
        None => None,
    };
    Reading { holds, tail: tail(&out, 600) }
}

pub fn sanitize(id: &str) -> String {
    id.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect()
}

/// Run the terminal probe and parse its test outcomes.
pub fn read_terminal(cmdline: &str, ws: &Path, timeout: Duration) -> TerminalReading {
    let mut c = shell(cmdline, ws);
    c.env("PYTHONDONTWRITEBYTECODE", "1");
    let (ok, out) = run_timed(c, timeout);
    parse_terminal(ok, &out)
}

pub fn parse_terminal(ok: Option<bool>, out: &str) -> TerminalReading {
    let counts = throng_engine::detect::parse_counts(out);
    let re = regex::Regex::new(r"(?m)^(?:FAILED|ERROR)\s+(\S+)").unwrap();
    let mut failing: Vec<String> = re.captures_iter(out).map(|c| c[1].to_string()).collect();
    failing.sort();
    failing.dedup();
    match counts {
        Some(c) => TerminalReading { passed: c.passed as u64, failed: c.failed as u64, failing, ran: true, tail: tail(out, 1500) },
        // No parsable counts: fall back to the exit status as one check.
        None => {
            let passed = u64::from(ok == Some(true));
            TerminalReading { passed, failed: 1 - passed, failing, ran: ok.is_some(), tail: tail(out, 1500) }
        }
    }
}

/// A compact view of the repository for the reasoner: file list with sizes,
/// and the full text of small source files up to a budget.
pub fn repo_view(ws: &Path, budget: usize) -> String {
    let fs = files(ws);
    let mut s = String::from("Files:\n");
    for f in &fs {
        let rel = f.strip_prefix(ws).unwrap().to_string_lossy().replace('\\', "/");
        let n = std::fs::metadata(f).map(|m| m.len()).unwrap_or(0);
        s.push_str(&format!("  {rel} ({n} bytes)\n"));
    }
    let mut srcs: Vec<&PathBuf> = fs.iter().filter(|f| matches!(f.extension().and_then(|e| e.to_str()), Some("py" | "rs" | "js" | "ts" | "go" | "toml" | "cfg" | "ini" | "md" | "json"))).collect();
    // Tests last: the reasoner should read the code under test first.
    srcs.sort_by_key(|f| f.to_string_lossy().contains("test"));
    for f in srcs {
        let rel = f.strip_prefix(ws).unwrap().to_string_lossy().replace('\\', "/");
        let Ok(t) = std::fs::read_to_string(f) else { continue };
        if s.len() + t.len() > budget {
            s.push_str(&format!("\n[{rel} omitted: budget]\n"));
            continue;
        }
        s.push_str(&format!("\n===== {rel} =====\n{t}\n"));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mirror_and_fingerprint_roundtrip() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(a.path().join("pkg")).unwrap();
        std::fs::write(a.path().join("pkg/x.py"), "x = 1\n").unwrap();
        std::fs::write(b.path().join("stale.py"), "old").unwrap();
        mirror(a.path(), b.path()).unwrap();
        assert_eq!(fingerprint(a.path()), fingerprint(b.path()));
        assert!(!b.path().join("stale.py").exists());
        std::fs::write(b.path().join("pkg/x.py"), "x = 2\n").unwrap();
        assert_eq!(changed(a.path(), b.path()), vec!["pkg/x.py".to_string()]);
    }

    #[test]
    fn shell_keeps_quoted_paths_with_spaces() {
        let d = tempfile::tempdir().unwrap();
        let sub = d.path().join("dir with space");
        std::fs::create_dir_all(&sub).unwrap();
        #[cfg(windows)]
        let (script, cmd) = (sub.join("ok.cmd"), format!("\"{}\" \"arg one\"", sub.join("ok.cmd").display()));
        #[cfg(not(windows))]
        let (script, cmd) = (sub.join("ok.sh"), format!("sh \"{}\" \"arg one\"", sub.join("ok.sh").display()));
        #[cfg(windows)]
        std::fs::write(&script, "@echo got %~1\r\n").unwrap();
        #[cfg(not(windows))]
        std::fs::write(&script, "echo got $1\n").unwrap();
        let (ok, out) = run_timed(shell(&cmd, d.path()), std::time::Duration::from_secs(20));
        assert_eq!(ok, Some(true), "{out}");
        assert!(out.contains("got arg one"), "{out}");
    }

    #[test]
    fn parses_pytest_failures() {
        let out = "FAILED tests/test_a.py::test_one - assert 1 == 2\n==== 1 failed, 3 passed in 0.10s ====\n";
        let t = parse_terminal(Some(false), out);
        assert_eq!((t.passed, t.failed), (3, 1));
        assert_eq!(t.failing, vec!["tests/test_a.py::test_one".to_string()]);
        assert!(!t.satisfied());
    }
}
