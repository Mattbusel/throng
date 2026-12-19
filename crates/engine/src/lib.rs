//! throng-engine: the multi-core verification engine.
//!
//! One engine owns the machine's cores and serves build/test/lint checks to
//! every agent. Results are content addressed (key = hash of the exact input
//! files the check depends on + command + toolchain), identical checks from
//! any agent coalesce onto one run, blocking work is pinned to the fast cores
//! while speculative pre-checks use the slow ones, and every result records
//! the real exit code and output that backs it.

pub mod cache;
pub mod cpu;
pub mod detect;
pub mod fastcopy;
pub mod faults;
pub mod gate;
pub mod gc;
#[cfg(windows)]
pub mod hidden;
pub mod keyscan;
pub mod lanes;
pub mod mutate;
pub mod proc;
pub mod remote_cache;
pub mod rust;
pub use keyscan as secrets;
pub mod sandbox;
pub mod slots;
pub mod tamper;
pub mod tree;

use anyhow::{anyhow, Result};
use cache::{Cache, UnitResult};
use cpu::Topology;
use parking_lot::Mutex;
use proc::{mask_of, run_in_job, tokio_util_cancel::Token, JobObject, Spawn};
use rust::{RustModel, UnitKind, UnitSpec};
use serde::{Deserialize, Serialize};
use slots::Slot;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::{broadcast, watch, Notify};
use tree::{hex, BaseTree, Hash, HashMemo, WorkspaceState};

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Priority {
    /// An agent is waiting on this result right now.
    Blocking = 0,
    /// Pre-check of an agent's latest edit, run on idle cores.
    Speculative = 1,
}

#[derive(Clone, Debug)]
pub struct EngineConfig {
    pub data_dir: PathBuf,
    /// Build slots per project (each has its own warm target dir).
    pub slots_per_project: usize,
    /// Upper bound on concurrently running jobs across all projects.
    pub max_running: usize,
    /// Run every job at below-normal OS priority so the desktop stays smooth.
    pub below_normal: bool,
    pub job_timeout: Duration,
    /// Disable outbound network for agent-requested commands (cargo offline,
    /// proxies pointed at a dead port). Warm-up builds may still fetch.
    pub offline: bool,
    /// Pin jobs to core lanes (Windows job objects). Off = let the OS decide.
    pub pin_lanes: bool,
    /// Persist results on disk.
    pub persist_cache: bool,
    /// Shared remote cache level (None = local only). `default_in` reads the
    /// environment and user config; projects may add `[cache]` in .throng/config.toml.
    pub remote_cache: Option<remote_cache::RemoteConfig>,
    /// Most compile processes one job may start (CARGO_BUILD_JOBS). `None`:
    /// follow the job's core lanes.
    pub max_build_jobs: Option<usize>,
    /// OS sandbox level for every job. `None`: per project, from
    /// THRONG_SANDBOX, `.throng/config.toml` or the user config (see `sandbox`).
    pub sandbox: Option<sandbox::Level>,
    /// Whose secrets the sandbox hides. `None`: the user's (tests use a fake home).
    pub sandbox_home: Option<PathBuf>,
    /// Evict idle project folders when projects/ is over the cap, at most
    /// once per `gc::AUTO_INTERVAL`, when a project is opened (see `gc`).
    pub auto_gc: bool,
}

impl EngineConfig {
    pub fn default_in(data_dir: PathBuf) -> EngineConfig {
        let lanes = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(8);
        EngineConfig {
            data_dir,
            slots_per_project: (lanes / 4).clamp(2, 8),
            max_running: (lanes / 2).max(2),
            below_normal: true,
            job_timeout: Duration::from_secs(20 * 60),
            offline: true,
            pin_lanes: true,
            persist_cache: true,
            remote_cache: remote_cache::RemoteConfig::resolve(None),
            max_build_jobs: None,
            sandbox: None,
            sandbox_home: None,
            auto_gc: true,
        }
    }
}

/// THRONG_HOME, else the per-user data folder: %LOCALAPPDATA%\throng on
/// Windows, ~/Library/Application Support/throng on macOS,
/// $XDG_DATA_HOME/throng or ~/.local/share/throng elsewhere. Never a shared
/// temp folder when the user has a home: other users could plant cache
/// entries there.
pub fn default_data_dir() -> PathBuf {
    let nonempty = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    if let Some(p) = nonempty("THRONG_HOME") {
        return p;
    }
    let per_user = if cfg!(windows) {
        nonempty("LOCALAPPDATA")
    } else if cfg!(target_os = "macos") {
        nonempty("HOME").map(|h| h.join("Library").join("Application Support"))
    } else {
        nonempty("XDG_DATA_HOME").or_else(|| nonempty("HOME").map(|h| h.join(".local").join("share")))
    };
    per_user.map(|p| p.join("throng")).unwrap_or_else(|| std::env::temp_dir().join("throng"))
}

/// Everything the UI needs to animate the engine, emitted as it happens.
#[derive(Clone, Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EngineEvent {
    JobQueued {
        job: u64,
        agent: String,
        profile: String,
        priority: Priority,
        units: Vec<String>,
    },
    JobStarted {
        job: u64,
        slot: usize,
        lanes: Vec<usize>,
    },
    Lanes {
        map: Vec<(u64, Vec<usize>)>,
    },
    JobPhase {
        job: u64,
        phase: String,
    },
    JobFinished {
        job: u64,
        ok: bool,
        ms: u64,
        cpu_ms: u64,
        units: usize,
        cancelled: bool,
    },
    Promoted {
        job: u64,
    },
    CacheHit {
        agent: String,
        profile: String,
        units: usize,
        saved_ms: u64,
    },
    Coalesced {
        agent: String,
        job: u64,
    },
    ProjectReady {
        project: String,
        units: usize,
        ms: u64,
    },
    /// A cache entry failed its integrity check; it was dropped and the unit runs for real.
    CacheIntegrityMiss {
        key: String,
        reason: String,
    },
    /// The acceptance gate re-ran units whose cached result came from another agent.
    Reverified {
        agent: String,
        profile: String,
        units: usize,
        evicted: usize,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// Every unit came from the cache; nothing ran.
    Hit,
    /// Waited on runs another agent had already started.
    Coalesced,
    /// Some units cached, the rest ran now.
    Partial,
    /// Everything ran now.
    Ran,
    /// Every missing unit came from the shared remote cache; nothing ran.
    RemoteHit,
}

/// A verified check result. `units` hold the real exit codes and output.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CheckResult {
    pub profile: String,
    pub agent: String,
    pub ok: bool,
    pub outcome: Outcome,
    pub units: Vec<UnitResult>,
    pub units_cached: usize,
    pub units_ran: usize,
    pub wait_ms: u64,
    pub state_id: String,
    pub summary: String,
    /// The OS sandbox the project's jobs run in: `standard (landlock v7, netns loopback only)`.
    #[serde(default)]
    pub sandbox: String,
    /// Cache entries that failed their integrity check while serving this check.
    #[serde(default)]
    pub cache_integrity_misses: usize,
    /// Units re-run for real by the acceptance gate instead of trusting another agent's cached result.
    #[serde(default)]
    pub reverified: usize,
    /// Cached failures contradicted by a passing re-run (evicted).
    #[serde(default)]
    pub evicted: usize,
    /// Units whose result is a timeout: they hit the engine's time limit
    /// (and, when tests were still running, hit it again on one retry).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub timed_out: Vec<String>,
}

impl CheckResult {
    pub fn counts(&self) -> rust::TestCounts {
        let mut t = rust::TestCounts::default();
        for u in &self.units {
            if let Some(c) = &u.counts {
                t.passed += c.passed;
                t.failed += c.failed;
                t.ignored += c.ignored;
            }
        }
        t
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CommandOutput {
    pub exit_code: i32,
    pub output: String,
    pub duration_ms: u64,
    pub timed_out: bool,
    /// Files the command changed in the workspace (path, new content or None if deleted).
    #[serde(skip)]
    pub changed: Vec<(String, Option<Vec<u8>>)>,
    pub changed_paths: Vec<String>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum ProjectKind {
    Rust,
    Generic,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Profile {
    pub name: String,
    pub program: String,
    pub args: Vec<String>,
    /// Glob patterns of input files (generic projects). Empty = every file.
    pub inputs: Vec<String>,
    pub rust_test: bool,
}

#[derive(Default, Debug, Serialize, Clone)]
pub struct EngineStats {
    /// Units served by the remote cache.
    pub remote_hits: u64,
    /// Checks answered entirely by the remote cache (builds not run).
    pub builds_saved: u64,
    pub requests: u64,
    pub hits: u64,
    pub coalesced: u64,
    pub partial: u64,
    pub ran: u64,
    pub units_run: u64,
    pub units_cached: u64,
    pub jobs_cancelled: u64,
    pub cpu_ms: u64,
    pub saved_ms: u64,
    pub commands: u64,
}

#[derive(Default)]
struct Counters {
    remote_hits: AtomicU64,
    builds_saved: AtomicU64,
    requests: AtomicU64,
    hits: AtomicU64,
    coalesced: AtomicU64,
    partial: AtomicU64,
    ran: AtomicU64,
    units_run: AtomicU64,
    units_cached: AtomicU64,
    jobs_cancelled: AtomicU64,
    cpu_ms: AtomicU64,
    saved_ms: AtomicU64,
    commands: AtomicU64,
}

pub struct Project {
    pub id: String,
    pub name: String,
    pub base: Arc<BaseTree>,
    pub kind: ProjectKind,
    pub profiles: Vec<Profile>,
    /// OS sandbox level of the project's jobs.
    pub sandbox: sandbox::Level,
    /// Profiles that come from the repository's `throng.toml` (the rest are
    /// built in or detected).
    configured: Vec<String>,
    dir: PathBuf,
    model: Mutex<Option<Arc<RustModel>>>,
    ready: tokio::sync::OnceCell<std::result::Result<(), String>>,
    warmed: std::sync::atomic::AtomicBool,
    /// Largest job memory peak seen for this project (bytes), from job objects.
    peak_mem: AtomicU64,
    /// Build slots of the project's directory. A project re-opened on a new
    /// base shares its predecessor's pool: the slots are the same folders, so
    /// they must be handed out by one owner.
    pool: Arc<Mutex<SlotPool>>,
}

struct SlotPool {
    idle: Vec<Slot>,
    /// Ids of every slot that exists (idle or checked out by a running job).
    /// A new slot takes the lowest free id, so a slot folder is never handed
    /// to two jobs at once, even after a slot is lost to a failure.
    ids: BTreeSet<usize>,
    max: usize,
    /// Warm target dir new slots are cloned from, and what they may share.
    template: Option<(PathBuf, slots::ShareRule)>,
}

impl Project {
    pub fn model(&self) -> Option<Arc<RustModel>> {
        self.model.lock().clone()
    }

    pub fn profile(&self, name: &str) -> Option<&Profile> {
        self.profiles.iter().find(|p| p.name == name)
    }

    /// The main check: the profile every hand-back, swarm result, `throng
    /// check` and `throng_verify` runs by default ([`main_profile`]: one
    /// named "test", configured or detected, else the first that runs tests).
    /// "test" when there is none, which is no profile at all: a repository
    /// whose only checks are lint, build or typecheck has no main check, so
    /// a lint pass never stands in for tests.
    pub fn default_profile(&self) -> &str {
        main_profile(&self.profiles).unwrap_or("test")
    }

    /// Does the repository have a main check ([`Project::default_profile`])?
    pub fn has_main_check(&self) -> bool {
        main_profile(&self.profiles).is_some()
    }

    /// Why the repository has no main check, in the words every surface
    /// prints (`throng ci`, swarms, `throng check`, `throng_verify`), or None
    /// when it has one: "no check: the suite is too large to run on every
    /// change; set [check.test] in throng.toml".
    pub fn no_check_reason(&self) -> Option<String> {
        if self.has_main_check() {
            return None;
        }
        let why = if detect::large_suite(&self.base.root).is_some() {
            "the suite is too large to run on every change".to_string()
        } else if !self.profiles.is_empty() {
            format!("this repository's checks ({}) run no tests", self.profiles.iter().map(|p| p.name.as_str()).collect::<Vec<_>>().join(", "))
        } else {
            "no test command is configured or detected for this repository".to_string()
        };
        Some(format!("no check: {why}; set [check.test] in throng.toml"))
    }

    /// Does the profile come from the repository's `throng.toml` (a
    /// configured check) rather than built-in Rust profiles or detection?
    pub fn is_configured(&self, profile: &str) -> bool {
        self.configured.iter().any(|c| c == profile)
    }

    fn free_capacity(&self) -> usize {
        let p = self.pool.lock();
        p.idle.len() + p.max.saturating_sub(p.ids.len())
    }

    pub fn slots_created(&self) -> usize {
        self.pool.lock().ids.len()
    }
}

enum SlotTicket {
    Ready(Slot),
    New(usize),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum JobEnd {
    Done,
    Cancelled,
}

enum Payload {
    Check {
        units: Vec<(UnitSpec, Hash)>,
    },
    /// `env`: extra variables for this command. `link_deps`: link the
    /// repository's installed dependency folders into the slot first, as a check does.
    Command {
        argv: Vec<String>,
        env: Vec<(String, String)>,
        link_deps: bool,
        timeout: Duration,
        network: bool,
        reply: Mutex<Option<tokio::sync::oneshot::Sender<Result<CommandOutput>>>>,
    },
    Warmup,
}

struct JobShared {
    id: u64,
    agent: String,
    profile: String,
    priority: Priority,
    requesters: HashSet<String>,
    state_id: Hash,
    cancel: Token,
    job_obj: Option<Arc<JobObject>>,
    unit_keys: Vec<Hash>,
    enq: Instant,
    started: Option<Instant>,
    /// Why the job ended without producing results (environment failures).
    note: Option<String>,
    /// Units that hit the time limit in this job (never cached); the check
    /// that asked for them decides whether they run again.
    timeouts: Vec<TimedOut>,
}

struct Job {
    shared: Arc<Mutex<JobShared>>,
    done: watch::Sender<Option<JobEnd>>,
    project: Arc<Project>,
    state: WorkspaceState,
    payload: Payload,
}

#[derive(Default)]
struct Sched {
    next_id: u64,
    queue: Vec<Arc<Job>>,
    running: Vec<Arc<Job>>,
    inflight_units: HashMap<Hash, Arc<Job>>,
}

struct Inner {
    cfg: EngineConfig,
    topo: Topology,
    salt: Vec<u8>,
    memo: HashMemo,
    cache: Cache,
    remote: parking_lot::RwLock<Option<Arc<remote_cache::RemoteCache>>>,
    /// Remote fixed by the config or environment; projects cannot override it.
    remote_fixed: bool,
    sched: Mutex<Sched>,
    wake: Notify,
    events: broadcast::Sender<EngineEvent>,
    projects: Mutex<HashMap<String, Arc<Project>>>,
    /// `projects/<folder>.lock` of every project folder this engine opened,
    /// held for its life so a GC never evicts a folder in use.
    project_locks: Mutex<HashMap<String, Option<std::fs::File>>>,
    /// Which build-slot namespace this process owns, and the lock that holds it.
    instance: usize,
    _instance_lock: Option<std::fs::File>,
    /// `instances/<N>.projects.lock`: tells a GC that this instance locks
    /// every project folder it uses (see `gc::marker_path`).
    _gc_marker: Option<std::fs::File>,
    counters: Counters,
    lanes_now: Mutex<HashMap<u64, Vec<usize>>>,
    /// The arena's fault hook (see `faults`).
    #[cfg(feature = "arena")]
    faults: parking_lot::RwLock<Option<Arc<dyn faults::FaultHook>>>,
}

#[derive(Clone)]
pub struct Engine {
    inner: Arc<Inner>,
}

#[derive(Clone, Debug, Serialize)]
pub struct JobView {
    pub id: u64,
    pub agent: String,
    pub profile: String,
    pub priority: Priority,
    pub running: bool,
    pub lanes: Vec<usize>,
    pub age_ms: u64,
    pub units: usize,
}

#[derive(Clone, Debug, Serialize)]
pub struct EngineSnapshot {
    pub topology: Topology,
    pub jobs: Vec<JobView>,
    pub stats: EngineStats,
    pub cache_entries: usize,
}

/// Take the lowest free instance number in `data_dir`, held by an exclusively
/// opened lock file for the life of the process (the OS releases it on exit,
/// even after a crash).
fn claim_instance(data_dir: &Path) -> (usize, Option<std::fs::File>) {
    let dir = data_dir.join("instances");
    let _ = std::fs::create_dir_all(&dir);
    for n in 0..64 {
        let mut o = std::fs::OpenOptions::new();
        o.create(true).truncate(false).write(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            o.share_mode(0);
        }
        if let Ok(f) = o.open(dir.join(format!("{n}.lock"))) {
            #[cfg(not(windows))]
            {
                use std::os::unix::io::AsRawFd;
                if unsafe { libc_flock(f.as_raw_fd()) } != 0 {
                    continue;
                }
            }
            return (n, Some(f));
        }
    }
    (64 + (std::process::id() as usize % 1000), None)
}

#[cfg(not(windows))]
pub(crate) unsafe fn libc_flock(fd: i32) -> i32 {
    extern "C" {
        fn flock(fd: i32, op: i32) -> i32;
    }
    flock(fd, 2 | 4) // LOCK_EX | LOCK_NB
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn toolchain_salt() -> Vec<u8> {
    let mut s = Vec::new();
    for (prog, arg) in [("rustc", "-vV"), ("cargo", "-V")] {
        let mut c = std::process::Command::new(prog);
        c.arg(arg);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            c.creation_flags(0x0800_0000);
        }
        if let Ok(o) = c.output() {
            s.extend_from_slice(&o.stdout);
        }
    }
    // v2: results recorded before slots stopped sharing workspace artifacts
    // (cargo's build-dir layout) may belong to another state; never serve them.
    s.extend_from_slice(b"throng-engine-v2");
    s
}

impl Engine {
    /// Record a deterministic result: local first, then the shared remote level.
    async fn store(&self, k: Hash, r: UnitResult) {
        #[cfg(feature = "arena")]
        let r = {
            let mut r = r;
            if let Some(h) = self.faults() {
                let agent = r.ran_for.clone();
                h.cache_write(&agent, &hex(&k), &mut r);
            }
            r
        };
        let r = self.inner.cache.put(k, r);
        let remote = self.inner.remote.read().clone();
        if let Some(rc) = remote {
            rc.put(&k, &r).await;
        }
    }

    pub fn new(cfg: EngineConfig) -> Engine {
        let topo = Topology::detect();
        let cache_dir = if cfg.persist_cache { Some(cfg.data_dir.join("cache")) } else { None };
        let (tx, _) = broadcast::channel(8192);
        let (instance, lock) = claim_instance(&cfg.data_dir);
        let gc_marker = lock.as_ref().and_then(|_| gc::hold_marker(&cfg.data_dir, instance));
        let inner = Arc::new(Inner {
            instance,
            _instance_lock: lock,
            _gc_marker: gc_marker,
            topo,
            salt: toolchain_salt(),
            memo: HashMemo::default(),
            cache: Cache::new(cache_dir),
            remote: parking_lot::RwLock::new(cfg.remote_cache.as_ref().and_then(remote_cache::RemoteCache::new).map(Arc::new)),
            remote_fixed: std::env::var(remote_cache::ENV_URL).map(|v| !v.trim().is_empty()).unwrap_or(false),
            sched: Mutex::new(Sched::default()),
            wake: Notify::new(),
            events: tx,
            projects: Mutex::new(HashMap::new()),
            project_locks: Mutex::new(HashMap::new()),
            counters: Counters::default(),
            lanes_now: Mutex::new(HashMap::new()),
            #[cfg(feature = "arena")]
            faults: parking_lot::RwLock::new(None),
            cfg,
        });
        let e = Engine { inner };
        let d = e.clone();
        tokio::spawn(async move { d.dispatch_loop().await });
        e
    }

    /// Arena: route this engine's jobs, slots and cache through `hook`.
    #[cfg(feature = "arena")]
    pub fn set_faults(&self, hook: Option<Arc<dyn faults::FaultHook>>) {
        *self.inner.faults.write() = hook;
    }

    /// Arena: the fault hook, if one is set.
    #[cfg(feature = "arena")]
    pub fn faults(&self) -> Option<Arc<dyn faults::FaultHook>> {
        self.inner.faults.read().clone()
    }

    /// Arena: every cached result in memory, as (key, ok, digest of the exit
    /// code and failing tests), sorted by key. Containment compares it across
    /// runs; output text is left out because it carries timings.
    #[cfg(feature = "arena")]
    pub fn cache_digest(&self) -> Vec<(String, bool, String)> {
        self.inner.cache.entries().into_iter().map(|(k, r)| (hex(&k), r.ok, hex(&tree::hash_bytes(format!("{}:{:?}", r.exit_code, r.failing).as_bytes()))[..16].to_string())).collect()
    }

    fn report_misses(&self) {
        for m in self.inner.cache.take_misses() {
            self.emit(EngineEvent::CacheIntegrityMiss { key: m.key, reason: m.reason });
        }
    }

    /// A cached result for `agent`, through the arena's hook when one is set.
    fn cache_get(&self, _agent: &str, k: &Hash) -> Option<Arc<UnitResult>> {
        let got = self.inner.cache.get(k);
        self.report_misses();
        let r = got?;
        #[cfg(feature = "arena")]
        if let Some(h) = self.faults() {
            if let Some(x) = h.cache_read(_agent, &hex(k), &r) {
                return Some(Arc::new(x));
            }
        }
        Some(r)
    }

    /// Start a job's process, through the arena's hook when one is set.
    async fn spawn_job(&self, _site: faults::Site, obj: &Arc<JobObject>, spec: Spawn<'_>, cancel: &Token) -> Result<proc::Captured> {
        #[cfg(feature = "arena")]
        if let Some(h) = self.faults() {
            match h.before_spawn(&_site) {
                Some(faults::SpawnFault::Fail { exit_code, output }) => return Ok(proc::Captured { exit_code, output, ..Default::default() }),
                Some(faults::SpawnFault::Timeout) => return Ok(proc::Captured { exit_code: -1, output: "[throng: timed out]".into(), timed_out: true, ..Default::default() }),
                Some(faults::SpawnFault::Delay { ms }) => tokio::time::sleep(Duration::from_millis(ms)).await,
                None => {}
            }
            let mut r = run_in_job(obj, spec, cancel).await;
            if let Ok(c) = r.as_mut() {
                h.after_run(&_site, &mut c.exit_code, &mut c.output);
            }
            return r;
        }
        run_in_job(obj, spec, cancel).await
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_capturing_json(
        &self,
        site: faults::Site,
        obj: &Arc<JobObject>,
        prog: &str,
        args: &[String],
        cwd: &Path,
        env: &[(String, String)],
        timeout: Duration,
        cancel: &Token,
    ) -> (proc::Captured, Vec<String>) {
        run_capturing_json_with(self, site, obj, prog, args, cwd, env, timeout, cancel).await
    }

    pub fn config(&self) -> &EngineConfig {
        &self.inner.cfg
    }

    /// A directory only this process writes to (per-instance scratch space).
    pub fn instance_dir(&self) -> PathBuf {
        if self.inner.instance == 0 {
            self.inner.cfg.data_dir.clone()
        } else {
            self.inner.cfg.data_dir.join("instances").join(format!("i{}", self.inner.instance))
        }
    }

    /// Automatic disk GC of the data folder's projects/ (see `gc::auto`):
    /// runs in the caller's thread, bounded in time, at most once per
    /// `gc::AUTO_INTERVAL`. Off with THRONG_GC=off or `[gc] auto = false`.
    pub fn auto_gc(&self) -> Option<gc::Report> {
        let own = self.inner._instance_lock.as_ref().map(|_| self.inner.instance);
        let data = self.inner.cfg.data_dir.clone();
        let run = move || gc::auto(&data, own);
        match tokio::runtime::Handle::try_current() {
            Ok(h) if h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => tokio::task::block_in_place(run),
            _ => run(),
        }
    }

    pub fn topology(&self) -> &Topology {
        &self.inner.topo
    }

    pub fn memo(&self) -> &HashMemo {
        &self.inner.memo
    }

    pub fn subscribe(&self) -> broadcast::Receiver<EngineEvent> {
        self.inner.events.subscribe()
    }

    fn emit(&self, e: EngineEvent) {
        let _ = self.inner.events.send(e);
    }

    pub fn stats(&self) -> EngineStats {
        let c = &self.inner.counters;
        EngineStats {
            remote_hits: c.remote_hits.load(Ordering::Relaxed),
            builds_saved: c.builds_saved.load(Ordering::Relaxed),
            requests: c.requests.load(Ordering::Relaxed),
            hits: c.hits.load(Ordering::Relaxed),
            coalesced: c.coalesced.load(Ordering::Relaxed),
            partial: c.partial.load(Ordering::Relaxed),
            ran: c.ran.load(Ordering::Relaxed),
            units_run: c.units_run.load(Ordering::Relaxed),
            units_cached: c.units_cached.load(Ordering::Relaxed),
            jobs_cancelled: c.jobs_cancelled.load(Ordering::Relaxed),
            cpu_ms: c.cpu_ms.load(Ordering::Relaxed),
            saved_ms: c.saved_ms.load(Ordering::Relaxed),
            commands: c.commands.load(Ordering::Relaxed),
        }
    }

    pub fn snapshot(&self) -> EngineSnapshot {
        let s = self.inner.sched.lock();
        let lanes = self.inner.lanes_now.lock();
        let mut jobs = Vec::new();
        for (running, list) in [(true, &s.running), (false, &s.queue)] {
            for j in list.iter() {
                let sh = j.shared.lock();
                jobs.push(JobView {
                    id: sh.id,
                    agent: sh.agent.clone(),
                    profile: sh.profile.clone(),
                    priority: sh.priority,
                    running,
                    lanes: lanes.get(&sh.id).cloned().unwrap_or_default(),
                    age_ms: sh.enq.elapsed().as_millis() as u64,
                    units: sh.unit_keys.len(),
                });
            }
        }
        EngineSnapshot { topology: self.inner.topo.clone(), jobs, stats: self.stats(), cache_entries: self.inner.cache.len() }
    }

    /// Register a source tree the engine will verify. `root` must be a stable
    /// snapshot directory the engine can read from while agents work.
    pub fn open_project(&self, root: &Path, name: &str) -> Result<Arc<Project>> {
        if !self.inner.remote_fixed {
            if let Some(c) = remote_cache::RemoteConfig::resolve(Some(root)) {
                let same = self.inner.remote.read().as_ref().map(|r| r.matches(&c)).unwrap_or(false);
                if !same {
                    *self.inner.remote.write() = remote_cache::RemoteCache::new(&c).map(Arc::new);
                }
            }
        }
        let base = BaseTree::index(root, &self.inner.memo)?;
        let id = hex(&tree::hash_bytes(base.root.to_string_lossy().to_lowercase().as_bytes()))[..16].to_string();
        {
            let projects = self.inner.projects.lock();
            if let Some(p) = projects.get(&id) {
                if p.base.id == base.id {
                    return Ok(p.clone());
                }
            }
        }
        let kind = if base.files.contains_key("Cargo.toml") { ProjectKind::Rust } else { ProjectKind::Generic };
        let mut profiles = Vec::new();
        if kind == ProjectKind::Rust {
            let p = |n: &str, args: &[&str]| Profile { name: n.into(), program: "cargo".into(), args: args.iter().map(|s| s.to_string()).collect(), inputs: vec![], rust_test: false };
            let mut t = p("test", &["test"]);
            t.rust_test = true;
            profiles.push(t);
            profiles.push(p("check", &["check", "--all-targets", "--message-format=short"]));
            profiles.push(p("clippy", &["clippy", "--all-targets", "--message-format=short", "--", "-D", "warnings"]));
            profiles.push(p("fmt", &["fmt", "--all", "--", "--check"]));
            profiles.push(p("build", &["build", "--message-format=short"]));
            // Handled by the mutation module, not run as a command.
            profiles.push(p("mutation", &["test"]));
        }
        // A throng.toml check is configured unless a built-in profile of the
        // same name comes first (lookups take the first profile by name).
        let configured: Vec<String> = read_custom_profiles(&base.root).into_iter().map(|p| p.name).filter(|n| !profiles.iter().any(|b| &b.name == n)).collect();
        profiles.extend(generic_profiles(&base.root, kind == ProjectKind::Rust));
        // Several throng processes (desktop app, terminal, MCP) can share one
        // data dir: the result cache is shared, build slots are per process.
        let dir_name = if self.inner.instance == 0 { id.clone() } else { format!("{id}-i{}", self.inner.instance) };
        let projects_dir = self.inner.cfg.data_dir.join("projects");
        let dir = projects_dir.join(&dir_name);
        {
            // Hold the folder's lock before using it, so no GC evicts it.
            // A lock that could not be taken before is tried again.
            let mut locks = self.inner.project_locks.lock();
            if !matches!(locks.get(&dir_name), Some(Some(_))) {
                let l = gc::hold_project(&projects_dir, &dir_name);
                locks.insert(dir_name.clone(), l);
            }
        }
        std::fs::create_dir_all(&dir)?;
        let mut projects = self.inner.projects.lock();
        let prior = projects.get(&id).cloned();
        if let Some(p) = &prior {
            if p.base.id == base.id {
                return Ok(p.clone());
            }
        }
        let pool = match &prior {
            Some(p) => p.pool.clone(),
            None => Arc::new(Mutex::new(SlotPool { idle: Vec::new(), ids: BTreeSet::new(), max: self.inner.cfg.slots_per_project.max(1), template: None })),
        };
        let level = self.inner.cfg.sandbox.unwrap_or_else(|| sandbox::Level::resolve(Some(&base.root)));
        let proj = Arc::new(Project {
            id: id.clone(),
            name: name.to_string(),
            base,
            kind,
            profiles,
            sandbox: level,
            configured,
            dir,
            model: Mutex::new(None),
            ready: tokio::sync::OnceCell::new(),
            warmed: std::sync::atomic::AtomicBool::new(kind != ProjectKind::Rust),
            peak_mem: AtomicU64::new(prior.as_ref().map(|p| p.peak_mem.load(Ordering::Relaxed)).unwrap_or(0)),
            pool,
        });
        projects.insert(id, proj.clone());
        drop(projects);
        if self.inner.cfg.auto_gc {
            self.auto_gc();
        }
        Ok(proj)
    }

    /// Build the project once in slot 0 and learn its test units from the
    /// compiler's dep-info. Idempotent; concurrent callers share one warm-up.
    pub async fn ensure_ready(&self, project: &Arc<Project>) -> Result<()> {
        if project.kind != ProjectKind::Rust {
            return Ok(());
        }
        let r = project
            .ready
            .get_or_init(|| async {
                let t0 = Instant::now();
                let state = WorkspaceState::new(project.base.clone());
                let (job, mut rx) = self.enqueue(project.clone(), state, "warmup", "engine", Priority::Blocking, Payload::Warmup, vec![]);
                let _ = job;
                wait_end(&mut rx).await;
                match project.model() {
                    Some(m) => {
                        self.emit(EngineEvent::ProjectReady { project: project.name.clone(), units: m.units.len(), ms: t0.elapsed().as_millis() as u64 });
                        Ok(())
                    }
                    None => {
                        // The base does not build (for example a seeded compile error).
                        // Checks still work, as whole-crate runs without per-unit caching.
                        tracing::warn!("warm-up build failed for {}; running checks without test-unit model", project.name);
                        self.emit(EngineEvent::ProjectReady { project: project.name.clone(), units: 0, ms: t0.elapsed().as_millis() as u64 });
                        Ok(())
                    }
                }
            })
            .await;
        r.clone().map_err(|e| anyhow!(e))
    }

    fn plan(&self, project: &Project, state: &WorkspaceState, profile: &Profile) -> Vec<(UnitSpec, Hash)> {
        // The sandbox level is part of the key: a test that writes outside
        // its slot passes unsandboxed and fails sandboxed.
        let salt = [&self.inner.salt[..], profile.name.as_bytes(), profile.program.as_bytes(), profile.args.join("\u{1}").as_bytes(), project.sandbox.as_str().as_bytes()].concat();
        if profile.rust_test {
            if let Some(m) = project.model() {
                let units = m.units_for(state);
                let keys = m.unit_keys(&units, state, &salt);
                return units.into_iter().zip(keys).collect();
            }
        }
        let unit = UnitSpec { id: profile.name.clone(), kind: UnitKind::Test, name: profile.name.clone(), src: String::new(), deps: BTreeSet::new(), needs_lib: false };
        let key = if let (Some(m), true) = (project.model(), profile.inputs.is_empty()) {
            let fmt = profile.name == "fmt";
            m.whole_key(state, &salt, |p| !fmt || p.ends_with(".rs") || p.ends_with("rustfmt.toml"))
        } else {
            generic_key(state, &salt, &profile.inputs)
        };
        vec![(unit, key)]
    }

    /// Run (or fetch from cache) a check for an agent's workspace state.
    pub async fn check(&self, project: &Arc<Project>, state: &WorkspaceState, profile: &str, agent: &str, priority: Priority, fresh: bool) -> Result<CheckResult> {
        self.check_seen(project, state, profile, agent, priority, fresh, &mut HashMap::new()).await
    }

    /// `check`, recording in `timeouts` the units that hit the time limit, so
    /// `check_accept`'s re-verification serves them instead of running them again.
    #[allow(clippy::too_many_arguments)]
    async fn check_seen(
        &self,
        project: &Arc<Project>,
        state: &WorkspaceState,
        profile: &str,
        agent: &str,
        priority: Priority,
        fresh: bool,
        timeouts: &mut HashMap<Hash, TimeoutSeen>,
    ) -> Result<CheckResult> {
        if profile == "mutation" && (project.kind == ProjectKind::Rust || project.profile("mutation").is_none()) {
            if project.kind != ProjectKind::Rust {
                return Ok(mutate::skipped_result(state, agent));
            }
            return mutate::profile_check(self, project, state, agent).await;
        }
        let mut r = self.check_inner(project, state, profile, agent, priority, fresh, &HashSet::new(), timeouts).await?;
        self.report_misses();
        let n = self.inner.cache.integrity_misses() as usize;
        r.cache_integrity_misses = n;
        if n > 0 {
            r.summary.push_str(&format!("; {n} cache integrity miss(es), re-ran those units"));
        }
        Ok(r)
    }

    /// Test support: store `r` under `key` (hex) as if some agent had run it.
    #[doc(hidden)]
    pub fn seed_cache(&self, key: &str, r: UnitResult) {
        if let Some(k) = parse_hex(key) {
            self.inner.cache.put(k, r);
        }
    }

    /// A check whose verdict decides acceptance (fanout/solve winner, Apply
    /// gate, ci). Units served from the cache that another agent produced are
    /// not trusted when they decide the verdict: a passing verdict re-runs
    /// every such unit, a failing one re-runs the foreign cached failures
    /// (a passing re-run evicts the bad entry). Units this agent's own run
    /// produced for the same content key, and non-decisive hits, stay cached.
    pub async fn check_accept(&self, project: &Arc<Project>, state: &WorkspaceState, profile: &str, agent: &str, priority: Priority) -> Result<CheckResult> {
        // Shared by the re-verification checks: a unit that already timed
        // out (and was retried, or not) is settled, not run again.
        let mut timeouts: HashMap<Hash, TimeoutSeen> = HashMap::new();
        let mut r = self.check_seen(project, state, profile, agent, priority, false, &mut timeouts).await?;
        let mut forced: HashSet<Hash> = HashSet::new();
        let mut evicted = 0usize;
        for _ in 0..4 {
            // A timeout is not a cached result: re-running it would only spend another time limit.
            let decisive: Vec<(String, bool)> =
                r.units.iter().filter(|u| u.ran_for != agent && !r.timed_out.contains(&u.unit)).filter(|u| if r.ok { true } else { !u.ok }).map(|u| (u.key.clone(), u.ok)).collect();
            let keys: Vec<(Hash, bool)> = decisive.iter().filter_map(|(k, ok)| parse_hex(k).map(|h| (h, *ok))).filter(|(h, _)| !forced.contains(h)).collect();
            if keys.is_empty() || profile == "mutation" {
                break;
            }
            let set: HashSet<Hash> = keys.iter().map(|k| k.0).collect();
            let bad_fail: HashSet<Hash> = keys.iter().filter(|k| !k.1).map(|k| k.0).collect();
            forced.extend(set.iter().copied());
            let r2 = self.check_inner(project, state, profile, agent, priority, false, &set, &mut timeouts).await?;
            for u in &r2.units {
                if u.ok {
                    if let Some(h) = parse_hex(&u.key) {
                        if bad_fail.contains(&h) {
                            evicted += 1;
                        }
                    }
                }
            }
            r = r2;
        }
        let n = forced.len();
        r.reverified = n;
        r.evicted = evicted;
        r.cache_integrity_misses = self.inner.cache.integrity_misses() as usize;
        if n > 0 || r.cache_integrity_misses > 0 {
            r.summary.push_str(&format!("; {n} unit(s) re-verified, {evicted} bad cached fail(s) evicted, {} cache integrity miss(es)", r.cache_integrity_misses));
        }
        if n > 0 {
            self.emit(EngineEvent::Reverified { agent: agent.to_string(), profile: profile.to_string(), units: n, evicted });
        }
        Ok(r)
    }

    #[allow(clippy::too_many_arguments)]
    async fn check_inner(
        &self,
        project: &Arc<Project>,
        state: &WorkspaceState,
        profile: &str,
        agent: &str,
        priority: Priority,
        fresh: bool,
        force: &HashSet<Hash>,
        timeouts: &mut HashMap<Hash, TimeoutSeen>,
    ) -> Result<CheckResult> {
        let t0 = Instant::now();
        self.inner.counters.requests.fetch_add(1, Ordering::Relaxed);
        self.ensure_ready(project).await?;
        let prof = project.profile(profile).cloned().ok_or_else(|| anyhow!("unknown check profile '{profile}'"))?;
        let mut attempts = 0;
        let mut last_note: Option<String> = None;
        // `timeouts`: units that hit the time limit during this check (and,
        // for check_accept, its first check). A timed-out unit is never
        // cached; it runs again at most once, and only when it was still
        // running tests (see `timeout_retry`).
        loop {
            attempts += 1;
            let plan = self.plan(project, state, &prof);
            let mut missing = Vec::new();
            let mut cached = 0usize;
            let mut remote_n = 0usize;
            let remote = self.inner.remote.read().clone();
            for (u, k) in &plan {
                if timeouts.get(k).is_some_and(|t| !t.retry()) {
                    // Settled: its result is the timeout.
                    continue;
                }
                if (fresh || force.contains(k)) && attempts == 1 {
                    missing.push((u.clone(), *k));
                } else if self.cache_get(agent, k).is_some() {
                    cached += 1;
                } else if let Some(r) = match &remote {
                    Some(rc) => rc.get(k).await,
                    None => None,
                } {
                    self.inner.cache.put(*k, r);
                    cached += 1;
                    remote_n += 1;
                } else {
                    missing.push((u.clone(), *k));
                }
            }
            self.inner.counters.remote_hits.fetch_add(remote_n as u64, Ordering::Relaxed);
            if missing.is_empty() {
                let units: Vec<UnitResult> = plan
                    .iter()
                    .filter_map(|(_, k)| (if force.contains(k) { self.inner.cache.get(k) } else { self.cache_get(agent, k) }).map(|r| (*r).clone()).or_else(|| timeouts.get(k).map(|t| t.result())))
                    .collect();
                let saved: u64 = units.iter().map(|u| u.duration_ms).sum();
                let outcome = if attempts == 1 && remote_n > 0 {
                    Outcome::RemoteHit
                } else if attempts == 1 {
                    Outcome::Hit
                } else {
                    Outcome::Coalesced
                };
                if outcome == Outcome::RemoteHit {
                    self.inner.counters.builds_saved.fetch_add(1, Ordering::Relaxed);
                }
                if matches!(outcome, Outcome::Hit | Outcome::RemoteHit) {
                    self.inner.counters.hits.fetch_add(1, Ordering::Relaxed);
                    self.inner.counters.saved_ms.fetch_add(saved, Ordering::Relaxed);
                    self.inner.counters.units_cached.fetch_add(units.len() as u64, Ordering::Relaxed);
                    self.emit(EngineEvent::CacheHit { agent: agent.to_string(), profile: profile.to_string(), units: units.len(), saved_ms: saved });
                }
                let mut r = compose(profile, agent, state, units, plan.len(), 0, outcome, t0, &self.sandbox_summary(project));
                report_timeouts(&mut r, &plan, timeouts, |k| self.inner.cache.get(k).is_some(), self.inner.cfg.job_timeout);
                return Ok(r);
            }
            // Split missing units into ones already running for someone else and ones we must run.
            let mut waits: Vec<watch::Receiver<Option<JobEnd>>> = Vec::new();
            let mut watched: Vec<Arc<Job>> = Vec::new();
            let mut to_run = Vec::new();
            let mut coalesced_jobs = Vec::new();
            {
                let s = self.inner.sched.lock();
                for (u, k) in &missing {
                    if let Some(j) = s.inflight_units.get(k) {
                        let mut sh = j.shared.lock();
                        sh.requesters.insert(agent.to_string());
                        if priority < sh.priority {
                            sh.priority = priority;
                            coalesced_jobs.push((sh.id, true));
                        } else {
                            coalesced_jobs.push((sh.id, false));
                        }
                        waits.push(j.done.subscribe());
                        watched.push(j.clone());
                    } else {
                        to_run.push((u.clone(), *k));
                    }
                }
            }
            let mut own: Option<watch::Receiver<Option<JobEnd>>> = None;
            if !to_run.is_empty() {
                let (oj, rx) = self.enqueue(project.clone(), state.clone(), profile, agent, priority, Payload::Check { units: to_run.clone() }, to_run.iter().map(|x| x.1).collect());
                own = Some(rx);
                watched.push(oj);
            }
            let mut promoted = false;
            coalesced_jobs.sort();
            coalesced_jobs.dedup();
            for (id, p) in &coalesced_jobs {
                self.emit(EngineEvent::Coalesced { agent: agent.to_string(), job: *id });
                if *p {
                    promoted = true;
                    self.emit(EngineEvent::Promoted { job: *id });
                }
            }
            if promoted {
                self.rebalance();
            }
            self.inner.wake.notify_one();
            let mut own_cancelled = false;
            if let Some(mut rx) = own {
                own_cancelled = wait_end(&mut rx).await == JobEnd::Cancelled;
            }
            for mut w in waits {
                wait_end(&mut w).await;
            }
            if own_cancelled {
                return Err(anyhow!("check cancelled: superseded by a newer edit"));
            }
            // Re-plan: everything should now be cached. If a job we waited on
            // was cancelled, the next loop iteration runs those units itself.
            let mut seen_jobs = HashSet::new();
            for j in &watched {
                let sh = j.shared.lock();
                if let Some(n) = sh.note.clone() {
                    last_note = Some(n);
                }
                // A job holding several of our units is watched once per unit.
                if seen_jobs.insert(sh.id) {
                    for t in &sh.timeouts {
                        timeouts.entry(t.key).and_modify(|s| s.saw(t)).or_insert_with(|| TimeoutSeen::first(t));
                    }
                }
            }
            let settled = |k: &Hash| self.inner.cache.get(k).is_some() || timeouts.get(k).is_some_and(|t| !t.retry());
            let all_there = plan.iter().all(|(_, k)| settled(k));
            if all_there || attempts >= 4 {
                let units: Vec<UnitResult> = plan
                    .iter()
                    .map(|(u, k)| {
                        (if force.contains(k) { self.inner.cache.get(k) } else { self.cache_get(agent, k) }).map(|r| (*r).clone()).or_else(|| timeouts.get(k).map(|t| t.result())).unwrap_or_else(
                            || UnitResult {
                                src: String::new(),
                                unit: u.id.clone(),
                                key: hex(k),
                                ok: false,
                                exit_code: -1,
                                counts: None,
                                failing: vec![],
                                flaky: vec![],
                                output: match &last_note {
                                    Some(n) => format!("engine: unit did not produce a result after {attempts} attempt(s); last failure:\n{n}"),
                                    None => "engine: unit did not produce a result (run was cancelled or crashed)".into(),
                                },
                                duration_ms: 0,
                                ran_at_ms: now_ms(),
                                ran_for: agent.to_string(),
                            },
                        )
                    })
                    .collect();
                let ran = to_run.len();
                let outcome = if ran == 0 {
                    self.inner.counters.coalesced.fetch_add(1, Ordering::Relaxed);
                    Outcome::Coalesced
                } else if cached > 0 || ran < plan.len() {
                    self.inner.counters.partial.fetch_add(1, Ordering::Relaxed);
                    Outcome::Partial
                } else {
                    self.inner.counters.ran.fetch_add(1, Ordering::Relaxed);
                    Outcome::Ran
                };
                self.inner.counters.units_cached.fetch_add(cached as u64, Ordering::Relaxed);
                let mut r = compose(profile, agent, state, units, plan.len(), ran, outcome, t0, &self.sandbox_summary(project));
                report_timeouts(&mut r, &plan, timeouts, |k| self.inner.cache.get(k).is_some(), self.inner.cfg.job_timeout);
                return Ok(r);
            }
        }
    }

    /// Start a speculative pre-check of an agent's newest state on idle
    /// cores, cancelling that agent's older speculative work.
    pub fn speculate(&self, project: &Arc<Project>, state: &WorkspaceState, agent: &str) {
        let keep = state.id();
        self.cancel_stale(agent, keep);
        let e = self.clone();
        let p = project.clone();
        let s = state.clone();
        let a = agent.to_string();
        let prof = project.default_profile().to_string();
        tokio::spawn(async move {
            let _ = e.check(&p, &s, &prof, &a, Priority::Speculative, false).await;
        });
    }

    /// Cancel speculative jobs for `agent` whose state is not `keep`, unless
    /// another agent or a blocking request depends on them.
    pub fn cancel_stale(&self, agent: &str, keep: Hash) {
        let mut victims = Vec::new();
        {
            let mut s = self.inner.sched.lock();
            let mut drop_queued = Vec::new();
            for (i, j) in s.queue.iter().enumerate() {
                let sh = j.shared.lock();
                if sh.agent == agent && sh.priority == Priority::Speculative && sh.state_id != keep && sh.requesters.len() <= 1 {
                    drop_queued.push(i);
                }
            }
            for i in drop_queued.into_iter().rev() {
                let j = s.queue.remove(i);
                let keys = j.shared.lock().unit_keys.clone();
                for k in keys {
                    s.inflight_units.remove(&k);
                }
                victims.push((j, false));
            }
            for j in s.running.iter() {
                let sh = j.shared.lock();
                if sh.agent == agent && sh.priority == Priority::Speculative && sh.state_id != keep && sh.requesters.len() <= 1 {
                    sh.cancel.cancel();
                    if let Some(o) = &sh.job_obj {
                        o.terminate();
                    }
                    victims.push((j.clone(), true));
                }
            }
        }
        for (j, running) in victims {
            self.inner.counters.jobs_cancelled.fetch_add(1, Ordering::Relaxed);
            if !running {
                let id = j.shared.lock().id;
                let _ = j.done.send(Some(JobEnd::Cancelled));
                self.emit(EngineEvent::JobFinished { job: id, ok: false, ms: 0, cpu_ms: 0, units: 0, cancelled: true });
            }
        }
    }

    /// One line on the OS sandbox `project`'s jobs run in, for check results.
    pub fn sandbox_summary(&self, project: &Project) -> String {
        sandbox::summary(project.sandbox, self.inner.cfg.offline)
    }

    /// The OS sandbox for a job of `project` in `slot`. `offline`: network
    /// only to loopback. `cargo_home`: the job may write the cargo home
    /// (it downloads crates).
    async fn job_sandbox(&self, project: &Project, slot: &Slot, offline: bool, cargo_home: bool) -> Option<Arc<sandbox::Policy>> {
        let level = project.sandbox;
        if level == sandbox::Level::Off {
            return None;
        }
        let mut write = vec![slot.target.clone()];
        if cargo_home {
            write.extend(sandbox::cargo_home_dir());
        }
        let scratch = slot.root.join("scratch");
        let dirs = sandbox::JobDirs {
            work: slot.src.clone(),
            write,
            scratch: Some(scratch.clone()),
            read: vec![project.base.root.clone()],
            home: self.inner.cfg.sandbox_home.clone(),
            record: Some(self.inner.cfg.data_dir.join(sandbox::LABEL_RECORD)),
            label_user_secrets: self.inner.cfg.data_dir == default_data_dir(),
        };
        tokio::task::spawn_blocking(move || {
            if cfg!(windows) {
                // Windows jobs' temp dir: start each job with it empty.
                let _ = std::fs::remove_dir_all(scratch.join("tmp"));
            }
            let p = sandbox::Policy::new(level, &dirs, offline)?;
            if let Err(e) = p.prepare() {
                tracing::warn!("sandbox: {e:#}");
            }
            Some(Arc::new(p))
        })
        .await
        .ok()
        .flatten()
    }

    /// Run an arbitrary command in a slot synced to the agent's state. Not
    /// cached. Files the command changes are returned so the caller can fold
    /// them back into the agent's overlay.
    /// `network`: let this command reach the network (installs, downloads).
    /// Otherwise it runs with the offline environment when the engine is offline.
    pub async fn run_command(&self, project: &Arc<Project>, state: &WorkspaceState, agent: &str, argv: Vec<String>, timeout: Duration, network: bool) -> Result<CommandOutput> {
        self.run_command_with(project, state, agent, argv, vec![], false, timeout, network).await
    }

    /// Like [`Engine::run_command`], with extra environment variables, and
    /// with the repository's installed dependency folders (node_modules,
    /// .venv) linked into the slot the way a check links them (`link_deps`).
    /// Used by the proof gate to run examiner tests in the build slot.
    #[allow(clippy::too_many_arguments)]
    pub async fn run_command_with(
        &self,
        project: &Arc<Project>,
        state: &WorkspaceState,
        agent: &str,
        argv: Vec<String>,
        env: Vec<(String, String)>,
        link_deps: bool,
        timeout: Duration,
        network: bool,
    ) -> Result<CommandOutput> {
        self.inner.counters.commands.fetch_add(1, Ordering::Relaxed);
        self.ensure_ready(project).await?;
        let (tx, rx) = tokio::sync::oneshot::channel();
        let payload = Payload::Command { argv: argv.clone(), env, link_deps, timeout, network, reply: Mutex::new(Some(tx)) };
        let label = format!("run: {}", argv.join(" ").chars().take(40).collect::<String>());
        self.enqueue(project.clone(), state.clone(), &label, agent, Priority::Blocking, payload, vec![]);
        self.inner.wake.notify_one();
        rx.await.map_err(|_| anyhow!("command job dropped"))?
    }

    #[allow(clippy::too_many_arguments)]
    fn enqueue(
        &self,
        project: Arc<Project>,
        state: WorkspaceState,
        profile: &str,
        agent: &str,
        priority: Priority,
        payload: Payload,
        unit_keys: Vec<Hash>,
    ) -> (Arc<Job>, watch::Receiver<Option<JobEnd>>) {
        let (done, rx) = watch::channel(None);
        let units: Vec<String> = match &payload {
            Payload::Check { units } => units.iter().map(|u| u.0.id.clone()).collect(),
            _ => vec![],
        };
        let job;
        {
            let mut s = self.inner.sched.lock();
            s.next_id += 1;
            let id = s.next_id;
            let shared = JobShared {
                id,
                agent: agent.to_string(),
                profile: profile.to_string(),
                priority,
                requesters: [agent.to_string()].into_iter().collect(),
                state_id: state.id(),
                cancel: Token::default(),
                job_obj: None,
                unit_keys: unit_keys.clone(),
                enq: Instant::now(),
                started: None,
                note: None,
                timeouts: Vec::new(),
            };
            job = Arc::new(Job { shared: Arc::new(Mutex::new(shared)), done, project, state, payload });
            for k in unit_keys {
                s.inflight_units.insert(k, job.clone());
            }
            s.queue.push(job.clone());
            self.emit(EngineEvent::JobQueued { job: id, agent: agent.to_string(), profile: profile.to_string(), priority, units });
        }
        self.inner.wake.notify_one();
        (job, rx)
    }

    async fn dispatch_loop(self) {
        loop {
            self.dispatch_once();
            tokio::select! {
                _ = self.inner.wake.notified() => {}
                _ = tokio::time::sleep(Duration::from_millis(250)) => {}
            }
        }
    }

    fn dispatch_once(&self) {
        loop {
            let picked = {
                let mut s = self.inner.sched.lock();
                if s.running.len() >= self.inner.cfg.max_running || s.queue.is_empty() || (!s.running.is_empty() && memory_tight()) {
                    None
                } else {
                    // Blocking before speculative, then oldest first.
                    let mut order: Vec<usize> = (0..s.queue.len()).collect();
                    order.sort_by_key(|&i| {
                        let sh = s.queue[i].shared.lock();
                        (sh.priority, sh.enq)
                    });
                    let mut chosen = None;
                    for i in order {
                        let j = &s.queue[i];
                        // Warm-up must finish before checks can use the project's slots.
                        let is_warm = matches!(j.payload, Payload::Warmup);
                        if !is_warm && !j.project.warmed.load(Ordering::SeqCst) {
                            continue;
                        }
                        if j.project.free_capacity() == 0 {
                            continue;
                        }
                        // Admission by measured memory: only start a job if the
                        // largest peak seen for this project still fits.
                        // Jobs that just started have not allocated yet, so free
                        // memory alone over-admits when several start at once:
                        // reserve what each running job is still expected to take.
                        if !s.running.is_empty() {
                            let need = j.project.peak_mem.load(Ordering::Relaxed);
                            if need > 0 {
                                if let Some((avail, _)) = cpu::memory() {
                                    let reserved: u64 = s
                                        .running
                                        .iter()
                                        .map(|r| {
                                            let expect = r.project.peak_mem.load(Ordering::Relaxed);
                                            let used = r.shared.lock().job_obj.as_ref().map(|o| o.peak_memory()).unwrap_or(0);
                                            expect.saturating_sub(used)
                                        })
                                        .sum();
                                    if avail.saturating_sub(reserved) < need + need / 5 + (1 << 30) {
                                        continue;
                                    }
                                }
                            }
                        }
                        // Keep one slot per project free of speculative work so a
                        // blocked agent never queues behind pre-checks.
                        let spec = j.shared.lock().priority == Priority::Speculative;
                        if spec {
                            let max = j.project.pool.lock().max;
                            let spec_running = s.running.iter().filter(|r| Arc::ptr_eq(&r.project.pool, &j.project.pool) && r.shared.lock().priority == Priority::Speculative).count();
                            if max > 1 && spec_running >= max - 1 {
                                continue;
                            }
                        }
                        chosen = Some(i);
                        break;
                    }
                    chosen.map(|i| {
                        let j = s.queue.remove(i);
                        s.running.push(j.clone());
                        j
                    })
                }
            };
            let Some(job) = picked else { break };
            let ticket = {
                let agent = job.shared.lock().agent.clone();
                let mut pool = job.project.pool.lock();
                let pos = pool.idle.iter().position(|s| s.last_agent.as_deref() == Some(agent.as_str())).or_else(|| if pool.idle.is_empty() { None } else { Some(pool.idle.len() - 1) });
                if let Some(i) = pos {
                    SlotTicket::Ready(pool.idle.remove(i))
                } else {
                    let id = (0..).find(|n| !pool.ids.contains(n)).unwrap_or(0);
                    pool.ids.insert(id);
                    SlotTicket::New(id)
                }
            };
            job.shared.lock().started = Some(Instant::now());
            self.rebalance();
            let e = self.clone();
            tokio::spawn(async move { e.run_job(job, ticket).await });
        }
    }

    /// Recompute and apply the core-lane allocation for all running jobs.
    fn rebalance(&self) {
        let s = self.inner.sched.lock();
        let mut jobs: Vec<(u64, Priority, Instant)> = s
            .running
            .iter()
            .map(|j| {
                let sh = j.shared.lock();
                (sh.id, sh.priority, sh.started.unwrap_or(sh.enq))
            })
            .collect();
        jobs.sort_by_key(|j| j.2);
        let alloc = lanes::allocate(&self.inner.topo, &jobs.iter().map(|j| (j.0, j.1)).collect::<Vec<_>>());
        if self.inner.cfg.pin_lanes {
            for j in s.running.iter() {
                let sh = j.shared.lock();
                if let (Some(o), Some(l)) = (&sh.job_obj, alloc.get(&sh.id)) {
                    let _ = o.set_affinity(mask_of(l));
                }
            }
        }
        let mut map: Vec<(u64, Vec<usize>)> = alloc.iter().map(|(k, v)| (*k, v.clone())).collect();
        map.sort();
        *self.inner.lanes_now.lock() = alloc;
        drop(s);
        self.emit(EngineEvent::Lanes { map });
    }

    fn lanes_for(&self, id: u64) -> Vec<usize> {
        self.inner.lanes_now.lock().get(&id).cloned().unwrap_or_default()
    }

    async fn run_job(&self, job: Arc<Job>, ticket: SlotTicket) {
        let t0 = Instant::now();
        let id = job.shared.lock().id;
        let slot_id = match &ticket {
            SlotTicket::Ready(s) => s.id,
            SlotTicket::New(n) => *n,
        };
        let lanes = self.lanes_for(id);
        let mask = if self.inner.cfg.pin_lanes { mask_of(&lanes) } else { 0 };
        let obj = match JobObject::new(mask, self.inner.cfg.below_normal) {
            Ok(o) => Arc::new(o),
            Err(e) => {
                tracing::error!("job object: {e}");
                Arc::new(JobObject::new(0, false).expect("job object"))
            }
        };
        job.shared.lock().job_obj = Some(obj.clone());
        // Apply the current allocation now that the job object exists.
        self.rebalance();
        let project = job.project.clone();
        let slot_res = self.materialize(&project, ticket, &job.state).await;
        let mut ok = false;
        let mut units_done = 0usize;
        let mut slot_back = None;
        match slot_res {
            Err(e) => {
                self.fail_units(&job, &format!("engine: could not prepare build slot: {e:#}"));
            }
            Ok(mut slot) => {
                self.emit(EngineEvent::JobStarted { job: id, slot: slot.id, lanes: self.lanes_for(id) });
                let st = job.state.clone();
                let synced = tokio::task::spawn_blocking(move || {
                    let r = slot.sync(&st);
                    (slot, r)
                })
                .await;
                match synced {
                    Ok((s, Ok(_))) => {
                        let mut s = s;
                        #[cfg(feature = "arena")]
                        let slot_fault = self.faults().and_then(|h| {
                            let phase = match &job.payload {
                                Payload::Warmup => faults::Phase::Warmup,
                                Payload::Command { .. } => faults::Phase::Command,
                                Payload::Check { .. } => faults::Phase::Build,
                            };
                            let agent = job.shared.lock().agent.clone();
                            h.on_slot(&faults::Site::new(&agent, phase, "slot"), &s.src, &s.target)
                        });
                        #[cfg(not(feature = "arena"))]
                        let slot_fault: Option<String> = None;
                        let r = match slot_fault {
                            Some(e) => {
                                self.fail_units(&job, &format!("engine: could not prepare build slot: {e}"));
                                (false, 0)
                            }
                            None => self.execute(&job, &mut s, &obj).await,
                        };
                        ok = r.0;
                        units_done = r.1;
                        s.last_agent = Some(job.shared.lock().agent.clone());
                        s.builds += 1;
                        let memo_slot = tokio::task::spawn_blocking(move || {
                            s.refresh(&HashMemo::default());
                            s
                        })
                        .await;
                        slot_back = memo_slot.ok();
                    }
                    Ok((s, Err(e))) => {
                        self.fail_units(&job, &format!("engine: sync failed: {e:#}"));
                        // A sync that stopped part way left files the slot's
                        // record does not describe: re-read the disk first.
                        let mut s = s;
                        slot_back = tokio::task::spawn_blocking(move || {
                            s.refresh(&HashMemo::default());
                            s
                        })
                        .await
                        .ok();
                    }
                    Err(e) => self.fail_units(&job, &format!("engine: sync panicked: {e}")),
                }
            }
        }
        let cancelled = job.shared.lock().cancel.is_cancelled();
        let cpu = obj.cpu_time().as_millis() as u64;
        if !cancelled && !matches!(job.payload, Payload::Warmup) {
            project.peak_mem.fetch_max(obj.peak_memory(), Ordering::Relaxed);
        }
        self.inner.counters.cpu_ms.fetch_add(cpu, Ordering::Relaxed);
        {
            let mut pool = project.pool.lock();
            match slot_back {
                Some(s) => pool.idle.push(s),
                // Free only this slot's id; whoever takes it next re-reads
                // the folder (Slot::create) before using it.
                None => {
                    pool.ids.remove(&slot_id);
                }
            }
        }
        {
            let mut s = self.inner.sched.lock();
            s.running.retain(|j| !Arc::ptr_eq(j, &job));
            let keys = job.shared.lock().unit_keys.clone();
            for k in keys {
                if s.inflight_units.get(&k).map(|j| Arc::ptr_eq(j, &job)).unwrap_or(false) {
                    s.inflight_units.remove(&k);
                }
            }
        }
        self.inner.lanes_now.lock().remove(&id);
        let _ = job.done.send(Some(if cancelled { JobEnd::Cancelled } else { JobEnd::Done }));
        self.emit(EngineEvent::JobFinished { job: id, ok, ms: t0.elapsed().as_millis() as u64, cpu_ms: cpu, units: units_done, cancelled });
        self.rebalance();
        self.inner.wake.notify_one();
    }

    /// Record a use of the project's folder: its lock file's time is what
    /// the GC orders folders by.
    fn touch_project(&self, project: &Project) {
        if let Some(name) = project.dir.file_name().and_then(|n| n.to_str()) {
            if let Some(Some(f)) = self.inner.project_locks.lock().get(name) {
                let _ = f.set_modified(SystemTime::now());
            }
        }
    }

    fn fail_units(&self, job: &Job, msg: &str) {
        job.shared.lock().note = Some(msg.to_string());
        if let Payload::Command { reply, .. } = &job.payload {
            if let Some(tx) = reply.lock().take() {
                let _ = tx.send(Err(anyhow!(msg.to_string())));
            }
        }
        tracing::warn!("{msg}");
    }

    /// A slot for the job: an idle one, or a new one filled with the job's
    /// own state (never the project's base, which the job may not use and
    /// which may no longer be readable once the repo changed on disk).
    async fn materialize(&self, project: &Arc<Project>, ticket: SlotTicket, state: &WorkspaceState) -> Result<Slot> {
        self.touch_project(project);
        match ticket {
            SlotTicket::Ready(s) => Ok(s),
            SlotTicket::New(n) => {
                let root = project.dir.join("slots").join(n.to_string());
                let state = state.clone();
                let template = project.pool.lock().template.clone();
                tokio::task::spawn_blocking(move || -> Result<Slot> {
                    let slot = Slot::create(n, root.clone(), &state)?;
                    if let Some((t, rule)) = template {
                        if t != slot.target {
                            let (l, c) = slots::clone_warm_target(&t, &slot.target, &rule)?;
                            tracing::info!("slot {n}: linked {l} warm artifacts, copied {c}");
                        }
                    }
                    Ok(slot)
                })
                .await
                .map_err(|e| anyhow!("slot task: {e}"))?
            }
        }
    }

    fn job_env(&self, slot: &Slot, offline: bool, test_threads: usize) -> Vec<(String, String)> {
        // Compile with as many processes as this job has lanes. Giving every
        // job the whole machine meant six concurrent slot builds started ~144
        // rustc processes between them and ran the box out of memory.
        // Headroom of 2x the lanes (lanes grow as other jobs finish) and never
        // less than an even share of the machine per slot.
        let lanes = self.inner.topo.len().max(2);
        let share = lanes / self.inner.cfg.slots_per_project.max(1);
        let n = if test_threads == 0 { lanes } else { (test_threads * 2).max(share).clamp(2, lanes) };
        let n = self.inner.cfg.max_build_jobs.map(|m| n.min(m.max(1))).unwrap_or(n).to_string();
        let mut env = vec![
            ("CARGO_TARGET_DIR".to_string(), slot.target.to_string_lossy().to_string()),
            ("CARGO_TERM_COLOR".to_string(), "never".to_string()),
            ("CARGO_BUILD_JOBS".to_string(), n),
            // Test threads follow the lanes this job was given, so parallel
            // doctest compiles do not multiply across concurrent jobs.
            ("RUST_TEST_THREADS".to_string(), test_threads.max(2).to_string()),
            ("RUST_BACKTRACE".to_string(), "0".to_string()),
            ("THRONG_SLOT".to_string(), slot.id.to_string()),
        ];
        if offline {
            env.extend(offline_env());
        }
        env
    }

    /// Returns (all ok, units finished).
    async fn execute(&self, job: &Job, slot: &mut Slot, obj: &Arc<JobObject>) -> (bool, usize) {
        let cancel = job.shared.lock().cancel.clone();
        let agent = job.shared.lock().agent.clone();
        let id = job.shared.lock().id;
        let timeout = self.inner.cfg.job_timeout;
        let threads = self.lanes_for(id).len();
        match &job.payload {
            Payload::Warmup => {
                self.emit(EngineEvent::JobPhase { job: id, phase: "warm-up build".into() });
                let env = self.job_env(slot, false, threads);
                if job.project.sandbox != sandbox::Level::Off {
                    // Downloads first, into the cargo home and running no
                    // project code. The build below may still reach the
                    // network (build scripts that download), but its build
                    // scripts cannot write the cargo home.
                    obj.set_sandbox(self.job_sandbox(&job.project, slot, false, true).await);
                    let fetch = vec!["fetch".to_string()];
                    let (f, _) = self.run_capturing_json(faults::Site::new("engine", faults::Phase::Warmup, "fetch"), obj, "cargo", &fetch, &slot.src, &env, timeout, &cancel).await;
                    if f.exit_code != 0 {
                        tracing::info!("warm-up fetch for {} failed (exit {}); building with what is cached", job.project.name, f.exit_code);
                    }
                    obj.set_sandbox(self.job_sandbox(&job.project, slot, false, false).await);
                }
                let args: Vec<String> = ["test", "--no-run", "--message-format=json-render-diagnostics"].iter().map(|s| s.to_string()).collect();
                let (cap, lines) = self.run_capturing_json(faults::Site::new("engine", faults::Phase::Warmup, "warmup"), obj, "cargo", &args, &slot.src, &env, timeout, &cancel).await;
                let _ = std::fs::write(job.project.dir.join("warmup.log"), &cap.output);
                if cap.exit_code != 0 {
                    // No template: a failed build may have left half-written
                    // dependency artifacts, and new slots must not share them.
                    job.project.warmed.store(true, Ordering::SeqCst);
                    return (false, 0);
                }
                let arts = rust::parse_artifacts(&lines);
                let share = rust::share_rule(&arts, &job.state);
                job.project.pool.lock().template = Some((slot.target.clone(), share));
                let model = RustModel::from_build(&arts, &slot.src, &job.state);
                let _ = std::fs::write(job.project.dir.join("model.json"), serde_json::to_string_pretty(&model).unwrap_or_default());
                *job.project.model.lock() = Some(Arc::new(model));
                job.project.warmed.store(true, Ordering::SeqCst);
                (true, 0)
            }
            Payload::Command { argv, env: extra, link_deps, timeout, network, reply } => {
                self.emit(EngineEvent::JobPhase { job: id, phase: "command".into() });
                let offline = self.inner.cfg.offline && !*network;
                let mut env = self.job_env(slot, offline, threads);
                env.push(slot_python_path(&slot.src));
                // An agent's `run` writes into the workspace overlay: without this,
                // Python's bytecode caches (__pycache__/*.pyc) become part of the
                // change and reach the user's tree. A command can still override it.
                env.push(("PYTHONDONTWRITEBYTECODE".to_string(), "1".to_string()));
                env.extend(extra.iter().cloned());
                if *link_deps {
                    link_dependency_dirs(&job.project.base.root, &slot.src);
                }
                obj.set_sandbox(self.job_sandbox(&job.project, slot, offline, !offline).await);
                let (prog, args) = shell_argv(argv);
                let t = Instant::now();
                let r = self
                    .spawn_job(faults::Site::new(&agent, faults::Phase::Command, "command"), obj, Spawn { program: &prog, args: &args, cwd: &slot.src, env: &env, timeout: *timeout }, &cancel)
                    .await;
                // Pick up files the command changed.
                slot.refresh(&self.inner.memo);
                let diff = slot.diff_against(&job.state);
                let changed: Vec<(String, Option<Vec<u8>>)> = diff
                    .into_iter()
                    .map(|(p, h)| {
                        let data = h.and_then(|_| std::fs::read(slot.src.join(&p)).ok());
                        (p, data)
                    })
                    .collect();
                let low = obj.sandbox().is_some_and(|p| p.low_integrity());
                let out = r.map(|c| CommandOutput {
                    exit_code: c.exit_code,
                    output: match (c.timed_out, exit_status_note(c.exit_code)) {
                        (true, _) => format!("{}\n{}", c.output, timeout_note(*timeout, low)),
                        (false, Some(why)) => format!("{}\n{why}", c.output),
                        (false, None) => c.output,
                    },
                    duration_ms: t.elapsed().as_millis() as u64,
                    timed_out: c.timed_out,
                    changed_paths: changed.iter().map(|c| c.0.clone()).collect(),
                    changed,
                });
                let ok = out.as_ref().map(|o| o.exit_code == 0).unwrap_or(false);
                if let Some(tx) = reply.lock().take() {
                    let _ = tx.send(out);
                }
                (ok, 1)
            }
            Payload::Check { units } => {
                let profile = job.project.profile(&job.shared.lock().profile).cloned();
                let Some(profile) = profile else { return (false, 0) };
                let mut env = self.job_env(slot, self.inner.cfg.offline, threads);
                if !job.project.is_configured(&profile.name) {
                    env.push(slot_python_path(&slot.src));
                }
                obj.set_sandbox(self.job_sandbox(&job.project, slot, self.inner.cfg.offline, false).await);
                if profile.rust_test && job.project.model().is_some() {
                    self.execute_rust_test(job, slot, obj, units, &env, &cancel, &agent, id).await
                } else {
                    self.emit(EngineEvent::JobPhase { job: id, phase: profile.name.clone() });
                    let t = Instant::now();
                    let (prog, args) = if profile.program == "cargo" {
                        let mut a = profile.args.clone();
                        if profile.rust_test {
                            a.push("--no-fail-fast".into());
                        }
                        ("cargo".to_string(), a)
                    } else {
                        shell_argv(&[profile.program.clone()].into_iter().chain(profile.args.clone()).collect::<Vec<_>>())
                    };
                    // Installed dependencies are never copied into a slot
                    // (tree::is_build_output); link the repository's own.
                    let linked = link_dependency_dirs(&job.project.base.root, &slot.src);
                    let r =
                        self.spawn_job(faults::Site::new(&agent, faults::Phase::Test, &profile.name), obj, Spawn { program: &prog, args: &args, cwd: &slot.src, env: &env, timeout }, &cancel).await;
                    if cancel.is_cancelled() {
                        return (false, 0);
                    }
                    let low = obj.sandbox().is_some_and(|p| p.low_integrity());
                    // Some(tests were running) when the run hit the time limit.
                    let mut timed_out: Option<bool> = None;
                    let (code, out) = match r {
                        Ok(c) if !c.timed_out && c.exit_code != 0 && c.output.trim().is_empty() => {
                            let why = exit_status_note(c.exit_code).map(|n| format!("\n{n}")).unwrap_or_default();
                            (c.exit_code, format!("[throng] `{}` exited {} and printed nothing.{}{why}", profile.program, c.exit_code, linked.hint()))
                        }
                        Ok(c) if !c.timed_out => {
                            let why = exit_status_note(c.exit_code).map(|n| format!("\n{n}")).unwrap_or_default();
                            (c.exit_code, format!("{}{why}", c.output))
                        }
                        Ok(c) => {
                            timed_out = Some(ran_tests(&c.output));
                            (-2, format!("{}\n{}", c.output, timeout_note(timeout, low)))
                        }
                        Err(e) => (-1, format!("{e:#}")),
                    };
                    let (u, k) = &units[0];
                    let res = UnitResult {
                        src: String::new(),
                        unit: u.id.clone(),
                        key: hex(k),
                        ok: code == 0,
                        exit_code: code,
                        counts: rust::parse_test_counts(&out).or_else(|| detect::parse_counts(&out)),
                        failing: rust::failing_tests(&out),
                        flaky: vec![],
                        output: out,
                        duration_ms: t.elapsed().as_millis() as u64,
                        ran_at_ms: now_ms(),
                        ran_for: agent.clone(),
                    };
                    let ok = res.ok;
                    match timed_out {
                        None => self.store(*k, res).await,
                        Some(ran_tests) => job.shared.lock().timeouts.push(TimedOut { key: *k, ran_tests, result: res }),
                    }
                    self.inner.counters.units_run.fetch_add(1, Ordering::Relaxed);
                    (ok, 1)
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_rust_test(&self, _job: &Job, slot: &mut Slot, obj: &Arc<JobObject>, units: &[(UnitSpec, Hash)], env: &[(String, String)], cancel: &Token, agent: &str, id: u64) -> (bool, usize) {
        let timeout = self.inner.cfg.job_timeout;
        let low = obj.sandbox().is_some_and(|p| p.low_integrity());
        let build_units: Vec<&(UnitSpec, Hash)> = units.iter().filter(|u| u.0.kind != UnitKind::Doc).collect();
        let doc_unit: Option<&(UnitSpec, Hash)> = units.iter().find(|u| u.0.kind == UnitKind::Doc);
        let mut exes: HashMap<String, String> = HashMap::new();
        // Each unit's source file as this build resolved it (the proof gate checks it).
        let mut srcs: HashMap<String, String> = HashMap::new();
        let t_build = Instant::now();
        if !build_units.is_empty() {
            self.emit(EngineEvent::JobPhase { job: id, phase: format!("build {} unit(s)", build_units.len()) });
            let mut args: Vec<String> = ["test", "--no-run", "--message-format=json-render-diagnostics"].iter().map(|s| s.to_string()).collect();
            for (u, _) in &build_units {
                match u.kind {
                    // One `--lib` covers every workspace member's library tests;
                    // cargo rejects the flag twice (several packages, several lib units).
                    UnitKind::Lib => {
                        if !args.iter().any(|a| a == "--lib") {
                            args.push("--lib".into());
                        }
                    }
                    UnitKind::Bin => {
                        args.push("--bin".into());
                        args.push(u.name.clone());
                    }
                    UnitKind::Test => {
                        args.push("--test".into());
                        args.push(u.name.clone());
                    }
                    UnitKind::Doc => {}
                }
            }
            let (mut cap, mut lines) = self.run_capturing_json(faults::Site::new(agent, faults::Phase::Build, "build"), obj, "cargo", &args, &slot.src, env, timeout, cancel).await;
            if cancel.is_cancelled() {
                return (false, 0);
            }
            // Linker crashes, locked files and out-of-memory kills are the
            // machine's fault, not the code's: wait for memory, retry once.
            // A build that hit the time limit is not run again.
            if cap.exit_code != 0 && !cap.timed_out && !is_code_error(&cap.output) {
                self.emit(EngineEvent::JobPhase { job: id, phase: "retrying after a non-code build failure".into() });
                for _ in 0..60 {
                    if !memory_tight() {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(500)).await;
                }
                let again = self.run_capturing_json(faults::Site::new(agent, faults::Phase::Build, "build"), obj, "cargo", &args, &slot.src, env, timeout, cancel).await;
                cap = again.0;
                lines = again.1;
                if cancel.is_cancelled() {
                    return (false, 0);
                }
            }
            if cap.exit_code != 0 {
                // A compile error fails every unit that needed the build.
                let deterministic = is_code_error(&cap.output);
                if !deterministic {
                    _job.shared.lock().note = Some(format!(
                        "[build failed, exit {}, not a code error]
{}",
                        cap.exit_code, cap.output
                    ));
                }
                for (u, k) in &build_units {
                    let r = UnitResult {
                        src: String::new(),
                        unit: u.id.clone(),
                        key: hex(k),
                        ok: false,
                        exit_code: cap.exit_code,
                        counts: None,
                        failing: vec![],
                        flaky: vec![],
                        output: format!("[build failed]\n{}", cap.output),
                        duration_ms: t_build.elapsed().as_millis() as u64,
                        ran_at_ms: now_ms(),
                        ran_for: agent.to_string(),
                    };
                    if cap.timed_out {
                        let mut r = r;
                        r.exit_code = -2;
                        r.output = format!("{}\n{}", r.output, timeout_note(timeout, low));
                        _job.shared.lock().timeouts.push(TimedOut { key: *k, ran_tests: false, result: r });
                    } else if deterministic {
                        self.store(*k, r).await;
                    }
                }
                // Doc tests would fail the same way; record them too.
                if let Some((u, k)) = doc_unit {
                    if cap.timed_out {
                        let r = UnitResult {
                            src: String::new(),
                            unit: u.id.clone(),
                            key: hex(k),
                            ok: false,
                            exit_code: -2,
                            counts: None,
                            failing: vec![],
                            flaky: vec![],
                            output: format!("[build failed]\n{}\n{}", cap.output, timeout_note(timeout, low)),
                            duration_ms: 0,
                            ran_at_ms: now_ms(),
                            ran_for: agent.to_string(),
                        };
                        _job.shared.lock().timeouts.push(TimedOut { key: *k, ran_tests: false, result: r });
                    } else if deterministic {
                        self.store(
                            *k,
                            UnitResult {
                                src: String::new(),
                                unit: u.id.clone(),
                                key: hex(k),
                                ok: false,
                                exit_code: cap.exit_code,
                                counts: None,
                                failing: vec![],
                                flaky: vec![],
                                output: format!("[build failed]\n{}", cap.output),
                                duration_ms: 0,
                                ran_at_ms: now_ms(),
                                ran_for: agent.to_string(),
                            },
                        )
                        .await;
                    }
                }
                self.inner.counters.units_run.fetch_add(units.len() as u64, Ordering::Relaxed);
                return (false, units.len());
            }
            let all_arts = rust::parse_artifacts(&lines);
            // Ids must match the model's: a partial build may compile only one
            // of the workspace's packages.
            let multi = _job.project.model().map(|m| m.multi).unwrap_or_else(|| rust::is_multi_package(&all_arts));
            for a in all_arts {
                if let (Some((uid, _, _)), Some(exe)) = (rust::unit_id_for(&a, multi), a.executable.clone()) {
                    if let Some(t) = &a.target {
                        srcs.insert(uid.clone(), rust::rel_of(&t.src_path, &slot.src));
                    }
                    exes.insert(uid, exe);
                }
            }
        }
        let build_ms = t_build.elapsed().as_millis() as u64;
        self.emit(EngineEvent::JobPhase { job: id, phase: format!("run {} unit(s)", units.len()) });
        // Run every unit concurrently inside the job object.
        let mut futs = Vec::new();
        for (u, k) in units.iter() {
            let (prog, args): (String, Vec<String>) = if u.kind == UnitKind::Doc {
                ("cargo".into(), vec!["test".into(), "--doc".into()])
            } else if let Some(exe) = exes.get(&u.id) {
                (exe.clone(), vec![])
            } else {
                let r = UnitResult {
                    src: String::new(),
                    unit: u.id.clone(),
                    key: hex(k),
                    ok: false,
                    exit_code: -1,
                    counts: None,
                    failing: vec![],
                    flaky: vec![],
                    output: "engine: cargo did not report an executable for this unit".into(),
                    duration_ms: 0,
                    ran_at_ms: now_ms(),
                    ran_for: agent.to_string(),
                };
                self.inner.cache.put(*k, r);
                continue;
            };
            let obj = obj.clone();
            let cwd = slot.src.clone();
            let mut env = env.to_vec();
            env.push(("CARGO_MANIFEST_DIR".into(), slot.src.to_string_lossy().to_string()));
            let cancel = cancel.clone();
            let u = u.clone();
            let k = *k;
            let agent = agent.to_string();
            let me = self.clone();
            futs.push(async move {
                let t = Instant::now();
                let r = me.spawn_job(faults::Site::new(&agent, faults::Phase::Test, &u.id), &obj, Spawn { program: &prog, args: &args, cwd: &cwd, env: &env, timeout }, &cancel).await;
                (u, k, r, t.elapsed(), agent, prog, cwd, env)
            });
        }
        let results = futures_join_all(futs).await;
        if cancel.is_cancelled() {
            return (false, 0);
        }
        let mut all_ok = true;
        let n = results.len();
        for (u, k, r, dur, agent, prog, cwd, env) in results {
            // A unit whose binary could not even be started (still locked after
            // the spawn retries) says nothing about the code: never cache it, so
            // the check loop runs it again instead of serving the failure.
            let spawn_failed = r.is_err();
            let (mut code, mut out, timed_out) = match r {
                Ok(c) => (c.exit_code, c.output, c.timed_out),
                Err(e) => (-1, format!("{e:#}"), false),
            };
            // Tests were running when the unit hit the time limit (decides one retry).
            let mut ran_before_limit = false;
            if timed_out {
                ran_before_limit = ran_tests(&out);
                code = -2;
                out = format!("{out}\n{}", timeout_note(timeout, low));
            }
            let mut counts = rust::parse_test_counts(&out);
            let mut failing = rust::failing_tests(&out);
            let mut flaky = Vec::new();
            // Flake guard: re-run just the failing tests once, single-threaded.
            // A failure is only recorded if it reproduces.
            if code != 0 && !timed_out && u.kind != UnitKind::Doc && !failing.is_empty() && failing.len() <= 20 && !cancel.is_cancelled() {
                let mut args: Vec<String> = failing.clone();
                args.extend(["--exact".to_string(), "--test-threads".to_string(), "1".to_string()]);
                if let Ok(c2) = self.spawn_job(faults::Site::new(&agent, faults::Phase::Test, &u.id), obj, Spawn { program: &prog, args: &args, cwd: &cwd, env: &env, timeout }, cancel).await {
                    let c2counts = rust::parse_test_counts(&c2.output);
                    if c2.exit_code == 0 && c2counts.as_ref().map(|c| c.passed as usize == failing.len()).unwrap_or(false) {
                        flaky = std::mem::take(&mut failing);
                        if let Some(c) = counts.as_mut() {
                            c.passed += c.failed;
                            c.failed = 0;
                        }
                        out.push_str(&format!(
                            "
[throng] {} test(s) failed, then passed when re-run alone (flaky): {}
",
                            flaky.len(),
                            flaky.join(", ")
                        ));
                        code = 0;
                    } else {
                        out.push_str(
                            "
[throng] failure reproduced on an isolated re-run
",
                        );
                    }
                }
            }
            // Doctests compile one binary each; under memory pressure some
            // fail to build. Re-run the doctests single-threaded once and only
            // keep failures that reproduce.
            if code != 0 && u.kind == UnitKind::Doc && !cancel.is_cancelled() && !timed_out {
                let args: Vec<String> = ["test", "--doc", "--", "--test-threads", "1"].iter().map(|s| s.to_string()).collect();
                if let Ok(c2) = self.spawn_job(faults::Site::new(&agent, faults::Phase::Test, &u.id), obj, Spawn { program: &prog, args: &args, cwd: &cwd, env: &env, timeout }, cancel).await {
                    if c2.exit_code == 0 {
                        flaky = std::mem::take(&mut failing);
                        counts = rust::parse_test_counts(&c2.output);
                        out.push_str(&format!(
                            "
[throng] {} doctest(s) failed under load, then passed on a single-threaded re-run (flaky): {}
",
                            flaky.len(),
                            flaky.join(", ")
                        ));
                        code = 0;
                    } else {
                        out = format!(
                            "{}
[throng] doctest failure reproduced on a single-threaded re-run
",
                            c2.output
                        );
                        counts = rust::parse_test_counts(&c2.output);
                        failing = rust::failing_tests(&c2.output);
                        code = c2.exit_code;
                    }
                }
            }
            let ok = code == 0;
            all_ok &= ok;
            let res = UnitResult {
                src: srcs.get(&u.id).cloned().unwrap_or_default(),
                unit: u.id.clone(),
                key: hex(&k),
                ok,
                exit_code: code,
                counts,
                failing,
                flaky,
                output: out,
                // Attribute the shared build time to units so saved-time figures stay honest.
                duration_ms: dur.as_millis() as u64 + build_ms / n.max(1) as u64,
                ran_at_ms: now_ms(),
                ran_for: agent,
            };
            if timed_out {
                _job.shared.lock().timeouts.push(TimedOut { key: k, ran_tests: ran_before_limit, result: res });
            } else if !spawn_failed {
                self.store(k, res).await;
            }
        }
        self.inner.counters.units_run.fetch_add(n as u64, Ordering::Relaxed);
        (all_ok, n)
    }
}

/// A unit that hit the engine's time limit in one job. Never cached: the
/// check that asked for it decides whether it runs again.
#[derive(Clone)]
struct TimedOut {
    key: Hash,
    /// Tests were running when the limit hit (see `ran_tests`).
    ran_tests: bool,
    result: UnitResult,
}

/// What one check saw of a unit that timed out.
struct TimeoutSeen {
    count: u32,
    ran_tests: bool,
    last: UnitResult,
}

impl TimeoutSeen {
    fn first(t: &TimedOut) -> TimeoutSeen {
        TimeoutSeen { count: 1, ran_tests: t.ran_tests, last: t.result.clone() }
    }

    fn saw(&mut self, t: &TimedOut) {
        self.count += 1;
        self.last = t.result.clone();
    }

    fn retry(&self) -> bool {
        timeout_retry(self.count, self.ran_tests)
    }

    /// The unit's result: the timeout, and why it was or was not run again.
    /// It has no test counts: a run that printed "5 passed" and then hung
    /// (a thread or a child keeping it from exiting) did not pass, and
    /// partial counts would let the hand-back gate, the swarm's gate profiles
    /// and the proof gate read it as a run with no failing test.
    fn result(&self) -> UnitResult {
        let mut r = self.last.clone();
        r.counts = None;
        r.output.push_str(if self.count >= 2 {
            "\n[throng: retried once, because tests were still running when the limit hit; it timed out again]"
        } else if self.ran_tests {
            "\n[throng: not retried: the check ran out of attempts]"
        } else {
            "\n[throng: not retried: no test had run when the limit hit]"
        });
        r
    }
}

/// May a unit that timed out `count` time(s) during one check run again?
/// Once, and only when it was still running tests when the limit hit: a slow
/// or overloaded run may finish the next time, while a run that never got to
/// a test is stuck, and running it again costs another full time limit.
fn timeout_retry(count: u32, ran_tests: bool) -> bool {
    count < 2 && ran_tests
}

/// Did a run that hit the time limit get to run tests? True when its output
/// shows test results: a test summary, per-test result lines (`test x ... ok`
/// from Rust, unittest and Django's runner at `-v 2`, pytest `-v`'s `PASSED`
/// and `FAILED`, Go's `--- PASS`), or progress marks (pytest's `..F.  [ 40%]`,
/// the dots of unittest and Django's runner, sympy's `[OK]`). A run that
/// never reached a test (stuck at start-up, or in a subprocess before the
/// first result) shows none of them.
pub fn ran_tests(out: &str) -> bool {
    let out = detect::strip_ansi(out);
    let some = |c: Option<rust::TestCounts>| c.is_some_and(|c| c.passed + c.failed + c.ignored > 0);
    if some(rust::parse_test_counts(&out)) || some(detect::parse_counts(&out)) {
        return true;
    }
    out.lines().any(|l| {
        let t = l.trim();
        let per_test = [" ... ok", " ... FAIL", " ... ERROR", " ... skipped", " ... expected failure", " ... unexpected success", " ... ignored"].iter().any(|m| t.contains(m));
        let pytest_verbose = t.contains("::") && [" PASSED", " FAILED", " ERROR", " SKIPPED", " XFAIL", " XPASS"].iter().any(|m| t.contains(m));
        let marks = t.ends_with("%]") || t.ends_with("[OK]") || t.ends_with("[FAIL]");
        let reports = ["--- PASS", "--- FAIL", "PASS ", "FAIL ", "FAIL: ", "ERROR: "].iter().any(|m| t.starts_with(m));
        let dots = t.contains('.') && t.chars().all(|c| matches!(c, '.' | 'F' | 'E' | 's' | 'x' | 'u'));
        per_test || pytest_verbose || marks || reports || dots
    })
}

/// The line a timed-out run's output ends with. `low_integrity`: the job ran
/// in the Windows sandbox, where a tool that keeps retrying writes it is
/// denied looks exactly like this (see `sandbox::Policy::new`).
pub fn timeout_note(limit: Duration, low_integrity: bool) -> String {
    let mut s = format!("[throng: timed out after {} s]", limit.as_secs());
    if low_integrity {
        s.push_str(
            "\n[throng: this job ran in the Windows sandbox at low integrity. A tool that writes a folder outside the job's slot, such as a per-user cache, gets Access denied there, and Python's tempfile retries that without end. If the command finishes with THRONG_SANDBOX=off, point that tool's cache at a folder inside the repository.]",
        );
    }
    s
}

/// What a Windows exit code means when it is one of the NTSTATUS codes a
/// program gets when it cannot start or crashes. Such a program usually
/// printed nothing to say why. `None` for every other code (and on Unix,
/// where exit codes are 0 to 255).
pub fn exit_status_note(code: i32) -> Option<String> {
    let what = match code as u32 {
        0xC000_0135 => "the program could not start: a DLL it needs was not found",
        0xC000_0142 => "the program could not start: a DLL failed to initialize (for user32.dll this usually means no access to its desktop, or the desktop heap ran out)",
        0xC000_0022 => "the program could not start: access was denied",
        0xC000_007B => "the program could not start: it or a DLL it loads is for another architecture or damaged",
        0xC000_0005 => "the program crashed (access violation)",
        0xC000_00FD => "the program crashed (stack overflow)",
        0xC000_0409 => "the program stopped itself (stack buffer overrun or fail-fast)",
        _ => return None,
    };
    Some(format!("[throng: exit code {:#010X}: {what}]", code as u32))
}

/// Name the units of `r` that timed out (their result is the timeout) and
/// the ones that timed out once and finished on the retry (`cached`).
fn report_timeouts(r: &mut CheckResult, plan: &[(UnitSpec, Hash)], timeouts: &HashMap<Hash, TimeoutSeen>, cached: impl Fn(&Hash) -> bool, limit: Duration) {
    let (mut timed, mut recovered) = (vec![], vec![]);
    for (u, k) in plan.iter().filter(|(_, k)| timeouts.contains_key(k)) {
        if cached(k) {
            recovered.push(u.id.clone());
        } else {
            timed.push(u.id.clone());
        }
    }
    if !timed.is_empty() {
        r.summary.push_str(&format!("; timed out after {} s: {}", limit.as_secs(), timed.join(", ")));
    }
    if !recovered.is_empty() {
        r.summary.push_str(&format!("; timed out once, then finished on the retry: {}", recovered.join(", ")));
    }
    r.timed_out = timed;
}

#[cfg(test)]
mod timeout_tests {
    use super::*;

    #[test]
    fn a_timed_out_unit_runs_again_once_and_only_if_tests_were_running() {
        assert!(timeout_retry(1, true), "first timeout while tests ran: one retry");
        assert!(!timeout_retry(1, false), "first timeout before any test: no retry");
        assert!(!timeout_retry(2, true), "second timeout: no more retries");
        assert!(!timeout_retry(2, false));
        assert!(!timeout_retry(3, true));
    }

    #[test]
    fn test_progress_counts_as_tests_running() {
        for out in [
            "test parse::one ... ok\n",
            "test_makemigrations_check (migrations.test_commands.MakeMigrationsTests) ... ok\n",
            "test_x (app.tests.T) ... FAIL\n",
            "tests/test_a.py::test_one PASSED\n",
            "tests/test_a.py ..F.                                    [ 40%]\n",
            "Found 12 test(s).\nSystem check identified no issues (0 silenced).\n......s..",
            "sympy/core/tests/test_basic.py[22] ......................  [OK]\n",
            "--- PASS: TestOne (0.00s)\n",
            "running 3 tests\ntest result: FAILED. 2 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out\n",
        ] {
            assert!(ran_tests(out), "{out:?}");
        }
    }

    #[test]
    fn start_up_output_is_not_tests_running() {
        for out in [
            "",
            "Testing against Django installed in 'C:\\repo\\django' with up to 8 processes\nFound 1 test(s).\nCreating test database for alias 'default'...\nSystem check identified no issues (0 silenced).\n",
            "============================= test session starts =============================\nplatform win32 -- Python 3.12.10, pytest-8.3.3\ncollecting ... ",
            "running 4 tests\n",
            "   Compiling throng-engine v0.5.20\n",
            "[throng: timed out after 1200 s]\n",
        ] {
            assert!(!ran_tests(out), "{out:?}");
        }
    }

    #[test]
    fn exit_codes_of_programs_that_could_not_start_are_explained() {
        assert_eq!(exit_status_note(-1073741515).as_deref(), Some("[throng: exit code 0xC0000135: the program could not start: a DLL it needs was not found]"));
        assert!(exit_status_note(0xC000_0142u32 as i32).unwrap().contains("desktop"));
        assert!(exit_status_note(-1073741819).unwrap().contains("access violation"));
        for plain in [0, 1, 2, 3, 127, 255, -1, -2] {
            assert_eq!(exit_status_note(plain), None, "{plain}");
        }
    }

    #[test]
    fn the_timeout_note_names_the_limit_and_the_windows_sandbox_cause() {
        let plain = timeout_note(Duration::from_secs(1200), false);
        assert_eq!(plain, "[throng: timed out after 1200 s]");
        let low = timeout_note(Duration::from_secs(300), true);
        assert!(low.starts_with("[throng: timed out after 300 s]") && low.contains("low integrity") && low.contains("THRONG_SANDBOX=off"), "{low}");
    }
}

/// True when a failed build is the code's fault (rustc diagnostics), as
/// opposed to the environment (linker crash, OOM, file locks, a rustc that
/// died without saying why). A code error is an `error` diagnostic that points
/// at a source location; warnings also carry `-->` lines, so a bare
/// "could not compile" next to warnings is not evidence of a code error.
fn is_code_error(out: &str) -> bool {
    let env_failure = out.contains("linking with")
        || out.contains("link.exe")
        || out.contains("LNK1")
        || out.contains("os error")
        || out.contains("memory allocation")
        || out.contains("Access is denied")
        || out.contains("STATUS_")
        || out.contains("exit code: 0xc");
    if env_failure {
        return false;
    }
    let lines: Vec<&str> = out.lines().collect();
    lines.iter().enumerate().any(|(i, l)| {
        let l = l.trim_start();
        let is_error =
            l.starts_with("error[E") || (l.starts_with("error: ") && !l.starts_with("error: could not compile") && !l.starts_with("error: build failed") && !l.starts_with("error: failed to"));
        is_error && lines[i + 1..].iter().take(4).any(|n| n.trim_start().starts_with("--> "))
    })
}

/// Memory-aware admission: while physical memory is nearly exhausted, running
/// jobs finish before new ones start, instead of pushing the machine into paging.
fn memory_tight() -> bool {
    match cpu::memory() {
        Some((avail, total)) => avail < (total / 12).max(2 << 30),
        None => false,
    }
}

async fn futures_join_all<F: std::future::Future>(futs: Vec<F>) -> Vec<F::Output> {
    let mut handles = Vec::with_capacity(futs.len());
    // Poll them concurrently on the current task.
    let mut pinned: Vec<std::pin::Pin<Box<F>>> = futs.into_iter().map(Box::pin).collect();
    let mut outs: Vec<Option<F::Output>> = (0..pinned.len()).map(|_| None).collect();
    std::future::poll_fn(|cx| {
        let mut pending = false;
        for (i, f) in pinned.iter_mut().enumerate() {
            if outs[i].is_none() {
                match f.as_mut().poll(cx) {
                    std::task::Poll::Ready(o) => outs[i] = Some(o),
                    std::task::Poll::Pending => pending = true,
                }
            }
        }
        if pending {
            std::task::Poll::Pending
        } else {
            std::task::Poll::Ready(())
        }
    })
    .await;
    for o in outs {
        handles.push(o.expect("future output"));
    }
    handles
}

async fn wait_end(rx: &mut watch::Receiver<Option<JobEnd>>) -> JobEnd {
    loop {
        if let Some(e) = rx.borrow().clone() {
            return e;
        }
        if rx.changed().await.is_err() {
            return rx.borrow().clone().unwrap_or(JobEnd::Cancelled);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn compose(profile: &str, agent: &str, state: &WorkspaceState, units: Vec<UnitResult>, planned: usize, ran: usize, outcome: Outcome, t0: Instant, sandbox: &str) -> CheckResult {
    let ok = !units.is_empty() && units.iter().all(|u| u.ok);
    let cached = planned.saturating_sub(ran);
    let mut r = CheckResult {
        profile: profile.to_string(),
        agent: agent.to_string(),
        ok,
        outcome,
        units,
        units_cached: cached,
        units_ran: ran,
        wait_ms: t0.elapsed().as_millis() as u64,
        state_id: hex(&state.id())[..16].to_string(),
        summary: String::new(),
        sandbox: sandbox.to_string(),
        cache_integrity_misses: 0,
        reverified: 0,
        evicted: 0,
        timed_out: vec![],
    };
    let c = r.counts();
    let build_failed = r.units.iter().any(|u| u.output.starts_with("[build failed]"));
    let verdict = if ok {
        "PASS"
    } else if build_failed {
        "BUILD FAILED"
    } else {
        "FAIL"
    };
    let tests = if c.passed + c.failed > 0 { format!(", {} passed, {} failed", c.passed, c.failed) } else { String::new() };
    r.summary = format!("{verdict} {profile}{tests} ({} unit(s): {} cached, {} ran; {:?}) in {} ms; sandbox {sandbox}", planned, cached, ran, r.outcome, r.wait_ms);
    r
}

fn generic_key(state: &WorkspaceState, salt: &[u8], inputs: &[String]) -> Hash {
    let set = if inputs.is_empty() {
        None
    } else {
        let mut b = globset::GlobSetBuilder::new();
        for g in inputs {
            if let Ok(g) = globset::Glob::new(g) {
                b.add(g);
            }
        }
        b.build().ok()
    };
    let mut h = blake3::Hasher::new();
    h.update(salt);
    for (p, hash) in state.files() {
        if set.as_ref().map(|s| s.is_match(&p)).unwrap_or(true) {
            h.update(p.as_bytes());
            h.update(&[0]);
            h.update(&hash);
        }
    }
    *h.finalize().as_bytes()
}

/// Hosts that bypass the offline proxy.
const LOOPBACK: &str = "localhost,127.0.0.1,::1,[::1],0.0.0.0";

/// Environment that keeps agent commands off the network by default.
pub fn offline_env() -> Vec<(String, String)> {
    let dead = "http://127.0.0.1:9".to_string();
    vec![
        ("CARGO_NET_OFFLINE".into(), "true".into()),
        ("HTTP_PROXY".into(), dead.clone()),
        ("HTTPS_PROXY".into(), dead.clone()),
        ("ALL_PROXY".into(), dead.clone()),
        ("http_proxy".into(), dead.clone()),
        ("https_proxy".into(), dead.clone()),
        // Loopback stays reachable: test suites run local mock servers on 127.0.0.1.
        ("NO_PROXY".into(), LOOPBACK.into()),
        ("no_proxy".into(), LOOPBACK.into()),
        ("npm_config_offline".into(), "true".into()),
        ("PIP_NO_INDEX".into(), "1".into()),
        ("GIT_TERMINAL_PROMPT".into(), "0".into()),
        ("GIT_ALLOW_PROTOCOL".into(), "file".into()),
    ]
}

/// Commands are run through the platform shell so agents can use pipes.
/// `PYTHONPATH` for a job in a slot: the slot's tree (and its `src/` folder)
/// before anything else. A package installed in editable mode points at the
/// user's checkout; without this, `python tests/runtests.py` or `python
/// bin/x` in the slot would import the user's files instead of the version
/// being checked. `python -m ...` already puts the slot first.
pub fn slot_python_path(src: &Path) -> (String, String) {
    let mut paths = vec![src.to_path_buf()];
    if src.join("src").is_dir() {
        paths.push(src.join("src"));
    }
    if let Some(prev) = std::env::var_os("PYTHONPATH") {
        paths.extend(std::env::split_paths(&prev).filter(|p| !p.as_os_str().is_empty()));
    }
    let joined = std::env::join_paths(paths).map(|j| j.to_string_lossy().to_string()).unwrap_or_else(|_| src.to_string_lossy().to_string());
    ("PYTHONPATH".to_string(), joined)
}

fn shell_argv(argv: &[String]) -> (String, Vec<String>) {
    if argv.len() == 1 {
        if cfg!(windows) {
            ("cmd".into(), vec!["/C".into(), argv[0].clone()])
        } else {
            ("sh".into(), vec!["-c".into(), argv[0].clone()])
        }
    } else {
        (argv[0].clone(), argv[1..].to_vec())
    }
}

/// Run a cargo command, collecting local compiler-artifact JSON lines
/// separately from human-readable output.
#[allow(clippy::too_many_arguments)]
async fn run_capturing_json_with(
    engine: &Engine,
    site: faults::Site,
    obj: &Arc<JobObject>,
    prog: &str,
    args: &[String],
    cwd: &Path,
    env: &[(String, String)],
    timeout: Duration,
    cancel: &Token,
) -> (proc::Captured, Vec<String>) {
    let r = engine.spawn_job(site, obj, Spawn { program: prog, args, cwd, env, timeout }, cancel).await;
    match r {
        Ok(c) => {
            let mut lines = Vec::new();
            let mut human = String::new();
            for l in c.output.lines() {
                if l.starts_with("{\"reason\":") {
                    // Every package's artifacts: local ones build the model,
                    // external ones say what warm slots may share.
                    if l.contains("\"compiler-artifact\"") {
                        lines.push(l.to_string());
                    }
                } else {
                    human.push_str(l);
                    human.push('\n');
                }
            }
            (proc::Captured { output: human, ..c }, lines)
        }
        Err(e) => (proc::Captured { exit_code: -1, output: format!("{e:#}"), ..Default::default() }, vec![]),
    }
}

#[derive(Deserialize)]
struct ThrongToml {
    #[serde(default)]
    check: HashMap<String, CustomCheck>,
}

#[derive(Deserialize)]
struct CustomCheck {
    run: String,
    #[serde(default)]
    inputs: Vec<String>,
}

/// `throng.toml` at the repo root declares checks for any language:
/// `[check.test] run = "npm test"  inputs = ["src/**", "package.json"]`.
/// Custom `throng.toml` checks; when there are none and the project is not
/// Rust, fall back to ecosystem detection (unless `THRONG_DETECT_CHECKS=0`).
pub fn generic_profiles(root: &Path, rust: bool) -> Vec<Profile> {
    let v = read_custom_profiles(root);
    if v.is_empty() && !rust && detection_enabled() {
        detect::detect_profiles(root)
    } else {
        v
    }
}

/// Check detection for repositories without a `throng.toml` check. On unless
/// `THRONG_DETECT_CHECKS` is `0`, `off`, `false` or `no`: then only
/// configured checks (and the agent's replayed test runs) verify a change.
pub fn detection_enabled() -> bool {
    !matches!(std::env::var("THRONG_DETECT_CHECKS").map(|v| v.trim().to_ascii_lowercase()).as_deref(), Ok("0" | "off" | "false" | "no"))
}

fn read_custom_profiles(root: &Path) -> Vec<Profile> {
    let Ok(txt) = std::fs::read_to_string(root.join("throng.toml")) else { return vec![] };
    let Ok(t) = toml::from_str::<ThrongToml>(&txt) else { return vec![] };
    let mut v: Vec<Profile> = t.check.into_iter().map(|(name, c)| Profile { name, program: c.run, args: vec![], inputs: c.inputs, rust_test: false }).collect();
    // "test" first, as detection orders them; by name otherwise.
    v.sort_by(|a, b| (a.name != "test").cmp(&(b.name != "test")).then_with(|| a.name.cmp(&b.name)));
    v
}

/// Profile names that never run tests: a lint, build, format or type check
/// (or a security scan), by kind or by the tool's own name, is never the
/// main check.
pub const NON_TEST_PROFILES: &[&str] = &[
    "lint",
    "linter",
    "build",
    "typecheck",
    "type-check",
    "types",
    "tsc",
    "fmt",
    "format",
    "style",
    "clippy",
    "vet",
    "compile",
    "docs",
    "doc",
    "audit",
    "deny",
    "secrets",
    "semgrep",
    "mutation",
    "ruff",
    "flake8",
    "pylint",
    "pyflakes",
    "pycodestyle",
    "mypy",
    "pyright",
    "black",
    "isort",
    "bandit",
    "eslint",
    "prettier",
    "stylelint",
    "biome",
    "oxlint",
    "golangci-lint",
    "staticcheck",
    "gofmt",
    "rubocop",
    "shellcheck",
    "markdownlint",
    "yamllint",
    "hadolint",
    "pre-commit",
    "precommit",
    "spellcheck",
    "codespell",
];

/// Is `name` a profile that never runs tests? Its name, or the name's first
/// word (`lint-py`, `typecheck_web`, `eslint:ci`), is a
/// [`NON_TEST_PROFILES`] entry, in any case.
pub fn is_non_test_profile(name: &str) -> bool {
    let n = name.trim().to_ascii_lowercase();
    let head = n.split(['-', '_', ':', '.', ' ', '/']).next().unwrap_or(&n);
    NON_TEST_PROFILES.contains(&n.as_str()) || NON_TEST_PROFILES.contains(&head)
}

/// The main check among `profiles`: the one named "test", else the first
/// that is not a lint, build, format or type check ([`is_non_test_profile`]),
/// else none.
pub fn main_profile(profiles: &[Profile]) -> Option<&str> {
    profiles.iter().find(|p| p.name == "test").or_else(|| profiles.iter().find(|p| !is_non_test_profile(&p.name))).map(|p| p.name.as_str())
}

#[cfg(test)]
mod code_error_tests {
    use super::is_code_error;

    #[test]
    fn warnings_plus_crash_is_not_a_code_error() {
        let out = "warning: unused variable: `x`
  --> src/a.rs:3:9
   |

error: could not compile `foo` (lib test); 10 warnings emitted

Caused by:
  process didn't exit successfully: `rustc ...`
";
        assert!(!is_code_error(out));
    }

    #[test]
    fn real_errors_are_code_errors() {
        assert!(is_code_error(
            "error[E0425]: cannot find value `y` in this scope
 --> src/a.rs:4:5
"
        ));
        assert!(is_code_error(
            "error: expected one of `,` or `}`, found `x`
  --> src/lib.rs:9:1
"
        ));
    }

    #[test]
    fn crash_codes_are_environment() {
        assert!(!is_code_error(
            "error[E0425]: x
 --> a.rs:1:1
process didn't exit successfully (exit code: 0xc0000409, STATUS_STACK_BUFFER_OVERRUN)"
        ));
    }
}

#[cfg(test)]
mod offline_env_tests {
    #[test]
    fn loopback_bypasses_the_dead_proxy() {
        let env = super::offline_env();
        let get = |k: &str| env.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone()).unwrap_or_default();
        assert!(get("HTTP_PROXY").starts_with("http://127.0.0.1:9"));
        for k in ["NO_PROXY", "no_proxy"] {
            let v = get(k);
            assert!(v.split(',').any(|h| h == "127.0.0.1") && v.split(',').any(|h| h == "localhost"), "{k}={v}");
        }
    }
}

impl Outcome {
    /// Human label, e.g. "remote hit".
    pub fn label(&self) -> &'static str {
        match self {
            Outcome::Hit => "hit",
            Outcome::Coalesced => "coalesced",
            Outcome::Partial => "partial",
            Outcome::Ran => "ran",
            Outcome::RemoteHit => "remote hit",
        }
    }
}

fn parse_hex(s: &str) -> Option<Hash> {
    if s.len() != 64 || !s.is_ascii() {
        return None;
    }
    let mut h = [0u8; 32];
    for (i, b) in h.iter_mut().enumerate() {
        *b = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(h)
}

/// What [`link_dependency_dirs`] found.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct LinkedDeps {
    /// Folders linked into the slot (relative paths).
    pub linked: Vec<String>,
    /// `package.json` folders that have no `node_modules` in the repository.
    pub missing_node_modules: Vec<String>,
}

impl LinkedDeps {
    fn hint(&self) -> String {
        if self.missing_node_modules.is_empty() {
            String::new()
        } else {
            format!(" No node_modules next to package.json in {}: install the dependencies (npm install) in the repository first.", self.missing_node_modules.join(", "))
        }
    }
}

/// Link the repository's installed dependency folders (`node_modules`, at the
/// root and one level down for workspaces) into a slot, which never gets a
/// copy of them. A link that already exists is kept. Windows uses a directory
/// junction (no privilege needed), Unix a symlink.
pub fn link_dependency_dirs(repo: &Path, slot_src: &Path) -> LinkedDeps {
    let mut out = LinkedDeps::default();
    let mut dirs = vec![String::new()];
    if let Ok(rd) = std::fs::read_dir(repo) {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            if e.file_type().map(|t| t.is_dir()).unwrap_or(false) && !tree::SKIP_DIRS.contains(&n.as_str()) && !tree::is_build_output_name(&n) && !n.starts_with('.') {
                dirs.push(n);
            }
        }
    }
    for d in dirs {
        let (r, s) = if d.is_empty() { (repo.to_path_buf(), slot_src.to_path_buf()) } else { (repo.join(&d), slot_src.join(&d)) };
        if !r.join("package.json").is_file() {
            continue;
        }
        let label = if d.is_empty() { ".".to_string() } else { d.clone() };
        let from = r.join("node_modules");
        if !from.is_dir() {
            out.missing_node_modules.push(label);
            continue;
        }
        let to = s.join("node_modules");
        if std::fs::symlink_metadata(&to).is_ok() || !s.is_dir() {
            continue;
        }
        if link_dir(&from, &to) {
            out.linked.push(if d.is_empty() { "node_modules".into() } else { format!("{d}/node_modules") });
        }
    }
    out
}

fn link_dir(from: &Path, to: &Path) -> bool {
    #[cfg(windows)]
    {
        // mklink rejects forward slashes, which paths built from a
        // `--data-dir C:/...` argument carry.
        let win = |p: &Path| p.to_string_lossy().replace('/', "\\");
        std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(win(to))
            .arg(win(from))
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(from, to).is_ok()
    }
}
