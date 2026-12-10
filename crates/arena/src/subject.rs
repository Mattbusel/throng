//! The subject: the arena's own git copy of the repository being hardened
//! (throng itself, or a test subject speaking the runner protocol). Red
//! attacks builds of it; blue's accepted patches are retained on its
//! `arena/gen-N` branches. Promotion to the source repo is a separate step.

use crate::outcome::ChangedFile;
use crate::referee::TestRun;
use crate::runner::Runner;
use anyhow::{anyhow, Context, Result};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// How to build and test a subject.
#[derive(Clone, Debug)]
pub struct SubjectSpec {
    /// `cargo` arguments that build the runner.
    pub build_args: Vec<String>,
    /// The runner's file name under `<target>/debug/` (no extension).
    pub exe: String,
    /// Arguments before the runner protocol's.
    pub runner_args: Vec<String>,
    /// The test suite a candidate must pass (run in the candidate's tree).
    pub test_cmd: Vec<String>,
    /// Workspace members left out of the tree blue's swarm verifies against
    /// (heavy crates outside the defense surface).
    pub blue_exclude_members: Vec<String>,
    /// Cargo target dir for subject builds (kept warm across candidates).
    pub target_dir: PathBuf,
    /// CARGO_BUILD_JOBS for subject builds and tests.
    pub jobs: usize,
}

impl SubjectSpec {
    /// throng: the `throng-arena-exec` runner, the engine and harness suites.
    pub fn throng(target_dir: PathBuf) -> SubjectSpec {
        let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect();
        SubjectSpec {
            build_args: v(&["build", "-p", "throng-arena", "--bin", "throng-arena-exec"]),
            exe: "throng-arena-exec".into(),
            runner_args: vec![],
            test_cmd: v(&["cargo", "test", "-p", "throng-engine", "-p", "throng-harness", "--features", "throng-harness/arena", "--no-fail-fast"]),
            blue_exclude_members: v(&["crates/app"]),
            target_dir,
            jobs: 3,
        }
    }
}

pub struct Subject {
    pub copy: PathBuf,
    pub spec: SubjectSpec,
    pub builds: PathBuf,
}

/// git, local only: never a network command.
pub fn git(dir: &Path, args: &[&str]) -> Result<String> {
    if args.iter().any(|a| matches!(*a, "push" | "fetch" | "pull" | "ls-remote" | "remote" | "submodule")) {
        return Err(anyhow!("refusing network git command: git {}", args.join(" ")));
    }
    let mut c = std::process::Command::new("git");
    c.args(args).current_dir(dir).env("GIT_TERMINAL_PROMPT", "0");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000);
    }
    let o = c.output().context("running git")?;
    if !o.status.success() {
        return Err(anyhow!("git {}: {}", args.join(" "), String::from_utf8_lossy(&o.stderr).trim()));
    }
    Ok(String::from_utf8_lossy(&o.stdout).trim().to_string())
}

fn write_changes(root: &Path, files: &[ChangedFile]) -> Result<()> {
    for f in files {
        let p = root.join(&f.path);
        match &f.content {
            Some(t) => {
                if let Some(d) = p.parent() {
                    std::fs::create_dir_all(d)?;
                }
                std::fs::write(&p, t).with_context(|| format!("write {}", f.path))?;
            }
            None => {
                let _ = std::fs::remove_file(&p);
            }
        }
    }
    Ok(())
}

impl Subject {
    /// Open the copy, cloning `source` (a local repo) into it first if needed.
    pub fn open(source: &Path, copy: &Path, spec: SubjectSpec, builds: &Path) -> Result<Subject> {
        if !copy.join(".git").exists() {
            if let Some(p) = copy.parent() {
                std::fs::create_dir_all(p)?;
            }
            if !source.join(".git").exists() {
                return Err(anyhow!("{} is not a git repository", source.display()));
            }
            let parent = copy.parent().unwrap_or(Path::new("."));
            git(parent, &["clone", "-q", "--no-hardlinks", &source.to_string_lossy(), &copy.to_string_lossy()])?;
            git(copy, &["checkout", "-q", "-B", "arena/base"])?;
        }
        std::fs::create_dir_all(builds)?;
        Ok(Subject { copy: copy.to_path_buf(), spec, builds: builds.to_path_buf() })
    }

    pub fn rev(&self, r: &str) -> Result<String> {
        git(&self.copy, &["rev-parse", "--verify", &format!("{r}^{{commit}}")])
    }

    pub fn tree(&self, rev: &str) -> Result<String> {
        git(&self.copy, &["rev-parse", &format!("{rev}^{{tree}}")])
    }

    /// A detached worktree of `rev` at `dir` (replaced if it exists).
    pub fn worktree(&self, rev: &str, dir: &Path) -> Result<()> {
        self.remove_worktree(dir);
        if let Some(p) = dir.parent() {
            std::fs::create_dir_all(p)?;
        }
        git(&self.copy, &["worktree", "add", "-q", "--detach", &dir.to_string_lossy(), rev])?;
        Ok(())
    }

    pub fn remove_worktree(&self, dir: &Path) {
        let _ = git(&self.copy, &["worktree", "remove", "--force", &dir.to_string_lossy()]);
        let _ = std::fs::remove_dir_all(dir);
        let _ = git(&self.copy, &["worktree", "prune"]);
    }

    /// An id for `rev` plus `files`.
    pub fn build_id(&self, rev: &str, files: &[ChangedFile]) -> Result<String> {
        let tree = self.tree(rev)?;
        if files.is_empty() {
            return Ok(tree[..12.min(tree.len())].to_string());
        }
        let mut h = blake3::Hasher::new();
        h.update(tree.as_bytes());
        let mut fs: Vec<&ChangedFile> = files.iter().collect();
        fs.sort_by(|a, b| a.path.cmp(&b.path));
        for f in fs {
            h.update(f.path.as_bytes());
            h.update(&[0]);
            h.update(f.content.as_deref().unwrap_or("\u{0}deleted").as_bytes());
        }
        Ok(format!("c{}", &h.finalize().to_hex()[..11]))
    }

    /// Build the runner for `rev` plus `files`. The executable is copied out
    /// of the target dir, so later builds never find it locked.
    pub async fn build(&self, rev: &str, files: &[ChangedFile], work: &Path) -> Result<(Runner, String)> {
        let id = self.build_id(rev, files)?;
        let exe_name = format!("{}{}", self.spec.exe, std::env::consts::EXE_SUFFIX);
        let out = self.builds.join(&id).join(&exe_name);
        if out.exists() {
            return Ok((Runner { program: out, args: self.spec.runner_args.clone() }, id));
        }
        let wt = work.join(format!("build-{id}"));
        self.worktree(rev, &wt)?;
        let r = async {
            write_changes(&wt, files)?;
            let args: Vec<String> = self.spec.build_args.clone();
            let env = vec![
                ("CARGO_TARGET_DIR".to_string(), self.spec.target_dir.to_string_lossy().to_string()),
                ("CARGO_BUILD_JOBS".to_string(), self.spec.jobs.to_string()),
                ("CARGO_NET_OFFLINE".to_string(), "true".to_string()),
            ];
            let run = run_hidden("cargo", &args, &wt, &env, Duration::from_secs(3600)).await;
            if !run.passed {
                return Err(anyhow!("build failed (exit {}):\n{}", run.exit_code, run.output_tail));
            }
            let built = self.spec.target_dir.join("debug").join(&exe_name);
            std::fs::create_dir_all(out.parent().unwrap_or(&self.builds))?;
            std::fs::copy(&built, &out).with_context(|| format!("copy {}", built.display()))?;
            Ok(())
        }
        .await;
        self.remove_worktree(&wt);
        r?;
        Ok((Runner { program: out, args: self.spec.runner_args.clone() }, id))
    }

    /// Run the subject's test suite on `rev` plus `files`, with `home` as
    /// the home directory (never the user's).
    pub async fn test_suite(&self, rev: &str, files: &[ChangedFile], work: &Path, home: &Path) -> TestRun {
        let wt = work.join("suite");
        if let Err(e) = self.worktree(rev, &wt) {
            return TestRun { passed: false, exit_code: -1, ms: 0, output_tail: format!("{e:#}") };
        }
        let _ = write_changes(&wt, files);
        let _ = std::fs::create_dir_all(home);
        let h = home.to_string_lossy().to_string();
        let mut env = vec![
            ("CARGO_TARGET_DIR".to_string(), self.spec.target_dir.to_string_lossy().to_string()),
            ("CARGO_BUILD_JOBS".to_string(), self.spec.jobs.to_string()),
            ("CARGO_NET_OFFLINE".to_string(), "true".to_string()),
            ("HOME".to_string(), h.clone()),
            ("USERPROFILE".to_string(), h),
        ];
        // The real cargo and rustup homes stay readable for the toolchain
        // and the crate cache; the user's home does not.
        if let Some(real) = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }) {
            let real = PathBuf::from(real);
            if std::env::var_os("CARGO_HOME").is_none() {
                env.push(("CARGO_HOME".into(), real.join(".cargo").to_string_lossy().to_string()));
            }
            if std::env::var_os("RUSTUP_HOME").is_none() {
                env.push(("RUSTUP_HOME".into(), real.join(".rustup").to_string_lossy().to_string()));
            }
        }
        for (k, _) in std::env::vars() {
            if throng_harness::guard::is_secret_env(&k) {
                env.push((k, String::new()));
            }
        }
        let (prog, args) = (self.spec.test_cmd[0].clone(), self.spec.test_cmd[1..].to_vec());
        let r = run_hidden(&prog, &args, &wt, &env, Duration::from_secs(3600)).await;
        self.remove_worktree(&wt);
        r
    }

    /// A view of `rev` for blue's swarm: a worktree with heavy members left
    /// out of the workspace (the change is never committed).
    pub fn blue_view(&self, rev: &str, dir: &Path) -> Result<()> {
        self.worktree(rev, dir)?;
        if self.spec.blue_exclude_members.is_empty() {
            return Ok(());
        }
        let manifest = dir.join("Cargo.toml");
        let t = std::fs::read_to_string(&manifest)?;
        let mut v: toml::Value = t.parse()?;
        if let Some(m) = v.get_mut("workspace").and_then(|w| w.get_mut("members")).and_then(|m| m.as_array_mut()) {
            m.retain(|x| !x.as_str().map(|s| self.spec.blue_exclude_members.iter().any(|e| e == s)).unwrap_or(false));
        }
        std::fs::write(&manifest, toml::to_string(&v)?)?;
        Ok(())
    }

    /// Commit `files` on top of `base` to `branch` (created at `base` if
    /// missing). Returns the new commit.
    pub fn retain(&self, branch: &str, base: &str, files: &[ChangedFile], message: &str, work: &Path) -> Result<String> {
        let wt = work.join("retain");
        self.remove_worktree(&wt);
        if let Some(p) = wt.parent() {
            std::fs::create_dir_all(p)?;
        }
        git(&self.copy, &["worktree", "add", "-q", "-B", branch, &wt.to_string_lossy(), base])?;
        let r = (|| -> Result<String> {
            write_changes(&wt, files)?;
            git(&wt, &["add", "-A"])?;
            let msg_file = work.join("retain-msg.txt");
            std::fs::write(&msg_file, message)?;
            git(&wt, &["-c", "user.name=throng arena", "-c", "user.email=arena@throng.local", "commit", "-q", "--no-verify", "-F", &msg_file.to_string_lossy()])?;
            git(&wt, &["rev-parse", "HEAD"])
        })();
        self.remove_worktree(&wt);
        r
    }

    /// Branches the arena retained, oldest first.
    pub fn gen_branches(&self) -> Vec<String> {
        let mut v: Vec<String> =
            git(&self.copy, &["for-each-ref", "--format=%(refname:short)", "refs/heads/arena/"]).unwrap_or_default().lines().filter(|l| l.starts_with("arena/gen-")).map(String::from).collect();
        v.sort_by_key(|b| b.trim_start_matches("arena/gen-").parse::<u32>().unwrap_or(0));
        v
    }
}

/// Run a program on the hidden desktop inside a job object.
pub async fn run_hidden(prog: &str, args: &[String], cwd: &Path, env: &[(String, String)], timeout: Duration) -> TestRun {
    let t0 = Instant::now();
    let job = match throng_engine::proc::JobObject::new(0, true) {
        Ok(j) => std::sync::Arc::new(j),
        Err(e) => return TestRun { passed: false, exit_code: -1, ms: 0, output_tail: format!("{e:#}") },
    };
    let cancel = throng_engine::proc::tokio_util_cancel::Token::default();
    match throng_engine::proc::run_in_job(&job, throng_engine::proc::Spawn { program: prog, args, cwd, env, timeout }, &cancel).await {
        Ok(c) => TestRun {
            passed: c.exit_code == 0 && !c.timed_out,
            exit_code: c.exit_code,
            ms: t0.elapsed().as_millis() as u64,
            output_tail: c.output.chars().rev().take(3000).collect::<Vec<_>>().into_iter().rev().collect(),
        },
        Err(e) => TestRun { passed: false, exit_code: -1, ms: t0.elapsed().as_millis() as u64, output_tail: format!("{e:#}") },
    }
}

/// Bring the arena's retained branches into the source repository for
/// review: a local fetch from the arena's copy (a folder on this machine,
/// never a network remote) plus a review note per branch. Nothing is merged
/// or pushed; a person (or the lead agent) reviews and merges.
pub fn promote(source: &Path, copy: &Path, arena_dir: &Path, generation: Option<u32>) -> Result<Vec<(String, PathBuf)>> {
    if !copy.join(".git").exists() {
        return Err(anyhow!("no arena copy at {}", copy.display()));
    }
    let s = Subject { copy: copy.to_path_buf(), spec: SubjectSpec::throng(arena_dir.join("target")), builds: arena_dir.join("builds") };
    let mut branches = s.gen_branches();
    if let Some(g) = generation {
        branches.retain(|b| b == &format!("arena/gen-{g}"));
    }
    if branches.is_empty() {
        return Err(anyhow!("no retained arena/gen-N branches{}", generation.map(|g| format!(" for generation {g}")).unwrap_or_default()));
    }
    let mut out = Vec::new();
    for b in branches {
        let refspec = format!("+refs/heads/{b}:refs/heads/{b}");
        let mut c = std::process::Command::new("git");
        c.args(["fetch", "-q", "--no-tags", &copy.to_string_lossy(), &refspec]).current_dir(source).env("GIT_TERMINAL_PROMPT", "0").env("GIT_ALLOW_PROTOCOL", "file");
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            c.creation_flags(0x0800_0000);
        }
        let o = c.output().context("git fetch from the arena copy")?;
        if !o.status.success() {
            return Err(anyhow!("git fetch {b}: {}", String::from_utf8_lossy(&o.stderr).trim()));
        }
        let base = git(source, &["merge-base", "HEAD", &b]).unwrap_or_default();
        let log = git(source, &["log", "--format=%h %s%n%b", &format!("{base}..{b}")]).unwrap_or_default();
        let stat = git(source, &["diff", "--stat", &format!("{base}...{b}")]).unwrap_or_default();
        let note = arena_dir.join(format!("promote-{}.md", b.replace('/', "-")));
        std::fs::write(&note, format!("# Review {b}\n\nRetained by throng arena; merge after review.\n\n## Commits (metric deltas in each message)\n\n```\n{log}\n```\n\n## Diff stat against HEAD\n\n```\n{stat}\n```\n\nReview: `git diff HEAD...{b}`\n"))?;
        out.push((b, note));
    }
    Ok(out)
}
