//! Model-written Python, run with `python -E` (checkers, sessions) or `-I`
//! (evidence scripts) in a fresh temp folder inside an
//! engine job object, so a timeout kills the whole process tree. Proxy and
//! credential variables are removed before the code runs.

use anyhow::{Context, Result};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use throng_engine::proc::{run_in_job, tokio_util_cancel::Token, JobObject, Spawn};

const BOOT: &str = r#"import os, runpy, sys
for k in list(os.environ):
    u = k.upper()
    if u.endswith("_PROXY") or "API_KEY" in u or "TOKEN" in u or "SECRET" in u or "PASSWORD" in u:
        os.environ.pop(k, None)
inp = os.open("stdin.txt", os.O_RDONLY)
out = os.open("stdout.txt", os.O_WRONLY | os.O_CREAT | os.O_TRUNC)
os.dup2(inp, 0)
os.dup2(out, 1)
sys.stdin = open(0, "r", encoding="utf-8", closefd=False)
sys.stdout = open(1, "w", encoding="utf-8", closefd=False)
sys.argv = ["solution.py"]
try:
    runpy.run_path("solution.py", run_name="__main__")
finally:
    sys.stdout.flush()
"#;

/// The `python` (or `python3`, or `THRONG_PYTHON`) on PATH.
pub fn find() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("THRONG_PYTHON").filter(|p| !p.is_empty()) {
        return Some(p.into());
    }
    let path = std::env::var_os("PATH")?;
    let names: &[&str] = if cfg!(windows) { &["python.exe", "python3.exe"] } else { &["python", "python3"] };
    names.iter().find_map(|n| std::env::split_paths(&path).map(|d| d.join(n)).find(|p| p.is_file()))
}

pub struct PyRun {
    pub exit_code: i32,
    pub timed_out: bool,
    pub stdout: String,
    /// Whether the code created the marker file it was asked about.
    pub marked: bool,
}

/// Run `code` in `dir`, which keeps its files between calls; also returns
/// what went to stderr. User site packages are visible (no `-I`), so installed
/// libraries can be imported.
pub async fn run_in(dir: &Path, code: &str, timeout: Duration) -> Result<(PyRun, String)> {
    exec(dir, code, "", &["-E", "-X", "utf8"], timeout).await
}

async fn exec(dir: &Path, code: &str, stdin: &str, flags: &[&str], timeout: Duration) -> Result<(PyRun, String)> {
    let exe = find().context("python was not found on PATH")?;
    std::fs::write(dir.join("_boot.py"), BOOT)?;
    std::fs::write(dir.join("solution.py"), code)?;
    std::fs::write(dir.join("stdin.txt"), stdin)?;
    let _ = std::fs::remove_file(dir.join("stdout.txt"));
    let job = Arc::new(JobObject::new(0, true)?);
    let cap = crate::contain::mem_cap_bytes();
    let _ = job.set_memory_limit(cap, cap);
    let args: Vec<String> = flags.iter().chain(&["_boot.py"]).map(|s| s.to_string()).collect();
    let program = exe.to_string_lossy().into_owned();
    let c = run_in_job(&job, Spawn { program: &program, args: &args, cwd: dir, env: &[], timeout }, &Token::default()).await?;
    job.terminate();
    let stdout = std::fs::read(dir.join("stdout.txt")).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
    Ok((PyRun { exit_code: c.exit_code, timed_out: c.timed_out, stdout, marked: false }, c.output))
}

/// [`run`] without input, also returning what went to stderr.
pub async fn run_isolated(code: &str, timeout: Duration) -> Result<(PyRun, String)> {
    let dir = tempfile::tempdir()?;
    exec(dir.path(), code, "", &["-I", "-X", "utf8"], timeout).await
}

/// Run `code` with `stdin`; `marker` is a file name to look for afterwards.
/// The checkers use this. Like the sessions' own Python ([`run_in`]), user
/// site packages are visible (`-E`, not `-I`): an answer that imports a
/// library the session prompt names (numpy, scipy, ...) is checked with the
/// same interpreter environment it was written and tested in.
pub async fn run(code: &str, stdin: &str, marker: Option<&str>, timeout: Duration) -> Result<PyRun> {
    let dir = tempfile::tempdir()?;
    let (mut r, _) = exec(dir.path(), code, stdin, &["-E", "-X", "utf8"], timeout).await?;
    r.marked = marker.is_some_and(|m| dir.path().join(m).exists());
    Ok(r)
}
