//! Thin wrappers around the `git` CLI. Every function degrades gracefully
//! (returns `None`/empty) when git is missing or the path is not a repo.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn git(root: &Path, args: &[&str]) -> Option<Vec<u8>> {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["-c", "core.quotePath=false"])
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if out.status.success() {
        Some(out.stdout)
    } else {
        None
    }
}

fn git_str(root: &Path, args: &[&str]) -> Option<String> {
    git(root, args).map(|b| String::from_utf8_lossy(&b).into_owned())
}

/// A git work tree containing the scan root.
#[derive(Debug, Clone)]
pub struct GitRepo {
    /// The scan root (commands run with `-C root`, so paths are relative to it).
    pub root: PathBuf,
}

impl GitRepo {
    /// Returns `Some` if `root` is inside a git work tree.
    pub fn open(root: &Path) -> Option<GitRepo> {
        let s = git_str(root, &["rev-parse", "--is-inside-work-tree"])?;
        if s.trim() == "true" {
            Some(GitRepo {
                root: root.to_path_buf(),
            })
        } else {
            None
        }
    }

    /// Files tracked by git, relative to the scan root, forward slashes.
    pub fn tracked_files(&self) -> HashSet<String> {
        git(&self.root, &["ls-files", "-z"])
            .map(|b| {
                b.split(|&c| c == 0)
                    .filter(|s| !s.is_empty())
                    .map(|s| String::from_utf8_lossy(s).replace('\\', "/"))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Resolve a revision to a commit id.
    pub fn rev_parse(&self, rev: &str) -> Option<String> {
        let spec = format!("{rev}^{{commit}}");
        git_str(&self.root, &["rev-parse", "--verify", "--quiet", &spec])
            .map(|s| s.trim().to_string())
    }

    pub fn merge_base(&self, a: &str, b: &str) -> Option<String> {
        git_str(&self.root, &["merge-base", a, b]).map(|s| s.trim().to_string())
    }

    /// Content of `rel` (relative to the scan root) at revision `rev`.
    pub fn show_file(&self, rev: &str, rel: &str) -> Option<String> {
        let spec = format!("{rev}:./{rel}");
        git_str(&self.root, &["show", &spec])
    }

    /// Lines added in the last `depth` commits touching `pathspecs`.
    pub fn added_lines(&self, depth: usize, pathspecs: &[&str]) -> Vec<AddedLine> {
        let n = depth.to_string();
        let mut args = vec![
            "log",
            "-p",
            "--relative",
            "--no-color",
            "--no-ext-diff",
            "--unified=0",
            "--format=format:AGENTGUARD-COMMIT %H",
            "-n",
            &n,
            "--",
        ];
        args.extend_from_slice(pathspecs);
        match git(&self.root, &args) {
            Some(out) => parse_log_patch(&String::from_utf8_lossy(&out)),
            None => Vec::new(),
        }
    }
}

/// An added (`+`) line in a historical commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddedLine {
    pub commit: String,
    pub path: String,
    pub line: usize,
    pub text: String,
}

/// Parse `git log -p --unified=0` output (with our commit marker format).
pub fn parse_log_patch(out: &str) -> Vec<AddedLine> {
    let mut res = Vec::new();
    let mut commit = String::new();
    let mut path: Option<String> = None;
    let mut new_line = 0usize;
    for l in out.lines() {
        if let Some(sha) = l.strip_prefix("AGENTGUARD-COMMIT ") {
            commit = sha.trim().to_string();
            path = None;
        } else if l.starts_with("diff --git ") {
            path = None;
        } else if let Some(p) = l.strip_prefix("+++ ") {
            path = if p == "/dev/null" {
                None
            } else {
                Some(p.strip_prefix("b/").unwrap_or(p).to_string())
            };
        } else if l.starts_with("--- ") && path.is_none() {
            // old side header; ignore
        } else if let Some(h) = l.strip_prefix("@@ ") {
            // @@ -a,b +c,d @@
            new_line = h
                .split_whitespace()
                .find(|t| t.starts_with('+'))
                .and_then(|t| t[1..].split(',').next())
                .and_then(|n| n.parse().ok())
                .unwrap_or(1);
        } else if let Some(text) = l.strip_prefix('+') {
            if let Some(p) = &path {
                res.push(AddedLine {
                    commit: commit.clone(),
                    path: p.clone(),
                    line: new_line.max(1),
                    text: text.to_string(),
                });
            }
            new_line += 1;
        }
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_patch() {
        let out = "AGENTGUARD-COMMIT abc123\ndiff --git a/.mcp.json b/.mcp.json\nnew file mode 100644\n--- /dev/null\n+++ b/.mcp.json\n@@ -0,0 +1,2 @@\n+{\n+  \"x\": 1\nAGENTGUARD-COMMIT def456\ndiff --git a/.env b/.env\n--- a/.env\n+++ b/.env\n@@ -3 +5,1 @@\n-old\n+new\n";
        let v = parse_log_patch(out);
        assert_eq!(v.len(), 3);
        assert_eq!(v[1].line, 2);
        assert_eq!(v[1].path, ".mcp.json");
        assert_eq!(
            v[2],
            AddedLine {
                commit: "def456".into(),
                path: ".env".into(),
                line: 5,
                text: "new".into()
            }
        );
    }
}
