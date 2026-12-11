//! A result branch must never overwrite work committed while the run was
//! going, and must work on linked worktrees and CRLF checkouts.

use std::path::Path;
use std::process::Command;
use throng_engine::tree::{BaseTree, HashMemo, WorkspaceState};
use throng_harness::repo::{apply_to_worktree, capture_origin, commit_branch, patch_text, BranchConflict};

fn git(dir: &Path, args: &[&str]) -> String {
    let o = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "core.autocrlf=false"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(o.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stdout).to_string()
}

fn lines(prefix: &str, n: usize) -> String {
    (0..n).map(|i| format!("{prefix}{i}\n")).collect()
}

fn repo() -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    git(d.path(), &["init", "-q", "-b", "main"]);
    std::fs::write(d.path().join("lib.rs"), lines("line", 30)).unwrap();
    std::fs::write(d.path().join("other.rs"), "other\n").unwrap();
    git(d.path(), &["add", "-A"]);
    git(d.path(), &["commit", "-q", "-m", "init"]);
    d
}

fn state_of(repo: &Path, with_origin: bool) -> WorkspaceState {
    let origin = capture_origin(repo);
    // Snapshot copy, like the swarm's.
    let snap = tempfile::tempdir().unwrap().keep();
    for e in std::fs::read_dir(repo).unwrap().flatten() {
        if e.file_name() != ".git" && e.path().is_file() {
            std::fs::copy(e.path(), snap.join(e.file_name())).unwrap();
        }
    }
    let base = BaseTree::index(&snap, &HashMemo::default()).unwrap();
    if with_origin {
        base.set_origin(origin);
    }
    WorkspaceState::new(base)
}

fn edit(s: &str, n: usize, to: &str) -> String {
    s.lines().enumerate().map(|(i, l)| if i == n { format!("{to}\n") } else { format!("{l}\n") }).collect()
}

fn read(p: &Path) -> String {
    std::fs::read_to_string(p).unwrap()
}

fn branches(repo: &Path) -> String {
    git(repo, &["branch", "--list", "throng/*"])
}

fn run_case(with_origin: bool, name: &str) {
    let d = repo();
    let st = state_of(d.path(), with_origin);
    // Someone commits to the same file (and a second one) mid-run.
    let head_lib = edit(&read(&d.path().join("lib.rs")), 2, "MAIN-EDIT");
    std::fs::write(d.path().join("lib.rs"), &head_lib).unwrap();
    std::fs::write(d.path().join("newer.rs"), "newer\n").unwrap();
    git(d.path(), &["add", "-A"]);
    git(d.path(), &["commit", "-q", "-m", "user work"]);
    // The result edits a different hunk, from the snapshot content.
    let theirs = edit(&read(&st.base.root.join("lib.rs")), 25, "RESULT-EDIT");
    let st = st.with_file("lib.rs", theirs.into_bytes());
    let b = commit_branch(d.path(), &st, name, "goal").unwrap().unwrap();
    git(d.path(), &["merge", "-q", "--no-edit", &b]);
    let merged = read(&d.path().join("lib.rs"));
    assert!(merged.contains("MAIN-EDIT"), "user's newer hunk lost:\n{merged}");
    assert!(merged.contains("RESULT-EDIT"), "result hunk lost:\n{merged}");
    // A file the result did not touch keeps HEAD's newer content.
    assert_eq!(read(&d.path().join("newer.rs")), "newer\n");
    assert_eq!(git(d.path(), &["status", "--porcelain"]).trim(), "");
}

#[test]
fn both_hunks_survive_when_forked_at_snapshot_commit() {
    run_case(true, "throng/fork");
}

#[test]
fn both_hunks_survive_in_fallback_without_snapshot_commit() {
    run_case(false, "throng/fallback");
}

#[test]
fn unknown_snapshot_commit_falls_back() {
    let d = repo();
    let st = state_of(d.path(), true);
    st.base.set_origin(throng_engine::tree::GitOrigin { commit: Some("0".repeat(40)), dirty: false });
    let edit_hunk = edit(&read(&d.path().join("lib.rs")), 5, "X");
    let st = st.with_file("lib.rs", edit_hunk.into_bytes());
    assert!(commit_branch(d.path(), &st, "throng/missing", "g").unwrap().is_some());
}

#[test]
fn conflicting_edit_is_refused_and_nothing_is_lost() {
    let d = repo();
    let st = state_of(d.path(), false);
    let head_lib = edit(&read(&d.path().join("lib.rs")), 4, "MAIN-EDIT");
    std::fs::write(d.path().join("lib.rs"), &head_lib).unwrap();
    git(d.path(), &["commit", "-q", "-am", "user work"]);
    let st = st.with_file("lib.rs", edit(&read(&st.base.root.join("lib.rs")), 4, "RESULT-EDIT").into_bytes());
    let err = commit_branch(d.path(), &st, "throng/conflict", "g").unwrap_err();
    let c = err.downcast_ref::<BranchConflict>().expect("conflict error");
    assert_eq!(c.0, vec!["lib.rs".to_string()]);
    assert_eq!(read(&d.path().join("lib.rs")), head_lib);
    assert_eq!(branches(d.path()).trim(), "", "no empty result branch");
    assert_eq!(git(d.path(), &["worktree", "list"]).lines().count(), 1, "no stale worktree");
    assert!(!std::env::temp_dir().join("throng-wt-throng-conflict").exists());
}

#[test]
fn conflict_with_fork_shows_as_merge_conflict() {
    let d = repo();
    let st = state_of(d.path(), true);
    let head_lib = edit(&read(&d.path().join("lib.rs")), 4, "MAIN-EDIT");
    std::fs::write(d.path().join("lib.rs"), &head_lib).unwrap();
    git(d.path(), &["commit", "-q", "-am", "user work"]);
    let st = st.with_file("lib.rs", edit(&read(&st.base.root.join("lib.rs")), 4, "RESULT-EDIT").into_bytes());
    let b = commit_branch(d.path(), &st, "throng/forkconflict", "g").unwrap().unwrap();
    let o = Command::new("git").args(["-c", "user.name=t", "-c", "user.email=t@t", "merge", "--no-edit", &b]).current_dir(d.path()).output().unwrap();
    assert!(!o.status.success(), "merge must conflict visibly");
    assert!(read(&d.path().join("lib.rs")).contains("MAIN-EDIT"));
}

#[test]
fn apply_to_worktree_refuses_changed_files() {
    let d = repo();
    let st = state_of(d.path(), true);
    std::fs::write(d.path().join("lib.rs"), "user edit\n").unwrap();
    let st = st.with_file("lib.rs", b"result\n".to_vec());
    assert!(apply_to_worktree(d.path(), &st).is_err());
    assert_eq!(read(&d.path().join("lib.rs")), "user edit\n");
    std::fs::write(d.path().join("lib.rs"), read(&st.base.root.join("lib.rs"))).unwrap();
    apply_to_worktree(d.path(), &st).unwrap();
    assert_eq!(read(&d.path().join("lib.rs")), "result\n");
}

#[test]
fn linked_worktree_makes_one_real_commit_without_dot_git() {
    let d = repo();
    let wt_parent = tempfile::tempdir().unwrap();
    let wt = wt_parent.path().join("checkout");
    git(d.path(), &["worktree", "add", "-q", "-b", "side", &wt.to_string_lossy()]);
    assert!(wt.join(".git").is_file());
    let st = state_of(&wt, true);
    // The snapshot copy above skipped .git; index the worktree itself too.
    let direct = BaseTree::index(&wt, &HashMemo::default()).unwrap();
    assert!(!direct.files.keys().any(|k| k == ".git" || k.starts_with(".git/")));
    let st = st.with_file("lib.rs", edit(&read(&wt.join("lib.rs")), 3, "NEW").into_bytes());
    let patch = patch_text(&st);
    assert!(!patch.contains(".git"));
    let before = git(&wt, &["rev-parse", "HEAD"]);
    let b = commit_branch(&wt, &st, "throng/wtrun", "goal").unwrap().unwrap();
    assert_eq!(git(&wt, &["rev-list", "--count", &format!("{}..{b}", before.trim())]).trim(), "1");
    assert!(git(&wt, &["show", "--stat", "--format=", &b]).contains("lib.rs"));
    assert!(!git(&wt, &["show", "--stat", "--format=", &b]).contains(".git"));
    assert!(!std::env::temp_dir().join("throng-wt-throng-wtrun").exists());
}

#[test]
fn failed_commit_leaves_no_stale_worktree_or_branch() {
    let d = repo();
    let st = state_of(d.path(), true);
    // The result is identical to HEAD, so there is nothing to commit.
    let same = read(&st.base.root.join("lib.rs"));
    let st = st.with_file("lib.rs", same.into_bytes()).with_file("x.txt", b"x".to_vec()).with_deleted("x.txt");
    assert!(commit_branch(d.path(), &st, "throng/empty", "g").is_err());
    assert_eq!(branches(d.path()).trim(), "");
    assert_eq!(git(d.path(), &["worktree", "list"]).lines().count(), 1);
    assert!(!std::env::temp_dir().join("throng-wt-throng-empty").exists());
}

#[test]
fn crlf_checkout_gets_a_patch_that_applies_plainly() {
    let d = tempfile::tempdir().unwrap();
    git(d.path(), &["init", "-q", "-b", "main"]);
    git(d.path(), &["config", "core.autocrlf", "true"]);
    std::fs::write(d.path().join("a.txt"), "one\r\ntwo\r\nthree\r\nfour\r\n").unwrap();
    let o = Command::new("git").args(["-c", "user.name=t", "-c", "user.email=t@t", "add", "-A"]).current_dir(d.path()).output().unwrap();
    assert!(o.status.success());
    let o = Command::new("git").args(["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "-m", "i"]).current_dir(d.path()).output().unwrap();
    assert!(o.status.success());
    std::fs::write(d.path().join("a.txt"), "one\r\ntwo\r\nthree\r\nfour\r\n").unwrap();
    let st = state_of(d.path(), true);
    // The agent writes LF.
    let st = st.with_file("a.txt", b"one\ntwo\nTHREE\nfour\n".to_vec());
    let patch = patch_text(&st);
    std::fs::write(d.path().join("result.patch"), &patch).unwrap();
    let o = Command::new("git").args(["apply", "--check", "result.patch"]).current_dir(d.path()).output().unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
}
