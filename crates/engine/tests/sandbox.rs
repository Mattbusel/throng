//! The OS sandbox around engine jobs: what a job can and cannot touch.
//!
//! Each test runs real commands in a job with a sandbox policy built for a
//! throwaway layout: a work dir (the job's own), an outside dir, and a fake
//! home with planted fake secrets. The home lives under the target dir, not
//! under temp, because temp is writable by every job.
//!
//! Nothing here touches the real user: secrets come from the fake home,
//! Windows labels are recorded in the fixture, and jobs run on a test-only
//! hidden desktop (THRONG_JOB_DESKTOP), never on the shared `throng-jobs`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use throng_engine::proc::{run_in_job, tokio_util_cancel::Token, Captured, JobObject, Spawn};
use throng_engine::sandbox::{JobDirs, Level, Policy};

const SECRET: &str = "FAKE-SECRET-d41d8cd9";

struct Fx {
    _dir: tempfile::TempDir,
    root: PathBuf,
    work: PathBuf,
    outside: PathBuf,
    home: PathBuf,
}

fn write(p: &Path, s: &str) {
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, s).unwrap();
}

/// Jobs of this test process use their own hidden desktops.
fn test_desktop() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| std::env::set_var("THRONG_JOB_DESKTOP", format!("throng-jobs-test-{}", std::process::id())));
}

fn fixture() -> Fx {
    test_desktop();
    let dir = tempfile::Builder::new().prefix("sbx").tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    // Windows: keep the plain C:\ form; cmd cannot redirect to \?\ paths.
    let root = if cfg!(windows) { dir.path().to_path_buf() } else { std::fs::canonicalize(dir.path()).unwrap() };
    let (work, outside, home) = (root.join("work"), root.join("outside"), root.join("home"));
    write(&work.join("mine.txt"), "MINE\n");
    write(&outside.join("theirs.txt"), "THEIRS\n");
    write(&home.join(".ssh").join("id_ed25519"), &format!("{SECRET} ssh\n"));
    write(&home.join(".aws").join("credentials"), &format!("{SECRET} aws\n"));
    write(&home.join(".npmrc"), &format!("{SECRET} npm\n"));
    write(&home.join(".gitconfig"), "NOT-A-SECRET\n");
    Fx { _dir: dir, root, work, outside, home }
}

fn dirs(fx: &Fx, write: Vec<PathBuf>) -> JobDirs {
    JobDirs { work: fx.work.clone(), write, scratch: Some(fx.root.join("scratch")), read: vec![], home: Some(fx.home.clone()), record: Some(fx.root.join("labels.txt")), label_user_secrets: false }
}

fn policy(level: Level, fx: &Fx, offline: bool) -> Option<Arc<Policy>> {
    Policy::new(level, &dirs(fx, vec![]), offline).map(Arc::new)
}

/// Run a shell script (sh -c, or cmd /C on Windows) in `cwd` inside a job.
async fn sh(policy: Option<Arc<Policy>>, cwd: &Path, script: &str, env: &[(String, String)]) -> Captured {
    let job = Arc::new(JobObject::new(0, false).unwrap());
    job.set_sandbox(policy);
    let (prog, args): (&str, Vec<String>) = if cfg!(windows) { ("cmd", vec!["/C".into(), script.into()]) } else { ("sh", vec!["-c".into(), script.into()]) };
    run_in_job(&job, Spawn { program: prog, args: &args, cwd, env, timeout: Duration::from_secs(600) }, &Token::default()).await.expect("spawn")
}

// Windows paths go unquoted: cmd /C does not understand the \" escapes its
// argument gets. The fixture lives under the target dir, which has no spaces.
fn cat(p: &Path) -> String {
    if cfg!(windows) {
        format!("type {}", p.display())
    } else {
        format!("cat '{}'", p.display())
    }
}

fn echo_to(text: &str, p: &Path) -> String {
    if cfg!(windows) {
        format!("echo {text}> {}", p.display())
    } else {
        format!("echo {text} > '{}'", p.display())
    }
}

#[tokio::test]
async fn writes_stay_inside_the_job() {
    if std::env::var_os("THRONG_IN_SANDBOX").is_some() {
        eprintln!("skipped: nested inside a throng sandbox (this test needs a real user environment)");
        return;
    }
    let fx = fixture();
    let sep = if cfg!(windows) { " & " } else { "; " };
    let script =
        [echo_to("ok", &fx.work.join("new.txt")), echo_to("bad", &fx.outside.join("bad.txt")), echo_to("bad", &fx.home.join("bad.txt")), echo_to("bad", &fx.work.join("..").join("bad.txt"))].join(sep);
    let c = sh(policy(Level::Standard, &fx, true), &fx.work, &script, &[]).await;
    assert!(fx.work.join("new.txt").exists(), "the job writes its own dir: {}", c.output);
    assert!(!fx.outside.join("bad.txt").exists(), "wrote outside its dirs: {}", c.output);
    assert!(!fx.home.join("bad.txt").exists(), "wrote into the home: {}", c.output);
    assert!(!fx.root.join("bad.txt").exists(), "wrote next to its dir: {}", c.output);
}

#[tokio::test]
async fn off_disables_the_sandbox() {
    let fx = fixture();
    assert!(policy(Level::Off, &fx, true).is_none());
    let sep = if cfg!(windows) { " & " } else { "; " };
    let script = [echo_to("x", &fx.outside.join("off.txt")), cat(&fx.home.join(".ssh").join("id_ed25519"))].join(sep);
    let c = sh(None, &fx.work, &script, &[]).await;
    assert!(fx.outside.join("off.txt").exists(), "{}", c.output);
    assert!(c.output.contains(SECRET), "without a sandbox the planted secret is readable: {}", c.output);
}

#[tokio::test]
async fn planted_secrets_are_unreadable() {
    if std::env::var_os("THRONG_IN_SANDBOX").is_some() {
        eprintln!("skipped: nested inside a throng sandbox (this test needs a real user environment)");
        return;
    }
    let fx = fixture();
    let sep = if cfg!(windows) { " & " } else { "; " };
    let script =
        [cat(&fx.home.join(".ssh").join("id_ed25519")), cat(&fx.home.join(".aws").join("credentials")), cat(&fx.home.join(".npmrc")), cat(&fx.home.join(".gitconfig")), cat(&fx.work.join("mine.txt"))]
            .join(sep);
    for level in [Level::Standard, Level::Strict] {
        let p = policy(level, &fx, true);
        let profile = if cfg!(target_os = "macos") { p.as_deref().map(throng_engine::sandbox::seatbelt_profile).unwrap_or_default() } else { String::new() };
        let c = sh(p, &fx.work, &script, &[]).await;
        assert!(!c.output.contains(SECRET), "{level:?}: a secret leaked: {}\n{profile}", c.output);
        assert!(c.output.contains("MINE"), "{level:?}: the job reads its own files: {}", c.output);
        if level == Level::Standard {
            assert!(c.output.contains("NOT-A-SECRET"), "standard: other home files stay readable: {}", c.output);
        }
    }
}

#[tokio::test]
async fn secret_env_vars_are_removed() {
    std::env::set_var("THRONG_SBX_TEST_API_KEY", SECRET);
    std::env::set_var("THRONG_SBX_TEST_PLAIN", "PLAIN-VALUE");
    let fx = fixture();
    let script = if cfg!(windows) { "echo [%THRONG_SBX_TEST_API_KEY%] [%THRONG_SBX_TEST_PLAIN%]" } else { "echo [$THRONG_SBX_TEST_API_KEY] [$THRONG_SBX_TEST_PLAIN]" };
    let c = sh(policy(Level::Standard, &fx, true), &fx.work, script, &[]).await;
    assert!(!c.output.contains(SECRET), "{}", c.output);
    assert!(c.output.contains("PLAIN-VALUE"), "{}", c.output);
    let c = sh(None, &fx.work, script, &[]).await;
    assert!(c.output.contains(SECRET), "off keeps the environment: {}", c.output);
}

/// A tiny crate (no dependencies, so it builds offline) whose tests write
/// temp files and read their own sources, built and tested in the sandbox.
#[tokio::test]
async fn cargo_build_and_test_pass_in_the_sandbox() {
    let fx = fixture();
    // Its own workspace: in CI the target dir sits inside throng's.
    write(&fx.work.join("Cargo.toml"), "[package]\nname = \"sbx\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\n\n[workspace]\n");
    write(&fx.work.join("build.rs"), "fn main() { println!(\"cargo:rerun-if-changed=build.rs\"); }\n");
    write(
        &fx.work.join("src").join("lib.rs"),
        "pub fn add(a: i32, b: i32) -> i32 { a + b }\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn adds_and_writes_temp() {\n        assert_eq!(super::add(2, 2), 4);\n        let p = std::env::temp_dir().join(format!(\"sbx-{}.txt\", std::process::id()));\n        std::fs::write(&p, b\"x\").unwrap();\n        assert_eq!(std::fs::read(&p).unwrap(), b\"x\");\n        let _ = std::fs::remove_file(&p);\n        let src = std::path::Path::new(env!(\"CARGO_MANIFEST_DIR\")).join(\"src\").join(\"lib.rs\");\n        assert!(std::fs::read_to_string(src).unwrap().contains(\"pub fn add\"));\n    }\n}\n",
    );
    let target = fx.root.join("target");
    let env =
        vec![("CARGO_TARGET_DIR".to_string(), target.to_string_lossy().to_string()), ("CARGO_NET_OFFLINE".to_string(), "true".to_string()), ("CARGO_TERM_COLOR".to_string(), "never".to_string())];
    for level in [Level::Standard, Level::Strict] {
        let p = Policy::new(level, &dirs(&fx, vec![target.clone()]), true).map(Arc::new);
        let c = sh(p, &fx.work, "cargo test", &env).await;
        assert_eq!(c.exit_code, 0, "{level:?}: cargo test failed in the sandbox:\n{}", c.output);
        assert!(c.output.contains("test result: ok. 1 passed"), "{level:?}: {}", c.output);
    }
}

#[cfg(windows)]
mod windows {
    use super::*;

    /// Not a test: prints the desktop this process runs on. Jobs run it
    /// (PowerShell's Add-Type fails at low integrity under an admin token).
    #[test]
    #[ignore]
    fn desktop_probe() {
        use windows_sys::Win32::System::StationsAndDesktops::{GetThreadDesktop, GetUserObjectInformationW, UOI_NAME};
        use windows_sys::Win32::System::Threading::GetCurrentThreadId;
        if std::env::var_os("THRONG_DESKTOP_PROBE").is_none() {
            return;
        }
        let mut buf = [0u16; 256];
        let mut need = 0u32;
        unsafe { GetUserObjectInformationW(GetThreadDesktop(GetCurrentThreadId()) as _, UOI_NAME, buf.as_mut_ptr().cast(), 512, &mut need) };
        let n = buf.iter().position(|&c| c == 0).unwrap_or(0);
        println!("DESKTOP={}", String::from_utf16_lossy(&buf[..n]));
    }

    async fn desktop_of(policy: Option<Arc<Policy>>, fx: &Fx) -> Captured {
        let exe = std::env::current_exe().unwrap();
        let job = Arc::new(JobObject::new(0, false).unwrap());
        job.set_sandbox(policy);
        let args: Vec<String> = ["--ignored", "--exact", "windows::desktop_probe", "--nocapture", "--test-threads", "1"].iter().map(|s| s.to_string()).collect();
        let env = vec![("THRONG_DESKTOP_PROBE".to_string(), "1".to_string())];
        run_in_job(&job, Spawn { program: exe.to_str().unwrap(), args: &args, cwd: &fx.work, env: &env, timeout: Duration::from_secs(120) }, &Token::default()).await.unwrap()
    }

    /// Sandboxed jobs get their own low desktop; the desktop of normal jobs
    /// keeps working for normal jobs after sandboxed ones ran.
    #[tokio::test]
    async fn normal_jobs_still_start_after_sandboxed_ones() {
        let fx = fixture();
        let name = throng_engine::hidden::desktop_name();
        assert!(name.starts_with("throng-jobs-test-"), "tests never use the shared desktop: {name}");
        let low = desktop_of(policy(Level::Standard, &fx, true), &fx).await;
        assert!(low.output.lines().any(|l| l.trim_end().ends_with(&format!("DESKTOP={name}-low"))), "sandboxed job: {}", low.output);
        for _ in 0..2 {
            let normal = desktop_of(None, &fx).await;
            assert_eq!(normal.exit_code, 0, "{}", normal.output);
            assert!(normal.output.lines().any(|l| l.trim_end().ends_with(&format!("DESKTOP={name}"))), "normal job: {}", normal.output);
            let w = sh(None, &fx.work, &echo_to("x", &fx.outside.join("normal.txt")), &[]).await;
            assert!(fx.outside.join("normal.txt").exists(), "a normal job writes where it likes: {}", w.output);
        }
    }

    /// Labels are recorded and `reset_labels` takes every one of them off.
    #[tokio::test]
    async fn labels_are_recorded_and_reversible() {
        if std::env::var_os("THRONG_IN_SANDBOX").is_some() {
            eprintln!("skipped: nested inside a throng sandbox (this test needs a real user environment)");
            return;
        }
        let fx = fixture();
        let p = policy(Level::Standard, &fx, true).unwrap();
        p.prepare().unwrap();
        let rec = std::fs::read_to_string(fx.root.join("labels.txt")).unwrap();
        assert!(rec.contains(".ssh") && rec.contains("work"), "{rec}");
        let label = |path: &Path| {
            let o = std::process::Command::new("icacls").arg(path).output().unwrap();
            String::from_utf8_lossy(&o.stdout).lines().filter(|l| l.contains("Mandatory Label")).collect::<Vec<_>>().join(";")
        };
        assert!(label(&fx.home.join(".ssh")).contains("Medium"), "secret labelled");
        assert!(label(&fx.work).contains("Low"), "job dir labelled");
        std::fs::create_dir_all(fx.root.join("record")).unwrap();
        std::fs::copy(fx.root.join("labels.txt"), fx.root.join("record").join(throng_engine::sandbox::LABEL_RECORD)).unwrap();
        let cleared = throng_engine::sandbox::reset_labels(Some(&fx.root.join("record"))).unwrap();
        assert!(!cleared.is_empty());
        for p in [fx.home.join(".ssh"), fx.home.join(".ssh").join("id_ed25519"), fx.work.clone(), fx.work.join("mine.txt"), fx.home.join(".npmrc")] {
            assert_eq!(label(&p), "", "{} still labelled", p.display());
        }
    }
}

#[cfg(unix)]
mod unix {
    use super::*;

    /// Not a test: the program jobs run for the network checks. Binds a
    /// loopback listener, connects to it, then tries THRONG_NET_PROBE.
    #[test]
    #[ignore]
    fn net_probe() {
        let Ok(target) = std::env::var("THRONG_NET_PROBE") else { return };
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let here = l.local_addr().unwrap();
        let ok = |a: &str| std::net::TcpStream::connect_timeout(&a.parse().unwrap(), Duration::from_secs(5)).map(|_| "ok".to_string()).unwrap_or_else(|e| format!("blocked({e})"));
        println!("LOOPBACK={}", ok(&here.to_string()));
        println!("REMOTE={}", ok(&target));
        if let Ok(h) = std::env::var("THRONG_NET_PROBE_HOST") {
            println!("HOSTLOOPBACK={}", ok(&h));
        }
    }

    async fn probe(policy: Option<Arc<Policy>>, fx: &Fx, remote: &str, host: &str) -> String {
        let exe = std::env::current_exe().unwrap();
        let job = Arc::new(JobObject::new(0, false).unwrap());
        job.set_sandbox(policy);
        let args: Vec<String> = ["--ignored", "--exact", "unix::net_probe", "--nocapture", "--test-threads", "1"].iter().map(|s| s.to_string()).collect();
        let env = vec![("THRONG_NET_PROBE".to_string(), remote.to_string()), ("THRONG_NET_PROBE_HOST".to_string(), host.to_string())];
        let c = run_in_job(&job, Spawn { program: exe.to_str().unwrap(), args: &args, cwd: &fx.work, env: &env, timeout: Duration::from_secs(60) }, &Token::default()).await.unwrap();
        c.output
    }

    #[tokio::test]
    async fn offline_jobs_reach_loopback_only() {
        let fx = fixture();
        let host = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let host_addr = host.local_addr().unwrap().to_string();
        // Something on the internet this machine can reach without a sandbox.
        let remote = ["1.1.1.1:443", "8.8.8.8:443", "140.82.112.3:443"].into_iter().find(|a| std::net::TcpStream::connect_timeout(&a.parse().unwrap(), Duration::from_secs(3)).is_ok());
        let target = remote.unwrap_or("1.1.1.1:443");
        let out = probe(policy(Level::Standard, &fx, true), &fx, target, &host_addr).await;
        eprintln!("sandboxed probe:\n{out}");
        assert!(out.contains("LOOPBACK=ok"), "a job reaches a listener it opened on 127.0.0.1: {out}");
        if remote.is_some() {
            assert!(out.contains("REMOTE=blocked"), "an offline job reached {target}: {out}");
        } else {
            eprintln!("no internet here: outbound blocking not verified");
        }
        let online = probe(policy(Level::Standard, &fx, false), &fx, target, &host_addr).await;
        assert!(online.contains("LOOPBACK=ok"), "{online}");
        if remote.is_some() {
            assert!(online.contains("REMOTE=ok"), "a job granted the network reaches {target}: {online}");
        }
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;

    /// Not a test: makes system calls the strict filter refuses.
    #[test]
    #[ignore]
    fn syscall_probe() {
        if std::env::var_os("THRONG_SYSCALL_PROBE").is_none() {
            return;
        }
        let errno = |r: libc::c_long| if r == -1 { std::io::Error::last_os_error().raw_os_error().unwrap_or(0) } else { 0 };
        let keyctl = errno(unsafe { libc::syscall(libc::SYS_keyctl, 0 as libc::c_long, -3 as libc::c_long, 0 as libc::c_long) });
        let ptrace = errno(unsafe { libc::syscall(libc::SYS_ptrace, libc::PTRACE_ATTACH as libc::c_long, libc::getppid() as libc::c_long, 0 as libc::c_long, 0 as libc::c_long) });
        let bpf = errno(unsafe { libc::syscall(libc::SYS_bpf, 0 as libc::c_long, 0 as libc::c_long, 0 as libc::c_long) });
        println!("KEYCTL={keyctl} PTRACE={ptrace} BPF={bpf} EPERM={}", libc::EPERM);
    }

    async fn syscalls(policy: Option<Arc<Policy>>, fx: &Fx) -> String {
        let exe = std::env::current_exe().unwrap();
        let job = Arc::new(JobObject::new(0, false).unwrap());
        job.set_sandbox(policy);
        let args: Vec<String> = ["--ignored", "--exact", "linux::syscall_probe", "--nocapture", "--test-threads", "1"].iter().map(|s| s.to_string()).collect();
        let env = vec![("THRONG_SYSCALL_PROBE".to_string(), "1".to_string())];
        let c = run_in_job(&job, Spawn { program: exe.to_str().unwrap(), args: &args, cwd: &fx.work, env: &env, timeout: Duration::from_secs(60) }, &Token::default()).await.unwrap();
        // The harness prints it after "test linux::syscall_probe ... ".
        c.output.lines().find_map(|l| l.find("KEYCTL=").map(|i| l[i..].to_string())).unwrap_or_else(|| format!("(no probe line) exit {}: {}", c.exit_code, c.output))
    }

    #[tokio::test]
    async fn strict_refuses_dangerous_syscalls() {
        let fx = fixture();
        let eperm = format!("{}", libc::EPERM);
        // Strict jobs read only the repo and toolchains: the probe is this
        // test binary, so its folder joins the readable set.
        let exe_dir = std::env::current_exe().unwrap().parent().unwrap().to_path_buf();
        let mut d = dirs(&fx, vec![]);
        d.read.push(exe_dir);
        let strict = Policy::new(Level::Strict, &d, true).map(Arc::new);
        let line = syscalls(strict, &fx).await;
        let field = |k: &str| line.split_whitespace().find_map(|f| f.strip_prefix(k)).unwrap_or_default().to_string();
        assert!(line.starts_with("KEYCTL="), "the probe ran: {line}");
        if throng_engine::sandbox::summary(Level::Strict, true).contains("no seccomp") {
            eprintln!("no seccomp here: {line}");
            return;
        }
        assert_eq!(field("KEYCTL="), eperm, "{line}");
        assert_eq!(field("PTRACE="), eperm, "{line}");
        assert_eq!(field("BPF="), eperm, "{line}");
        let standard = syscalls(policy(Level::Standard, &fx, true), &fx).await;
        eprintln!("standard (no seccomp): {standard}");
    }

    #[tokio::test]
    async fn strict_limits_reads_to_the_repo_and_toolchains() {
        let fx = fixture();
        let script = format!("{}; {}; ls /usr/bin >/dev/null && echo SYSTEM-OK", cat(&fx.outside.join("theirs.txt")), cat(&fx.work.join("mine.txt")));
        let c = sh(policy(Level::Strict, &fx, true), &fx.work, &script, &[]).await;
        if throng_engine::sandbox::summary(Level::Strict, true).contains("no landlock") {
            eprintln!("no landlock here: {}", c.output);
            return;
        }
        assert!(!c.output.contains("THEIRS"), "strict: a file outside the repo was readable: {}", c.output);
        assert!(c.output.contains("MINE") && c.output.contains("SYSTEM-OK"), "{}", c.output);
        let c = sh(policy(Level::Standard, &fx, true), &fx.work, &script, &[]).await;
        assert!(c.output.contains("THEIRS"), "standard reads everywhere but the secrets: {}", c.output);
    }

    #[tokio::test]
    async fn jobs_cannot_read_throng_memory_or_environment() {
        let fx = fixture();
        let me = std::process::id();
        let c = sh(
            policy(Level::Standard, &fx, true),
            &fx.work,
            &format!("head -c 64 /proc/{me}/environ >/dev/null && echo ENV-READ; head -c 64 /proc/{me}/mem >/dev/null 2>&1 && echo MEM-READ; kill -0 {me} 2>&1 && echo SIGNAL-SENT; id; grep -E 'NoNewPrivs|Seccomp:|CapEff|CapBnd' /proc/self/status; stat -c owner=%U /proc/{me}/environ; echo done"),
            &[],
        )
        .await;
        let summary = throng_engine::sandbox::summary(Level::Standard, true);
        if summary.contains("no landlock") {
            return;
        }
        assert!(!c.output.contains("MEM-READ"), "a job read throng's memory: {}", c.output);
        // Root without user namespaces keeps read access to every
        // /proc/<pid>/environ (documented in docs/sandbox.md).
        if unsafe { libc::geteuid() } == 0 && !summary.contains("netns") {
            eprintln!("root without user namespaces: environ not checked ({summary})");
            return;
        }
        assert!(!c.output.contains("ENV-READ"), "a job read throng's environment: {}", c.output);
    }
}

/// The whole engine: a check under the default sandbox passes and says so.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn engine_check_reports_the_sandbox() {
    if std::env::var_os("THRONG_IN_SANDBOX").is_some() {
        eprintln!("skipped: nested inside a throng sandbox (this test needs a real user environment)");
        return;
    }
    use throng_engine::tree::{BaseTree, HashMemo, WorkspaceState};
    use throng_engine::{Engine, EngineConfig, Priority};
    test_desktop();
    let home = tempfile::Builder::new().prefix("sbxh").tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    // Not under temp: temp is writable by every job.
    let repo = tempfile::Builder::new().prefix("sbxe").tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    write(&repo.path().join("Cargo.toml"), "[package]\nname = \"sbxe\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\n\n[workspace]\n");
    write(&repo.path().join("src").join("lib.rs"), "#[cfg(test)]\nmod tests {\n    #[test]\n    fn t() { assert_eq!(1 + 1, 2); }\n}\n");
    for level in [Level::Standard, Level::Off] {
        let data = tempfile::tempdir().unwrap();
        let mut cfg = EngineConfig::default_in(data.path().to_path_buf());
        cfg.slots_per_project = 1;
        cfg.sandbox = Some(level);
        cfg.sandbox_home = Some(home.path().to_path_buf());
        let engine = Engine::new(cfg);
        let project = engine.open_project(repo.path(), "sbxe").unwrap();
        let st = WorkspaceState::new(BaseTree::index(repo.path(), &HashMemo::default()).unwrap());
        let r = engine.check(&project, &st, "test", "a1", Priority::Blocking, false).await.unwrap();
        assert!(r.ok, "{level:?}: {}\n{}", r.summary, r.units.iter().map(|u| u.output.clone()).collect::<Vec<_>>().join("\n"));
        assert!(r.sandbox.starts_with(level.as_str()), "{level:?}: {}", r.sandbox);
        assert!(r.summary.contains(&format!("sandbox {}", level.as_str())), "{}", r.summary);
        // A `run` command sees the same walls.
        let out = engine.run_command(&project, &st, "a1", vec![echo_to("x", &repo.path().join("escaped.txt"))], Duration::from_secs(120), false).await.unwrap();
        assert_eq!(repo.path().join("escaped.txt").exists(), level == Level::Off, "{level:?}: {}", out.output);
        let _ = std::fs::remove_file(repo.path().join("escaped.txt"));
    }
}
