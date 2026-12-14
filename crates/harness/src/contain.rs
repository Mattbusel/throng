//! Containment of the scripts a model session writes and runs.
//!
//! A session (a headless Claude Code run, in `throng eval` and `throng run`)
//! and everything it starts live in one OS job: a Windows job object with a
//! per-process and a per-job memory cap and kill-on-close; on Unix the
//! process group is killed with the job and each process gets an
//! `RLIMIT_DATA` cap. The session also gets its own temp directory inside its
//! workspace, and `THRONG_PYTHON` first on `PATH` as `python` and `python3`.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use throng_engine::proc::JobObject;

/// Default memory cap of one session's job, in GB.
pub const DEFAULT_MEM_GB: f64 = 8.0;

/// `THRONG_SCRIPT_MEM_GB` (default 8) in bytes.
pub fn mem_cap_bytes() -> u64 {
    cap_from(std::env::var("THRONG_SCRIPT_MEM_GB").ok().as_deref())
}

fn cap_from(v: Option<&str>) -> u64 {
    let gb = v.and_then(|v| v.trim().parse::<f64>().ok()).filter(|g| g.is_finite() && *g > 0.0).unwrap_or(DEFAULT_MEM_GB);
    (gb * (1u64 << 30) as f64) as u64
}

/// Where a session's own temp and shim directories live, inside `workspace`.
/// `.throng` is never copied back from a workspace.
pub fn tmp_dir(workspace: &Path) -> PathBuf {
    workspace.join(".throng").join("tmp")
}

fn shim_dir(workspace: &Path) -> PathBuf {
    workspace.join(".throng").join("bin")
}

fn exe_name(n: &str) -> String {
    if cfg!(windows) {
        format!("{n}.exe")
    } else {
        n.to_string()
    }
}

/// Writes `python` and `python3` launchers in `shims` for the names `python`'s
/// own directory does not provide, and returns the directories to put first
/// on `PATH`.
pub fn python_dirs(shims: &Path, python: &Path) -> Vec<PathBuf> {
    let Some(dir) = python.parent().filter(|d| !d.as_os_str().is_empty()) else { return vec![] };
    let mut made = false;
    for n in ["python", "python3"] {
        if dir.join(exe_name(n)).is_file() && python.file_name().is_some_and(|f| f.eq_ignore_ascii_case(OsStr::new(&exe_name(n)))) {
            continue;
        }
        // The name resolves to the directory's own binary only when that is THRONG_PYTHON.
        if dir.join(exe_name(n)).is_file() && !cfg!(windows) && dir.join(n).canonicalize().ok() == python.canonicalize().ok() {
            continue;
        }
        if std::fs::create_dir_all(shims).is_err() {
            continue;
        }
        made = true;
        let py = python.to_string_lossy().replace('\\', "/");
        let sh = format!("#!/bin/sh\nexec \"{py}\" \"$@\"\n");
        let _ = std::fs::write(shims.join(n), sh);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(shims.join(n), std::fs::Permissions::from_mode(0o755));
        }
        if cfg!(windows) {
            let _ = std::fs::write(shims.join(format!("{n}.cmd")), format!("@\"{}\" %*\r\n", python.display()));
        }
    }
    let mut dirs = Vec::new();
    if made {
        dirs.push(shims.to_path_buf());
    }
    dirs.push(dir.to_path_buf());
    dirs
}

/// `PATH` for a session: the shim and interpreter directories, then `base`.
pub fn session_path(base: &OsStr, shims: &Path, python: Option<&Path>) -> OsString {
    let first = python.map(|p| python_dirs(shims, p)).unwrap_or_default();
    std::env::join_paths(first.into_iter().chain(std::env::split_paths(base))).unwrap_or_else(|_| base.to_os_string())
}

/// One session's containment. Dropping it ends the job and every process in it.
pub struct Contained {
    job: Option<JobObject>,
    workspace: PathBuf,
}

impl Contained {
    /// Prepare `cmd` (not yet spawned) to run `workspace`'s session: memory
    /// caps, its own temp directory, `PATH` from `base_path`.
    pub fn prepare(cmd: &mut tokio::process::Command, workspace: &Path, base_path: &OsStr) -> Contained {
        Self::prepare_with(cmd, workspace, base_path, mem_cap_bytes())
    }

    pub fn prepare_with(cmd: &mut tokio::process::Command, workspace: &Path, base_path: &OsStr, cap: u64) -> Contained {
        Self::prepare_limits(cmd, workspace, base_path, cap, cap)
    }

    /// A `throng run` worker: each process keeps the cap, the job as a whole
    /// has none. Workers build and test real repositories through
    /// `throng grade`, whose compilers run inside the worker's job; a parallel
    /// Rust build commits more than one script's cap in total, and a job-wide
    /// cap made rustc fail to load std ("cannot find value `None`").
    pub fn prepare_worker(cmd: &mut tokio::process::Command, workspace: &Path, base_path: &OsStr) -> Contained {
        Self::prepare_limits(cmd, workspace, base_path, mem_cap_bytes(), 0)
    }

    /// `per_job` 0: no cap on the job's total.
    pub fn prepare_limits(cmd: &mut tokio::process::Command, workspace: &Path, base_path: &OsStr, cap: u64, per_job: u64) -> Contained {
        let tmp = tmp_dir(workspace);
        let _ = std::fs::create_dir_all(&tmp);
        let python = std::env::var_os("THRONG_PYTHON").filter(|p| !p.is_empty()).map(PathBuf::from);
        cmd.env("TEMP", &tmp).env("TMP", &tmp).env("TMPDIR", &tmp).env("PATH", session_path(base_path, &shim_dir(workspace), python.as_deref()));
        let job = JobObject::new(0, false).ok();
        if let Some(j) = &job {
            if let Err(e) = j.set_memory_limit(cap, per_job) {
                tracing::warn!("could not set the script memory limit: {e:#}");
            }
        }
        throng_engine::proc::limit_memory(cmd, cap);
        throng_engine::proc::own_group(cmd);
        #[cfg(windows)]
        {
            // No console window; start suspended so it enters the job first.
            cmd.creation_flags(0x0800_0000 | if job.is_some() { 0x0000_0004 } else { 0 });
        }
        Contained { job, workspace: workspace.to_path_buf() }
    }

    /// Put the spawned session into the job (and let it run, on Windows).
    pub fn adopt(&self, child: &tokio::process::Child) -> anyhow::Result<()> {
        match &self.job {
            Some(j) => j.adopt(child),
            None => Ok(()),
        }
    }

    pub fn has_job(&self) -> bool {
        self.job.is_some()
    }

    /// Kill everything the session started.
    pub fn terminate(&self) {
        if let Some(j) = &self.job {
            j.terminate();
        }
    }

    /// Memory-cap hits so far (Windows only; always 0 elsewhere).
    pub fn memory_events(&self) -> u64 {
        self.job.as_ref().map_or(0, |j| j.memory_events())
    }

    /// End the session's job and delete its temp and shim directories.
    /// Returns the memory-cap hits.
    pub fn finish(self) -> u64 {
        let n = self.memory_events();
        self.terminate();
        drop(self.job);
        let _ = std::fs::remove_dir_all(tmp_dir(&self.workspace));
        let _ = std::fs::remove_dir_all(shim_dir(&self.workspace));
        n
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn find(name: &str, path: &OsStr) -> Option<PathBuf> {
        let names: Vec<String> = if cfg!(windows) { vec![format!("{name}.exe"), format!("{name}.cmd")] } else { vec![name.to_string()] };
        std::env::split_paths(path).find_map(|d| names.iter().map(|n| d.join(n)).find(|p| p.is_file()))
    }

    #[test]
    fn python_resolves_to_throng_python() {
        let d = tempfile::tempdir().unwrap();
        let py_dir = d.path().join("py");
        std::fs::create_dir_all(&py_dir).unwrap();
        let py = py_dir.join(exe_name("python"));
        std::fs::write(&py, "x").unwrap();
        let other = d.path().join("other");
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(other.join(exe_name("python")), "y").unwrap();
        std::fs::write(other.join(exe_name("python3")), "y").unwrap();
        let path = session_path(&std::env::join_paths([&other]).unwrap(), &d.path().join("shims"), Some(&py));
        assert_eq!(find("python", &path), Some(py.clone()));
        // python3 is not in that directory: it resolves to a launcher of THRONG_PYTHON.
        let p3 = find("python3", &path).unwrap();
        assert!(p3.starts_with(d.path().join("shims")), "{p3:?}");
        assert!(std::fs::read_to_string(&p3).unwrap().contains("python"));
    }

    #[test]
    fn memory_cap_reads_the_environment() {
        assert_eq!(cap_from(None), 8 << 30);
        assert_eq!(cap_from(Some("2")), 2 << 30);
        assert_eq!(cap_from(Some("0")), 8 << 30);
        assert_eq!(cap_from(Some("x")), 8 << 30);
    }

    #[test]
    fn temp_points_inside_the_workspace() {
        let d = tempfile::tempdir().unwrap();
        let mut cmd = tokio::process::Command::new(if cfg!(windows) { "cmd" } else { "sh" });
        let c = Contained::prepare(&mut cmd, d.path(), OsStr::new(""));
        let envs: std::collections::HashMap<_, _> = cmd.as_std().get_envs().map(|(k, v)| (k.to_string_lossy().to_string(), v.map(|v| PathBuf::from(v)))).collect();
        for k in ["TEMP", "TMP", "TMPDIR"] {
            let t = envs[k].clone().unwrap();
            assert!(t.starts_with(d.path()) && t.is_dir(), "{k}: {t:?}");
        }
        c.finish();
        assert!(!tmp_dir(d.path()).exists());
    }
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;
    use std::process::Stdio;
    use std::time::Duration;

    fn count(image: &str) -> usize {
        let o = std::process::Command::new("tasklist").args(["/FI", &format!("IMAGENAME eq {image}"), "/FO", "CSV", "/NH"]).output().unwrap();
        String::from_utf8_lossy(&o.stdout).to_lowercase().matches(&image.to_lowercase()).count()
    }

    /// The session is a launcher that starts a long-lived grandchild (as the
    /// python3 alias starts the real interpreter); ending the session kills it.
    #[tokio::test]
    async fn ending_the_session_kills_a_grandchild_started_through_a_launcher() {
        let d = tempfile::tempdir().unwrap();
        // A uniquely named copy of ping, so other tests' processes are not counted.
        let sys = std::env::var("SystemRoot").unwrap_or("C:\\Windows".into());
        let exe = d.path().join("throngsleeper.exe");
        std::fs::copy(format!("{sys}\\System32\\PING.EXE"), &exe).unwrap();
        let launcher = d.path().join("launcher.cmd");
        std::fs::write(&launcher, format!("@echo off\r\n\"{}\" -n 120 127.0.0.1 >NUL\r\n", exe.display())).unwrap();
        let mut cmd = tokio::process::Command::new("cmd");
        cmd.args(["/C"]).arg(&launcher).current_dir(d.path()).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        let c = Contained::prepare(&mut cmd, d.path(), &std::env::var_os("PATH").unwrap_or_default());
        let mut child = cmd.spawn().unwrap();
        c.adopt(&child).unwrap();
        let mut up = false;
        for _ in 0..30 {
            tokio::time::sleep(Duration::from_millis(300)).await;
            if count("throngsleeper.exe") > 0 {
                up = true;
                break;
            }
        }
        assert!(up, "grandchild never started");
        // Kill only the launcher, as `timeout` killing the alias would.
        let _ = child.start_kill();
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(count("throngsleeper.exe") > 0, "the grandchild outlives the launcher alone");
        c.finish();
        for _ in 0..20 {
            if count("throngsleeper.exe") == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        assert_eq!(count("throngsleeper.exe"), 0);
    }

    /// Two processes that each stay under the per-process cap but together
    /// pass it: a worker's job (no job-wide cap) lets both run, as a parallel
    /// build needs; a session's job refuses the second.
    #[tokio::test]
    async fn a_worker_job_caps_each_process_not_the_total() {
        let script = "$j = Start-Job { $a = [byte[]]::new(700000000); Start-Sleep -Seconds 3; 'CHILD OK' }; Start-Sleep -Seconds 1; try { $b = [byte[]]::new(700000000); 'PARENT OK' } catch { 'PARENT REFUSED' }";
        let run = |per_job: u64| async move {
            let d = tempfile::tempdir().unwrap();
            let mut cmd = tokio::process::Command::new("powershell");
            cmd.args(["-NoProfile", "-NonInteractive", "-Command", script]).current_dir(d.path()).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
            let c = Contained::prepare_limits(&mut cmd, d.path(), &std::env::var_os("PATH").unwrap_or_default(), 1 << 30, per_job);
            let child = cmd.spawn().unwrap();
            c.adopt(&child).unwrap();
            let out = child.wait_with_output().await.unwrap();
            c.finish();
            String::from_utf8_lossy(&out.stdout).to_string()
        };
        let worker = run(0).await;
        assert!(worker.contains("PARENT OK"), "{worker}");
        let session = run(1 << 30).await;
        assert!(session.contains("PARENT REFUSED"), "{session}");
    }

    /// A script past the cap is refused and counted, and the session goes on.
    #[tokio::test]
    async fn a_script_past_the_cap_is_counted_and_the_session_continues() {
        let d = tempfile::tempdir().unwrap();
        let mut cmd = tokio::process::Command::new("powershell");
        cmd.args(["-NoProfile", "-NonInteractive", "-Command", "try { $a = [byte[]]::new(1900000000); 'ALLOCATED' } catch { 'REFUSED' }; Start-Sleep -Seconds 1; 'STILL RUNNING'"])
            .current_dir(d.path())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let c = Contained::prepare_with(&mut cmd, d.path(), &std::env::var_os("PATH").unwrap_or_default(), 1 << 30);
        let child = cmd.spawn().unwrap();
        c.adopt(&child).unwrap();
        let out = child.wait_with_output().await.unwrap();
        let text = String::from_utf8_lossy(&out.stdout).to_string();
        assert!(!text.contains("ALLOCATED") && text.contains("STILL RUNNING"), "{text}");
        assert!(c.finish() >= 1);
    }
}
