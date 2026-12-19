//! Repository plumbing: snapshots, patches, local result branches.
//! Nothing here ever talks to a remote.

use crate::guard::is_secret_path;
use crate::tools::unified_diff;
use anyhow::{anyhow, Context, Result};
use std::path::{Path, PathBuf};
use throng_engine::tree::{hex, is_git_path, BaseTree, GitOrigin, HashMemo, WorkspaceState};

fn hide(c: &mut std::process::Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000);
    }
    let _ = c;
}

pub fn git(dir: &Path, args: &[&str]) -> Result<String> {
    // Defence in depth: the harness itself never runs network git commands.
    if args.iter().any(|a| matches!(*a, "push" | "fetch" | "pull" | "clone" | "ls-remote" | "remote")) {
        return Err(anyhow!("refusing network git command: git {}", args.join(" ")));
    }
    let mut c = std::process::Command::new("git");
    c.args(args).current_dir(dir).env("GIT_TERMINAL_PROMPT", "0");
    hide(&mut c);
    let o = c.output().with_context(|| "running git")?;
    if !o.status.success() {
        return Err(anyhow!("git {}: {}", args.join(" "), String::from_utf8_lossy(&o.stderr).trim()));
    }
    Ok(String::from_utf8_lossy(&o.stdout).to_string())
}

/// Copy the repo's working tree (every file git tracks, plus untracked files
/// that are not ignored, minus untracked build output and secret files:
/// `throng_engine::tree::walk_files`) into a stable snapshot directory that
/// the engine verifies against. Only files whose content changed are
/// rewritten. The snapshot's manifest lists exactly the files copied, so the
/// engine indexes the snapshot from it: the copy has no `.git`, and its own
/// walk would drop a tracked fixture in a `target/` folder or a tracked file
/// .gitignore matches.
pub fn snapshot(repo: &Path, data_dir: &Path) -> Result<PathBuf> {
    let repo = repo.canonicalize().with_context(|| format!("open {}", repo.display()))?;
    let repo = throng_engine::tree::strip_verbatim(&repo);
    let id = hex(&throng_engine::tree::hash_bytes(repo.to_string_lossy().to_lowercase().as_bytes()))[..16].to_string();
    let dest = data_dir.join("snapshots").join(id).join(repo.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "repo".into()));
    std::fs::create_dir_all(&dest)?;
    let memo = HashMemo::default();
    let src = BaseTree::index(&repo, &memo)?;
    // The last snapshot's own list, when it has one.
    let have = BaseTree::index(&dest, &memo)?;
    // A copy that stops part way must leave no list describing other files.
    throng_engine::tree::remove_manifest(&dest);
    for (rel, rec) in &src.files {
        if is_secret_path(rel) {
            continue;
        }
        if have.files.get(rel).map(|h| h.hash == rec.hash).unwrap_or(false) {
            continue;
        }
        let to = dest.join(rel);
        if let Some(p) = to.parent() {
            std::fs::create_dir_all(p)?;
        }
        let _ = std::fs::remove_file(&to);
        std::fs::copy(repo.join(rel), &to).with_context(|| format!("copy {rel}"))?;
    }
    for rel in have.files.keys() {
        if !src.files.contains_key(rel) || is_secret_path(rel) {
            let _ = std::fs::remove_file(dest.join(rel));
        }
    }
    // An older snapshot may hold a linked worktree's `.git` pointer file.
    let stale = dest.join(".git");
    if stale.is_file() {
        let _ = std::fs::remove_file(&stale);
    }
    // Installed dependencies (node_modules) are not copied; link the
    // repository's own so the engine's slots can link them in turn.
    let _ = throng_engine::link_dependency_dirs(&repo, &dest);
    throng_engine::tree::write_manifest(&dest, src.files.keys().filter(|rel| !is_secret_path(rel)).map(String::as_str)).with_context(|| format!("write the file list of {}", dest.display()))?;
    Ok(dest)
}

pub fn tree_summary(state: &WorkspaceState, n: usize) -> String {
    let files = state.files();
    let mut s = format!("Files in the repository ({} total, first {} shown):\n", files.len(), n.min(files.len()));
    for (p, _) in files.iter().take(n) {
        s.push_str(p);
        s.push('\n');
    }
    s
}

pub fn patch_text(state: &WorkspaceState) -> String {
    let mut out = String::new();
    for p in state.changed() {
        if is_git_path(&p) {
            continue;
        }
        let old_b = state.base.read(&p).unwrap_or_default();
        let new_b = match_eol(&old_b, state.read(&p).unwrap_or_default());
        let old = String::from_utf8_lossy(&old_b).to_string();
        let new = String::from_utf8_lossy(&new_b).to_string();
        out.push_str(&unified_diff(&p, &old, &new).0);
    }
    out
}

pub fn write_patch(state: &WorkspaceState, dir: &Path) -> Result<PathBuf> {
    let p = dir.join("result.patch");
    std::fs::write(&p, patch_text(state))?;
    Ok(p)
}

fn is_crlf(b: &[u8]) -> bool {
    let crlf = b.windows(2).filter(|w| w == b"\r\n").count();
    let lf = b.iter().filter(|c| **c == b'\n').count();
    crlf > 0 && crlf * 2 >= lf
}

fn to_lf(b: &[u8]) -> Vec<u8> {
    let mut o = Vec::with_capacity(b.len());
    for (i, c) in b.iter().enumerate() {
        if *c == b'\r' && b.get(i + 1) == Some(&b'\n') {
            continue;
        }
        o.push(*c);
    }
    o
}

fn to_crlf(b: &[u8]) -> Vec<u8> {
    let mut o = Vec::with_capacity(b.len() + b.len() / 16);
    for c in to_lf(b) {
        if c == b'\n' {
            o.push(b'\r');
        }
        o.push(c);
    }
    o
}

/// Keep the file's existing line-ending style: when `old` is CRLF, `new`
/// is written CRLF too (agents emit LF).
pub fn match_eol(old: &[u8], new: Vec<u8>) -> Vec<u8> {
    if !old.is_empty() && is_crlf(old) && !new.contains(&0) && !is_crlf(&new) {
        to_crlf(&new)
    } else {
        new
    }
}

fn write_state_files(root: &Path, state: &WorkspaceState) -> Result<()> {
    for p in state.changed() {
        if is_git_path(&p) {
            continue;
        }
        let to = root.join(&p);
        match state.read(&p) {
            Ok(data) => {
                let data = match state.base.read(&p) {
                    Ok(old) => match_eol(&old, data),
                    Err(_) => data,
                };
                if let Some(d) = to.parent() {
                    std::fs::create_dir_all(d)?;
                }
                std::fs::write(&to, data)?;
            }
            Err(_) => {
                let _ = std::fs::remove_file(&to);
            }
        }
    }
    Ok(())
}

/// Record HEAD and dirtiness of `repo` (call just before taking a snapshot).
pub fn capture_origin(repo: &Path) -> GitOrigin {
    let commit = git(repo, &["rev-parse", "--verify", "HEAD"]).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    let dirty = git(repo, &["status", "--porcelain"]).map(|s| !s.trim().is_empty()).unwrap_or(false);
    GitOrigin { commit, dirty }
}

/// The result could not be committed without overwriting newer work.
#[derive(Debug)]
pub struct BranchConflict(pub Vec<String>);

impl std::fmt::Display for BranchConflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "result branch not created: these files changed in the repository since the run started and conflict with the result: {}", self.0.join(", "))
    }
}
impl std::error::Error for BranchConflict {}

fn git_bytes(dir: &Path, args: &[&str]) -> Option<Vec<u8>> {
    let mut c = std::process::Command::new("git");
    c.args(args).current_dir(dir).env("GIT_TERMINAL_PROMPT", "0");
    hide(&mut c);
    let o = c.output().ok()?;
    o.status.success().then_some(o.stdout)
}

/// 3-way merge of one file. Err(()) means conflict (or not mergeable).
fn merge3(base: Option<&[u8]>, ours: Option<&[u8]>, theirs: Option<&[u8]>) -> std::result::Result<Option<Vec<u8>>, ()> {
    if ours == base {
        return Ok(theirs.map(|t| t.to_vec()));
    }
    if ours == theirs || theirs == base {
        return Ok(ours.map(|t| t.to_vec()));
    }
    let (Some(b), Some(o), Some(t)) = (base, ours, theirs) else { return Err(()) };
    if [b, o, t].iter().any(|x| x.contains(&0)) {
        return Err(());
    }
    // Compare in the line-ending style git stores (HEAD blob).
    let crlf = is_crlf(o);
    let norm = |x: &[u8]| if crlf { to_crlf(x) } else { to_lf(x) };
    let (b, t) = (norm(b), norm(t));
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!("throng-merge-{}-{}", std::process::id(), N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
    std::fs::create_dir_all(&dir).map_err(|_| ())?;
    let _guard = scopeguard_dir(dir.clone());
    for (n, d) in [("ours", o), ("base", &b[..]), ("theirs", &t[..])] {
        std::fs::write(dir.join(n), d).map_err(|_| ())?;
    }
    let mut c = std::process::Command::new("git");
    c.args(["merge-file", "-p", "ours", "base", "theirs"]).current_dir(dir);
    hide(&mut c);
    let out = c.output().map_err(|_| ())?;
    if out.status.code() == Some(0) {
        Ok(Some(out.stdout))
    } else {
        Err(())
    }
}

fn remove_temp_worktree(repo: &Path, tmp: &Path) {
    let _ = git(repo, &["worktree", "remove", "--force", &tmp.to_string_lossy()]);
    let _ = std::fs::remove_dir_all(tmp);
    let _ = git(repo, &["worktree", "prune"]);
}

/// Commit the result to a new local branch via a temporary worktree.
/// Returns None when the folder is not a git repository.
///
/// The branch forks at the commit the snapshot was taken from when that is
/// known, so merging it is a normal 3-way merge. Otherwise it forks at HEAD
/// and every file HEAD changed since the snapshot is merged 3-way; a
/// conflict refuses the commit ([`BranchConflict`]). Never overwrites newer
/// content, never leaves a temporary worktree or an empty branch behind.
pub fn commit_branch(repo: &Path, state: &WorkspaceState, branch: &str, message: &str) -> Result<Option<String>> {
    if !repo.join(".git").exists() {
        return Ok(None);
    }
    git(repo, &["rev-parse", "--verify", "HEAD"])?;
    let origin_commit = state.base.origin().and_then(|o| o.commit).filter(|c| git(repo, &["cat-file", "-e", &format!("{c}^{{commit}}")]).is_ok());
    let fork = origin_commit.clone().unwrap_or_else(|| "HEAD".to_string());
    let tmp = std::env::temp_dir().join(format!("throng-wt-{}", branch.replace('/', "-")));
    remove_temp_worktree(repo, &tmp);
    git(repo, &["worktree", "add", "-q", "-b", branch, &tmp.to_string_lossy(), &fork])?;
    let r = (|| -> Result<()> {
        if origin_commit.is_some() {
            write_state_files(&tmp, state)?;
        } else {
            let mut conflicts = Vec::new();
            let mut merged: Vec<(String, Option<Vec<u8>>)> = Vec::new();
            for p in state.changed() {
                if is_git_path(&p) {
                    continue;
                }
                let base = state.base.read(&p).ok();
                let theirs = state.read(&p).ok().map(|t| match &base {
                    Some(b) => match_eol(b, t),
                    None => t,
                });
                let ours = git_bytes(repo, &["cat-file", "blob", &format!("HEAD:{p}")]);
                match merge3(base.as_deref(), ours.as_deref(), theirs.as_deref()) {
                    Ok(m) => merged.push((p, m)),
                    Err(()) => conflicts.push(p),
                }
            }
            if !conflicts.is_empty() {
                return Err(BranchConflict(conflicts).into());
            }
            for (p, m) in merged {
                let to = tmp.join(&p);
                match m {
                    Some(d) => {
                        if let Some(parent) = to.parent() {
                            std::fs::create_dir_all(parent)?;
                        }
                        std::fs::write(&to, d)?;
                    }
                    None => {
                        let _ = std::fs::remove_file(&to);
                    }
                }
            }
        }
        git(&tmp, &["add", "-A"])?;
        if git(&tmp, &["diff", "--cached", "--quiet"]).is_ok() {
            anyhow::bail!("the result changes nothing against the repository; no branch created");
        }
        let msg = format!("throng: {}\n\nVerified by the throng engine before commit.", message.chars().take(200).collect::<String>());
        git(&tmp, &["-c", "user.name=throng", "-c", "user.email=throng@localhost", "commit", "-q", "--no-verify", "-m", &msg])?;
        Ok(())
    })();
    remove_temp_worktree(repo, &tmp);
    if let Err(e) = r {
        let _ = git(repo, &["branch", "-D", branch]);
        return Err(e);
    }
    Ok(Some(branch.to_string()))
}

/// Apply a finished result to the user's working tree, but only if every file
/// it touches is still exactly as it was when the swarm took its snapshot.
/// Returns the paths written. Refuses (and writes nothing) on any conflict.
pub fn apply_checked(repo: &Path, state: &WorkspaceState) -> Result<Vec<String>> {
    let memo = throng_engine::tree::HashMemo::default();
    let mut conflicts = Vec::new();
    let changed: Vec<String> = state.changed().into_iter().filter(|p| !is_git_path(p)).collect();
    for p in &changed {
        let on_disk = repo.join(p);
        let now = if on_disk.is_file() { Some(memo.hash_file(&on_disk)?.0) } else { None };
        let then = state.base.files.get(p).map(|f| f.hash);
        if now != then {
            conflicts.push(p.clone());
        }
    }
    if !conflicts.is_empty() {
        anyhow::bail!("not applied: these files changed since the swarm started, so applying would overwrite your edits: {}", conflicts.join(", "));
    }
    write_state_files(repo, state)?;
    Ok(changed)
}

/// Same guarantee as [`apply_checked`]: refuses when a file changed since the snapshot.
pub fn apply_to_worktree(repo: &Path, state: &WorkspaceState) -> Result<()> {
    apply_checked(repo, state).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_skips_secrets_and_syncs() {
        let repo = tempfile::tempdir().unwrap();
        std::fs::write(repo.path().join("a.rs"), "fn a() {}").unwrap();
        std::fs::write(repo.path().join(".env"), "KEY=1").unwrap();
        let data = tempfile::tempdir().unwrap();
        let s = snapshot(repo.path(), data.path()).unwrap();
        assert!(s.join("a.rs").exists());
        assert!(!s.join(".env").exists());
        std::fs::remove_file(repo.path().join("a.rs")).unwrap();
        std::fs::write(repo.path().join("b.rs"), "fn b() {}").unwrap();
        let s2 = snapshot(repo.path(), data.path()).unwrap();
        assert_eq!(s, s2);
        assert!(!s.join("a.rs").exists());
        assert!(s.join("b.rs").exists());
    }

    #[test]
    fn refuses_network_git() {
        assert!(git(Path::new("."), &["push"]).is_err());
    }
}

struct DirGuard(PathBuf);
impl Drop for DirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
fn scopeguard_dir(p: PathBuf) -> DirGuard {
    DirGuard(p)
}
