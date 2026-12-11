//! Git plumbing. The installation token reaches git through
//! GIT_CONFIG_* environment variables (an http.extraHeader), so it never
//! appears in a command line, a remote URL or `.git/config`.

use crate::github::Token;
use anyhow::{anyhow, Context, Result};
use base64::Engine as _;
use std::path::Path;
use std::process::{Command, Output};

fn git(dir: Option<&Path>, token: Option<&Token>, args: &[&str]) -> Result<Output> {
    let mut c = Command::new("git");
    if let Some(d) = dir {
        c.current_dir(d);
    }
    c.args(args).env("GIT_TERMINAL_PROMPT", "0").env("GIT_ASKPASS", "true");
    if let Some(t) = token {
        let basic = base64::engine::general_purpose::STANDARD.encode(format!("x-access-token:{}", t.0));
        c.env("GIT_CONFIG_COUNT", "1").env("GIT_CONFIG_KEY_0", "http.https://github.com/.extraheader").env("GIT_CONFIG_VALUE_0", format!("AUTHORIZATION: basic {basic}"));
    }
    let out = c.output().with_context(|| format!("running git {}", args.first().unwrap_or(&"")))?;
    Ok(out)
}

fn ok(dir: Option<&Path>, token: Option<&Token>, args: &[&str]) -> Result<String> {
    let o = git(dir, token, args)?;
    if !o.status.success() {
        let err = String::from_utf8_lossy(&o.stderr);
        return Err(anyhow!("git {} failed: {}", args.first().unwrap_or(&""), throng_harness::redact::redact(err.trim())));
    }
    Ok(String::from_utf8_lossy(&o.stdout).trim().to_string())
}

/// Clone `url` into `dest` and check out `sha` (detached).
pub fn clone_at(url: &str, branch: &str, sha: &str, dest: &Path, token: Option<&Token>) -> Result<()> {
    let d = dest.to_str().ok_or_else(|| anyhow!("non-UTF-8 path"))?;
    ok(None, token, &["clone", "--quiet", "--no-tags", "--single-branch", "--branch", branch, url, d])?;
    ok(Some(dest), None, &["checkout", "--quiet", "--detach", sha]).context("the PR head commit is not on its branch")?;
    Ok(())
}

/// The full message of HEAD.
pub fn head_message(dir: &Path) -> Result<String> {
    ok(Some(dir), None, &["log", "-1", "--format=%B"])
}

/// Paths git would commit (porcelain), honoring .gitignore and info/exclude.
pub fn changed_paths(dir: &Path) -> Result<Vec<String>> {
    let s = ok(Some(dir), None, &["status", "--porcelain", "--untracked-files=all"])?;
    Ok(s.lines().filter(|l| l.len() > 3).map(|l| l[3..].to_string()).collect())
}

/// Keep a path out of every commit without touching tracked files.
pub fn exclude(dir: &Path, pattern: &str) -> Result<()> {
    let p = dir.join(".git/info/exclude");
    std::fs::create_dir_all(p.parent().unwrap())?;
    let mut cur = std::fs::read_to_string(&p).unwrap_or_default();
    if !cur.lines().any(|l| l == pattern) {
        if !cur.is_empty() && !cur.ends_with('\n') {
            cur.push('\n');
        }
        cur.push_str(pattern);
        cur.push('\n');
        std::fs::write(&p, cur)?;
    }
    Ok(())
}

pub fn diff_stat(dir: &Path) -> Result<String> {
    ok(Some(dir), None, &["add", "-A"])?;
    ok(Some(dir), None, &["diff", "--cached", "--stat"])
}

/// The staged diff as text (after `diff_stat` or `add -A`).
pub fn diff(dir: &Path) -> Result<String> {
    ok(Some(dir), None, &["add", "-A"])?;
    ok(Some(dir), None, &["diff", "--cached"])
}

/// The last commit as a patch (`git apply`-able).
pub fn diff_against_parent(dir: &Path) -> Result<String> {
    ok(Some(dir), None, &["diff", "HEAD~1", "HEAD"])
}

/// Commit everything staged-able as the bot. Returns the new sha.
pub fn commit_all(dir: &Path, name: &str, email: &str, message: &str) -> Result<String> {
    ok(Some(dir), None, &["add", "-A"])?;
    let author = format!("user.name={name}");
    let mail = format!("user.email={email}");
    ok(Some(dir), None, &["-c", &author, "-c", &mail, "-c", "commit.gpgsign=false", "commit", "--quiet", "--no-verify", "-m", message])?;
    ok(Some(dir), None, &["rev-parse", "HEAD"])
}

/// Fast-forward push of HEAD to `branch` on `url`. Never forces: if the
/// branch moved since the clone, the push is refused and nothing changes.
pub fn push(dir: &Path, url: &str, branch: &str, token: Option<&Token>) -> Result<()> {
    let refspec = format!("HEAD:refs/heads/{branch}");
    ok(Some(dir), token, &["push", "--quiet", "--no-verify", url, &refspec])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_stays_out_of_errors() {
        let d = tempfile::tempdir().unwrap();
        // Built at runtime so the repository holds no token-shaped literal.
        let t = Token(format!("ghs_{}", "Xy7".repeat(12)));
        let e = clone_at("file:///nonexistent/repo.git", "main", "abc", &d.path().join("x"), Some(&t)).unwrap_err();
        assert!(!format!("{e:#}").contains(&t.0));
    }

    #[test]
    fn exclude_is_idempotent() {
        let d = tempfile::tempdir().unwrap();
        ok(Some(d.path()), None, &["init", "--quiet"]).unwrap();
        exclude(d.path(), "/throng.toml").unwrap();
        exclude(d.path(), "/throng.toml").unwrap();
        let t = std::fs::read_to_string(d.path().join(".git/info/exclude")).unwrap();
        assert_eq!(t.matches("/throng.toml").count(), 1);
    }
}
