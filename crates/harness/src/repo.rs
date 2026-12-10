//! Repository plumbing: snapshots, patches, local result branches.
//! Nothing here ever talks to a remote.

use crate::guard::is_secret_path;
use crate::tools::unified_diff;
use anyhow::{anyhow, Context, Result};
use std::path::{Path, PathBuf};
use throng_engine::tree::{hex, walk_files, BaseTree, HashMemo, WorkspaceState};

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

/// Copy the repo's working tree (tracked and untracked, minus ignored files,
/// build output and secret files) into a stable snapshot directory that the
/// engine verifies against. Only files whose content changed are rewritten.
pub fn snapshot(repo: &Path, data_dir: &Path) -> Result<PathBuf> {
    let repo = repo.canonicalize().with_context(|| format!("open {}", repo.display()))?;
    let repo = throng_engine::tree::strip_verbatim(&repo);
    let id = hex(&throng_engine::tree::hash_bytes(repo.to_string_lossy().to_lowercase().as_bytes()))[..16].to_string();
    let dest = data_dir.join("snapshots").join(id).join(repo.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "repo".into()));
    std::fs::create_dir_all(&dest)?;
    let memo = HashMemo::default();
    let src = BaseTree::index(&repo, &memo)?;
    let have = BaseTree::index(&dest, &memo)?;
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
    // Keep a .gitignore-less walk consistent: drop now-empty dirs lazily (harmless if left).
    let _ = walk_files(&dest);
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
        let old = state.base.read(&p).map(|b| String::from_utf8_lossy(&b).to_string()).unwrap_or_default();
        let new = state.read(&p).map(|b| String::from_utf8_lossy(&b).to_string()).unwrap_or_default();
        out.push_str(&unified_diff(&p, &old, &new).0);
    }
    out
}

pub fn write_patch(state: &WorkspaceState, dir: &Path) -> Result<PathBuf> {
    let p = dir.join("result.patch");
    std::fs::write(&p, patch_text(state))?;
    Ok(p)
}

fn write_state_files(root: &Path, state: &WorkspaceState) -> Result<()> {
    for p in state.changed() {
        let to = root.join(&p);
        match state.read(&p) {
            Ok(data) => {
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

/// Commit the result to a new local branch via a temporary worktree.
/// Returns None when the folder is not a git repository.
pub fn commit_branch(repo: &Path, state: &WorkspaceState, branch: &str, message: &str) -> Result<Option<String>> {
    if !repo.join(".git").exists() {
        return Ok(None);
    }
    git(repo, &["rev-parse", "--verify", "HEAD"])?;
    let tmp = std::env::temp_dir().join(format!("throng-wt-{}", branch.replace('/', "-")));
    let _ = std::fs::remove_dir_all(&tmp);
    git(repo, &["worktree", "add", "-q", "-b", branch, &tmp.to_string_lossy(), "HEAD"])?;
    let r = (|| -> Result<()> {
        write_state_files(&tmp, state)?;
        git(&tmp, &["add", "-A"])?;
        let msg = format!("throng: {}\n\nVerified by the throng engine before commit.", message.chars().take(200).collect::<String>());
        git(&tmp, &["-c", "user.name=throng", "-c", "user.email=throng@localhost", "commit", "-q", "--no-verify", "-m", &msg])?;
        Ok(())
    })();
    let _ = git(repo, &["worktree", "remove", "--force", &tmp.to_string_lossy()]);
    r?;
    Ok(Some(branch.to_string()))
}

/// Apply a finished result to the user's working tree, but only if every file
/// it touches is still exactly as it was when the swarm took its snapshot.
/// Returns the paths written. Refuses (and writes nothing) on any conflict.
pub fn apply_checked(repo: &Path, state: &WorkspaceState) -> Result<Vec<String>> {
    let memo = throng_engine::tree::HashMemo::default();
    let mut conflicts = Vec::new();
    let changed = state.changed();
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

pub fn apply_to_worktree(repo: &Path, state: &WorkspaceState) -> Result<()> {
    write_state_files(repo, state)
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
