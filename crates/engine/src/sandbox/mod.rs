//! OS sandbox for engine jobs.
//!
//! Every command the engine starts for an agent (checks, `run` tool
//! commands, warm-up builds) runs inside an OS sandbox, so a swarm can work
//! on a repository nobody has reviewed. Three levels:
//!
//! * `off`: no sandbox. Jobs still get the job object, the hidden desktop and
//!   the offline environment.
//! * `standard` (default): writes only inside the job's slot (its source copy
//!   and target dir), a per-slot scratch dir and temp; the user's secrets (SSH
//!   keys, cloud, registry and GitHub credentials) cannot be read; secret
//!   environment variables are removed; with the engine offline, network
//!   only to loopback.
//! * `strict`: standard, plus reads limited to the repo, toolchains and
//!   system directories, plus (Linux) a seccomp filter that refuses
//!   dangerous system calls.
//!
//! Set it with `THRONG_SANDBOX=off|standard|strict`, or `sandbox = "strict"`
//! at the top of `.throng/config.toml` or the user config
//! (`~/.config/throng/config.toml`, Windows `%APPDATA%\throng\config.toml`).
//! The environment, else the user file, sets the baseline (default standard).
//! A repo's file may only tighten it (off < standard < strict); a looser ask
//! is ignored with a one-line notice.
//!
//! | | Linux | macOS | Windows |
//! | --- | --- | --- | --- |
//! | writes | Landlock | Seatbelt | low integrity level |
//! | secret files | Landlock | Seatbelt | no-read-up labels |
//! | secret env vars | removed | removed | removed |
//! | network (offline) | user + net namespace (loopback only), else Landlock TCP port rules | Seatbelt (loopback only) | offline env only |
//! | strict reads | Landlock | Seatbelt (home) | not enforced |
//! | syscalls (strict) | seccomp | - | - |
//!
//! When the kernel lacks a feature, jobs run with what is left and throng
//! warns once. docs/sandbox.md has the details.

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
#[cfg(any(target_os = "linux", windows))]
use std::sync::OnceLock;

#[cfg(target_os = "linux")]
pub(crate) mod linux;
// The profile builder is plain text, so every OS compiles it.
pub(crate) mod macos;
#[cfg(windows)]
pub(crate) mod windows;

/// Environment variable that sets the level for every repo.
pub const ENV_LEVEL: &str = "THRONG_SANDBOX";
/// Set on every process the sandbox launches (value: the level).
pub const ENV_NESTED: &str = "THRONG_IN_SANDBOX";

/// True inside a throng sandbox (see ENV_NESTED).
pub fn nested() -> bool {
    std::env::var_os(ENV_NESTED).is_some_and(|v| !v.is_empty())
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Off,
    #[default]
    Standard,
    Strict,
}

impl Level {
    pub fn parse(s: &str) -> Option<Level> {
        match s.trim().to_ascii_lowercase().as_str() {
            "off" | "none" | "false" | "no" | "0" => Some(Level::Off),
            "standard" | "on" | "true" | "yes" | "1" | "default" => Some(Level::Standard),
            "strict" => Some(Level::Strict),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Level::Off => "off",
            Level::Standard => "standard",
            Level::Strict => "strict",
        }
    }

    /// The level for jobs on `repo`: `THRONG_SANDBOX`, else `sandbox` in the
    /// repo's `.throng/config.toml`, else in the user config, else standard.
    ///
    /// The baseline is set by the person running throng (env, else user
    /// config, else standard). A repo's file may only tighten it.
    pub fn resolve(repo: Option<&Path>) -> Level {
        let env = std::env::var(ENV_LEVEL).ok();
        let (level, notice) = Level::resolve_with(repo, &crate::remote_cache::user_config_path(), env.as_deref());
        if let Some(n) = notice {
            eprintln!("throng: {n}");
            warn_once("repo-loosens-sandbox", || n);
        }
        level
    }

    /// `resolve` with explicit inputs; returns the level and, when the repo
    /// asked for a looser level than the baseline, the one-line notice.
    pub fn resolve_with(repo: Option<&Path>, user_file: &Path, env: Option<&str>) -> (Level, Option<String>) {
        let mut base = None;
        if let Some(v) = env.filter(|v| !v.trim().is_empty()) {
            match Level::parse(v) {
                Some(l) => base = Some(l),
                None => warn_once("bad-env-level", || format!("{ENV_LEVEL}={v:?} is not off, standard or strict; using standard")),
            }
        }
        if base.is_none() {
            if let Some(v) = read_level(user_file) {
                match Level::parse(&v) {
                    Some(l) => base = Some(l),
                    None => warn_once("bad-file-level", || format!("sandbox = {v:?} in {} is not off, standard or strict; ignored", user_file.display())),
                }
            }
        }
        let base = base.unwrap_or_default();
        let repo_file = repo.map(|r| r.join(".throng").join("config.toml"));
        // The user's own file is the same file: it is the baseline, not a repo ask.
        if let Some(f) = repo_file.filter(|f| f != user_file) {
            if let Some(v) = read_level(&f) {
                match Level::parse(&v) {
                    Some(l) if l > base => return (l, None),
                    Some(l) if l < base => return (base, Some(format!("this repo asked for sandbox {}; keeping {}", l.as_str(), base.as_str()))),
                    Some(_) => {}
                    None => warn_once("bad-file-level", || format!("sandbox = {v:?} in {} is not off, standard or strict; ignored", f.display())),
                }
            }
        }
        (base, None)
    }
}

/// `sandbox = "..."` (or `[sandbox] level = "..."`) from one config file.
fn read_level(p: &Path) -> Option<String> {
    let txt = std::fs::read_to_string(p).ok()?;
    let v: toml::Value = txt.parse().ok()?;
    let s = v.get("sandbox")?;
    s.as_str().or_else(|| s.get("level").and_then(|l| l.as_str())).map(str::to_string)
}

/// Log a warning once per process for each `key`.
pub(crate) fn warn_once(key: &'static str, msg: impl FnOnce() -> String) {
    static SEEN: parking_lot::Mutex<BTreeSet<&'static str>> = parking_lot::Mutex::new(BTreeSet::new());
    if SEEN.lock().insert(key) {
        tracing::warn!("sandbox: {}", msg());
    }
}

/// The directories of one job.
#[derive(Clone, Debug, Default)]
pub struct JobDirs {
    /// The job's working tree (a slot's source copy).
    pub work: PathBuf,
    /// More directories the job may write (the slot's target dir).
    pub write: Vec<PathBuf>,
    /// A per-slot directory for tool caches (and, on Windows, temp files).
    /// Created if missing; the job may write it.
    pub scratch: Option<PathBuf>,
    /// Strict: more directories the job may read (the original repo).
    pub read: Vec<PathBuf>,
    /// Whose secrets to hide. `None`: the current user's.
    pub home: Option<PathBuf>,
    /// Windows: file that records every path the sandbox labels, so
    /// `throng sandbox --reset-labels` can undo it. `None`: the data dir's
    /// `sandbox-labels.txt`.
    pub record: Option<PathBuf>,
    /// Windows: label the real user's secret files no-read-up (with `home`
    /// set, the given home's secrets are always labelled). The engine sets
    /// it only when it runs from throng's default data dir, so tests and
    /// throwaway engines never change the user's files.
    pub label_user_secrets: bool,
}

/// File name of the label record in the data dir.
pub const LABEL_RECORD: &str = "sandbox-labels.txt";

/// Remove every integrity label the Windows sandbox set (job folders and
/// secret files), using the record in `data_dir` (default: throng's data
/// dir). Returns the paths cleared. Nothing to do on other systems.
pub fn reset_labels(data_dir: Option<&Path>) -> std::io::Result<Vec<PathBuf>> {
    let file = data_dir.map(Path::to_path_buf).unwrap_or_else(crate::default_data_dir).join(LABEL_RECORD);
    #[cfg(windows)]
    return windows::reset_labels(&file);
    #[cfg(not(windows))]
    {
        let _ = std::fs::remove_file(file);
        Ok(vec![])
    }
}

/// What one job may touch.
pub struct Policy {
    pub level: Level,
    /// Directories the job may read and write in full.
    pub write: Vec<PathBuf>,
    /// Strict: the only places besides `write` the job may read. `None`:
    /// everywhere except `deny_read`.
    pub read: Option<Vec<PathBuf>>,
    /// Files and directories the job may not read (the user's secrets).
    pub deny_read: Vec<PathBuf>,
    /// The home those secrets live in.
    pub home: Option<PathBuf>,
    /// Outbound network only to loopback.
    pub loopback_only: bool,
    /// Linux: refuse dangerous system calls with seccomp (strict).
    pub seccomp: bool,
    /// Variables set for every process in the job (cache and temp dirs).
    pub env: Vec<(String, String)>,
    /// Where Windows labels are recorded.
    pub record: Option<PathBuf>,
    /// Windows: label `deny_read` no-read-up.
    pub label_secrets: bool,
    #[cfg(target_os = "linux")]
    pub(crate) prepared: OnceLock<std::result::Result<linux::Prepared, String>>,
    #[cfg(windows)]
    pub(crate) prepared: OnceLock<()>,
}

impl std::fmt::Debug for Policy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Policy")
            .field("level", &self.level)
            .field("write", &self.write)
            .field("read", &self.read)
            .field("deny_read", &self.deny_read)
            .field("loopback_only", &self.loopback_only)
            .field("seccomp", &self.seccomp)
            .field("env", &self.env)
            .finish()
    }
}

impl Policy {
    /// The sandbox for a job in `dirs`, or `None` for `Level::Off`.
    /// `offline`: outbound network only to loopback. A job that downloads
    /// (a warm-up fetch, a command granted the network) also needs the cargo
    /// home in `dirs.write`; everyone else gets it read-only, so a build
    /// script cannot change the sources every other project builds from.
    pub fn new(level: Level, dirs: &JobDirs, offline: bool) -> Option<Policy> {
        if level == Level::Off {
            return None;
        }
        let real_user = dirs.home.is_none();
        let home = dirs.home.clone().or_else(home_dir);
        let mut write = vec![dirs.work.clone()];
        write.extend(dirs.write.iter().cloned());
        // Rules attach to folders that exist: make the job's own ones now.
        for w in &write {
            let _ = std::fs::create_dir_all(w);
        }
        let mut env: Vec<(String, String)> = Vec::new();
        // Marks every sandboxed process, so throng's own sandbox self-tests can tell they are
        // nested inside a sandbox (self-hosting: throng grading throng) and skip what needs a
        // real, un-nested user environment.
        env.push((ENV_NESTED.into(), level.as_str().into()));
        let scratch = dirs.scratch.clone().or_else(|| cfg!(windows).then(|| std::env::temp_dir().join("throng-sandbox")));
        if let Some(s) = &scratch {
            let cache = s.join("cache");
            let _ = std::fs::create_dir_all(&cache);
            write.push(s.clone());
            let path = |p: PathBuf| p.to_string_lossy().to_string();
            // Tool caches live with the slot: a job may not write (or poison)
            // the user's shared caches.
            if !cfg!(windows) {
                env.push(("XDG_CACHE_HOME".into(), path(cache.clone())));
            }
            env.push(("GOCACHE".into(), path(cache.join("go-build"))));
            env.push(("npm_config_cache".into(), path(cache.join("npm"))));
            if cfg!(windows) {
                // A low-integrity process cannot write the user's %TEMP%.
                let tmp = s.join("tmp");
                let _ = std::fs::create_dir_all(&tmp);
                env.push(("TEMP".into(), path(tmp.clone())));
                env.push(("TMP".into(), path(tmp)));
                // Python tools find their per-user cache through the Windows
                // known-folder API, which no variable redirects (Unix jobs get
                // XDG_CACHE_HOME above). Once a normal run has created that
                // folder, a low-integrity job gets Access denied in it, and
                // CPython's tempfile takes Access denied in an existing folder
                // for a name clash and tries the next name, up to os.TMP_MAX
                // (2^31) times: black (Django's migration tests run it) and
                // pip's cache writes spun until the job's time limit. Their
                // caches live with the slot instead.
                env.push(("BLACK_CACHE_DIR".into(), path(cache.join("black"))));
                env.push(("PIP_CACHE_DIR".into(), path(cache.join("pip"))));
            }
        }
        write.extend(temp_dirs());
        let write = canon_all(write);
        let deny_read = secret_paths(home.as_deref(), real_user);
        let read = (level == Level::Strict).then(|| canon_all(strict_read_roots(&write, &dirs.read, home.as_deref())));
        Some(Policy {
            level,
            write,
            read,
            deny_read,
            home: home.map(|h| canon(&h)),
            loopback_only: offline,
            seccomp: level == Level::Strict,
            env,
            record: Some(dirs.record.clone().unwrap_or_else(|| crate::default_data_dir().join(LABEL_RECORD))),
            label_secrets: !real_user || dirs.label_user_secrets,
            #[cfg(any(target_os = "linux", windows))]
            prepared: OnceLock::new(),
        })
    }

    /// Do the slow, one-time work now instead of at the first spawn: build
    /// the Landlock rules (Linux), label the job's directories (Windows).
    /// Errors are returned again at spawn time.
    pub fn prepare(&self) -> anyhow::Result<()> {
        #[cfg(target_os = "linux")]
        linux::prepared(self).map_err(|e| anyhow::anyhow!("{e}"))?;
        #[cfg(windows)]
        windows::prepare(self);
        Ok(())
    }

    /// Do this policy's jobs run at low integrity (the Windows sandbox)?
    /// False on other systems, and on Windows for jobs that must write a
    /// shared folder (they run at normal integrity).
    pub fn low_integrity(&self) -> bool {
        #[cfg(windows)]
        return windows::low_ok(self) && windows::low_token().is_some();
        #[cfg(not(windows))]
        false
    }

    /// Set the policy's variables on a job and drop secret ones the job
    /// would otherwise inherit (`given`: variables the engine set itself).
    pub(crate) fn job_env(&self, given: &[(String, String)]) -> (Vec<(String, String)>, Vec<String>) {
        let set = self.env.iter().filter(|(k, _)| !given.iter().any(|(g, _)| g.eq_ignore_ascii_case(k))).cloned().collect();
        let remove = std::env::vars_os().filter_map(|(k, _)| k.into_string().ok()).filter(|k| is_secret_env(k) && !given.iter().any(|(g, _)| g.eq_ignore_ascii_case(k))).collect();
        (set, remove)
    }
}

/// True for environment variables that hold credentials. Jobs never see them.
pub fn is_secret_env(name: &str) -> bool {
    const EXACT: &[&str] = &["SSH_AUTH_SOCK", "GPG_AGENT_INFO", "AWS_ACCESS_KEY_ID", "DOCKER_AUTH_CONFIG", "GOOGLE_APPLICATION_CREDENTIALS"];
    const SUFFIX: &[&str] = &["_TOKEN", "_API_KEY", "_APIKEY", "_KEY", "_SECRET", "_SECRET_KEY", "_PASSWORD", "_PASSWD", "_CREDENTIALS", "_AUTH"];
    let n = name.to_ascii_uppercase();
    EXACT.contains(&n.as_str()) || SUFFIX.iter().any(|s| n.ends_with(s)) || n.contains("SECRET")
}

/// The user's home: HOME, or USERPROFILE on Windows.
pub fn home_dir() -> Option<PathBuf> {
    let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(var).filter(|v| !v.is_empty()).map(PathBuf::from)
}

/// The user's cargo home: CARGO_HOME, else ~/.cargo.
pub fn cargo_home_dir() -> Option<PathBuf> {
    cargo_home(home_dir().as_deref())
}

fn cargo_home(home: Option<&Path>) -> Option<PathBuf> {
    std::env::var_os("CARGO_HOME").filter(|v| !v.is_empty()).map(PathBuf::from).or_else(|| home.map(|h| h.join(".cargo")))
}

fn rustup_home(home: Option<&Path>) -> Option<PathBuf> {
    std::env::var_os("RUSTUP_HOME").filter(|v| !v.is_empty()).map(PathBuf::from).or_else(|| home.map(|h| h.join(".rustup")))
}

/// Where secrets live, relative to a home.
pub const HOME_SECRETS: &[&str] = &[
    ".ssh",
    ".aws",
    ".azure",
    ".config/gh",
    ".config/gcloud",
    ".docker",
    ".gnupg",
    ".kube",
    ".npmrc",
    ".pypirc",
    ".netrc",
    "_netrc",
    ".git-credentials",
    ".cargo/credentials",
    ".cargo/credentials.toml",
];

/// The user's secret files and folders: the ones under `home`, plus (for the
/// real user) the cargo home's credentials, the GitHub CLI's Windows config
/// and, under WSL, the same files in the Windows user folders.
fn secret_paths(home: Option<&Path>, real_user: bool) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = Vec::new();
    let add_home = |h: &Path, v: &mut Vec<PathBuf>| v.extend(HOME_SECRETS.iter().map(|s| h.join(s)));
    if let Some(h) = home {
        add_home(h, &mut v);
    }
    if real_user {
        if let Some(c) = cargo_home(home) {
            v.push(c.join("credentials"));
            v.push(c.join("credentials.toml"));
        }
        if let Some(x) = std::env::var_os("XDG_CONFIG_HOME").filter(|x| !x.is_empty()) {
            v.push(PathBuf::from(x).join("gh"));
        }
        if cfg!(windows) {
            if let Some(a) = std::env::var_os("APPDATA") {
                v.push(PathBuf::from(a).join("GitHub CLI"));
            }
        }
        if cfg!(target_os = "linux") && std::env::var_os("WSL_DISTRO_NAME").is_some() {
            if let Ok(rd) = std::fs::read_dir("/mnt/c/Users") {
                for e in rd.flatten() {
                    let name = e.file_name().to_string_lossy().to_lowercase();
                    if ["public", "default", "default user", "all users"].contains(&name.as_str()) || !e.path().is_dir() {
                        continue;
                    }
                    add_home(&e.path(), &mut v);
                    v.push(e.path().join("AppData").join("Roaming").join("GitHub CLI"));
                }
            }
        }
    }
    let mut out: Vec<PathBuf> = v.iter().map(|p| canon(p)).collect();
    out.sort();
    out.dedup();
    out
}

/// The OS temp folders a job may write.
fn temp_dirs() -> Vec<PathBuf> {
    let mut v = Vec::new();
    if cfg!(windows) {
        // Windows jobs get the slot's own temp dir (see `Policy::new`).
        return v;
    }
    let t = std::env::temp_dir();
    if cfg!(target_os = "macos") {
        // $TMPDIR is /var/folders/<xx>/<id>/T; its parent also holds the
        // per-user cache dir (C) that xcrun and clang write.
        if let Some(parent) = canon(&t).parent().filter(|p| p.starts_with("/private/var/folders")) {
            v.push(parent.to_path_buf());
        }
        v.push(t);
        v.extend(["/private/tmp", "/private/var/tmp"].map(PathBuf::from));
    } else {
        v.push(t);
        v.extend(["/tmp", "/var/tmp", "/dev/shm"].map(PathBuf::from));
    }
    v.into_iter().filter(|p| p.is_dir()).collect()
}

/// Strict: what a job may read besides its own directories: the repo,
/// system directories and toolchains.
fn strict_read_roots(write: &[PathBuf], extra: &[PathBuf], home: Option<&Path>) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = write.iter().chain(extra.iter()).cloned().collect();
    if cfg!(unix) {
        v.extend(
            [
                "/usr",
                "/lib",
                "/lib32",
                "/lib64",
                "/libx32",
                "/bin",
                "/sbin",
                "/etc",
                "/opt",
                "/proc",
                "/sys",
                "/dev",
                "/run",
                "/var/lib",
                "/nix",
                "/snap",
                "/gnu",
                "/System",
                "/Library",
                "/Applications",
                "/private/etc",
                "/private/var/db",
                "/Volumes",
            ]
            .map(PathBuf::from),
        );
    }
    v.extend(cargo_home(home));
    v.extend(rustup_home(home));
    for var in ["GOROOT", "GOMODCACHE", "JAVA_HOME", "NVM_DIR", "PYENV_ROOT", "VOLTA_HOME", "BUN_INSTALL", "DENO_DIR"] {
        if let Some(p) = std::env::var_os(var).filter(|p| !p.is_empty()) {
            v.push(PathBuf::from(p));
        }
    }
    if let Some(h) = home {
        for d in ["go/pkg/mod", ".m2", ".gradle", ".npm", ".nvm", ".pyenv", ".rbenv", ".volta", ".bun", ".deno", ".local/bin", ".local/lib", ".cache/throng"] {
            v.push(h.join(d));
        }
    }
    if let Some(r) = std::env::var_os("XDG_RUNTIME_DIR") {
        v.push(PathBuf::from(r).join("throng"));
    }
    // Every PATH entry, plus the prefix of a .../bin entry (its lib and
    // share folders), unless that prefix is the home itself.
    if let Some(path) = std::env::var_os("PATH") {
        for p in std::env::split_paths(&path) {
            if !p.is_absolute() {
                continue;
            }
            if let Some(prefix) = p.parent().filter(|_| p.file_name().is_some_and(|n| n == "bin")) {
                let is_home = home.is_some_and(|h| prefix == h || prefix == h.join(".local"));
                if !is_home && prefix.parent().is_some() {
                    v.push(prefix.to_path_buf());
                }
            }
            v.push(p);
        }
    }
    v.into_iter().filter(|p| p.exists()).collect()
}

/// Canonical form of a path that exists; others as given.
fn canon(p: &Path) -> PathBuf {
    std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

fn canon_all(v: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = v.iter().map(|p| canon(p)).collect();
    out.sort();
    out.dedup();
    out
}

/// The Seatbelt profile macOS jobs of `p` run under (any OS can build it).
pub fn seatbelt_profile(p: &Policy) -> String {
    macos::profile(p)
}

/// What the sandbox enforces on this machine, for check results:
/// `standard (landlock v7, netns)`, `off`.
pub fn summary(level: Level, offline: bool) -> String {
    if level == Level::Off {
        return "off".into();
    }
    format!("{} ({})", level.as_str(), backend(level, offline))
}

#[allow(unused_variables)]
fn backend(level: Level, offline: bool) -> String {
    #[cfg(target_os = "linux")]
    return linux::describe(level, offline);
    #[cfg(target_os = "macos")]
    return macos::describe(level, offline);
    #[cfg(windows)]
    return windows::describe(level, offline);
    #[allow(unreachable_code)]
    "not enforced on this OS".into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels_parse() {
        assert_eq!(Level::parse("Strict"), Some(Level::Strict));
        assert_eq!(Level::parse(" off "), Some(Level::Off));
        assert_eq!(Level::parse("standard"), Some(Level::Standard));
        assert_eq!(Level::parse("paranoid"), None);
        assert_eq!(Level::default(), Level::Standard);
    }

    #[test]
    fn level_from_repo_config() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join(".throng")).unwrap();
        std::fs::write(d.path().join(".throng").join("config.toml"), "sandbox = \"strict\"\n[session]\nmode = \"ask\"\n").unwrap();
        assert_eq!(read_level(&d.path().join(".throng").join("config.toml")).as_deref(), Some("strict"));
        std::fs::write(d.path().join(".throng").join("config.toml"), "[sandbox]\nlevel = \"off\"\n").unwrap();
        assert_eq!(read_level(&d.path().join(".throng").join("config.toml")).as_deref(), Some("off"));
    }

    #[test]
    fn secret_env_names() {
        for k in ["ANTHROPIC_API_KEY", "GH_TOKEN", "github_token", "AWS_SECRET_ACCESS_KEY", "AWS_ACCESS_KEY_ID", "CARGO_REGISTRY_TOKEN", "SSH_AUTH_SOCK", "THRONG_REMOTE_CACHE_TOKEN", "DB_PASSWORD"] {
            assert!(is_secret_env(k), "{k}");
        }
        for k in ["PATH", "HOME", "CARGO_TARGET_DIR", "RUST_BACKTRACE", "TERM", "LANG", "KEYTIMEOUT", "CARGO_HOME"] {
            assert!(!is_secret_env(k), "{k}");
        }
    }

    #[test]
    fn off_has_no_policy_and_secrets_come_from_the_given_home() {
        let d = tempfile::tempdir().unwrap();
        let dirs = JobDirs { work: d.path().join("w"), home: Some(d.path().join("home")), ..Default::default() };
        assert!(Policy::new(Level::Off, &dirs, true).is_none());
        let p = Policy::new(Level::Standard, &dirs, true).unwrap();
        assert!(p.deny_read.iter().any(|s| s.ends_with(".ssh")));
        assert!(p.deny_read.iter().all(|s| s.starts_with(d.path().join("home")) || s.starts_with(canon(&d.path().join("home")))), "{:?}", p.deny_read);
        assert!(p.loopback_only && !p.seccomp && p.read.is_none());
        let s = Policy::new(Level::Strict, &dirs, false).unwrap();
        assert!(s.seccomp && s.read.is_some() && !s.loopback_only);
    }
}
