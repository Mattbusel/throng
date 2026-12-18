//! Whole-identifier edits and read-only impact scans over a trusted Git worktree.
//! One pass finds all names. Only matched files enter the write plan.
use crate::repomap::Lang;
use anyhow::{bail, ensure, Context, Result};
use rayon::prelude::*;
use regex::Regex;
use serde::Serialize;
use std::{
    collections::{BTreeMap, HashSet},
    fs,
    io::Write,
    path::{Component, Path, PathBuf},
    process::Command,
};
use tempfile::NamedTempFile;

#[derive(Debug)]
pub struct Request {
    pub names: Vec<String>,
    pub extensions: Vec<String>,
    pub code_only: bool,
    pub impact: bool,
    pub apply: bool,
    pub expect: Option<usize>,
}

#[derive(Debug, Serialize)]
pub struct Hit {
    pub path: String,
    pub line: usize,
    pub count: usize,
    pub example: String,
    pub replacement: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct Report {
    pub scanned: usize,
    pub skipped: usize,
    pub matches: usize,
    pub files: Vec<Hit>,
    pub applied: bool,
}

struct Rules {
    pattern: Regex,
    map: BTreeMap<String, String>,
    code_only: bool,
}

fn ident(s: &str) -> bool {
    !s.is_empty() && !s.as_bytes()[0].is_ascii_digit() && s.bytes().all(|b| b == b'_' || b.is_ascii_alphanumeric())
}

impl Rules {
    fn new(req: &Request) -> Result<Self> {
        ensure!(!req.apply || !req.impact, "impact is read-only");
        ensure!((1..=128).contains(&req.names.len()), "give 1 to 128 names");
        let mut map = BTreeMap::new();
        for input in &req.names {
            let (old, new) = if req.impact {
                (input.as_str(), input.as_str())
            } else {
                let (a, b) = input.split_once('=').context("expected OldName=NewName")?;
                ensure!(a != b, "unchanged name: {a}");
                (a, b)
            };
            ensure!(ident(old) && ident(new), "expected ASCII identifiers, got {input:?}");
            ensure!(map.insert(old.to_owned(), new.to_owned()).is_none(), "duplicate source: {old}");
        }
        ensure!(map.values().collect::<HashSet<_>>().len() == map.len(), "duplicate destination name");
        let names = map.keys().map(String::as_str).collect::<Vec<_>>().join("|");
        let pattern = Regex::new(&format!(r"\b(?:{names})\b"))?;
        Ok(Self { pattern, map, code_only: req.code_only })
    }

    fn rewrite(&self, path: &str, text: &str) -> Result<Option<(usize, usize, String)>> {
        let mut hits = self.pattern.find_iter(text).peekable();
        if hits.peek().is_none() {
            return Ok(None);
        }
        // Parse candidate files only. Select identifier nodes, never a substring
        // of a comment, string, or a differently named identifier.
        let tree = if self.code_only {
            let lang = Lang::of_path(path).and_then(Lang::grammar).with_context(|| format!("no grammar for {path}"))?;
            let mut parser = tree_sitter::Parser::new();
            parser.set_language(&lang)?;
            let tree = parser.parse(text, None).context("parser cancelled")?;
            ensure!(!tree.root_node().has_error(), "parse error in {path}; refusing a partial syntax edit");
            Some(tree)
        } else {
            None
        };
        let (mut count, mut first, mut prev) = (0, 0, 0);
        let mut out = String::with_capacity(text.len());
        for m in hits {
            if let Some(t) = &tree {
                let Some(node) = t.root_node().descendant_for_byte_range(m.start(), m.end()) else { continue };
                if node.byte_range() != m.range() || !(node.kind() == "identifier" || node.kind().ends_with("_identifier")) {
                    continue;
                }
            }
            if count == 0 {
                first = m.start();
            }
            out.push_str(&text[prev..m.start()]);
            out.push_str(&self.map[m.as_str()]);
            prev = m.end();
            count += 1;
        }
        if count == 0 {
            return Ok(None);
        }
        out.push_str(&text[prev..]);
        Ok(Some((count, first, out)))
    }
}

fn paths(root: &Path, exts: &[String]) -> Result<Vec<String>> {
    ensure!(!exts.is_empty() && exts.iter().all(|e| !e.is_empty() && e.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')), "use file extensions such as rs,py");
    let mut git = Command::new("git");
    git.current_dir(root).args(["ls-files", "-z", "--cached", "--deduplicate", "--"]);
    for ext in exts {
        git.arg(format!("*.{ext}"));
    }
    let list = git.output().context("git ls-files failed")?;
    ensure!(list.status.success(), "git ls-files: {}", String::from_utf8_lossy(&list.stderr));
    let raw = std::str::from_utf8(&list.stdout).context("non-UTF-8 paths in file set")?;
    let mut dirs = HashSet::new();
    let mut last_dir = None;
    let mut result = Vec::new();
    for name in raw.split_terminator('\0') {
        let path = Path::new(name);
        ensure!(path.components().all(|p| matches!(p, Component::Normal(_))), "unsafe tracked path {name:?}");
        let parent = path.parent();
        if parent != last_dir {
            // A tracked directory may have been replaced by a symlink locally.
            for dir in path.ancestors().skip(1) {
                if dir.as_os_str().is_empty() || !dirs.insert(dir) {
                    break;
                }
            }
            last_dir = parent;
        }
        result.push(name.to_owned());
    }
    dirs.into_par_iter().try_for_each(|dir| -> Result<()> {
        ensure!(root.join(dir).symlink_metadata()?.is_dir(), "not a normal directory: {dir:?}");
        Ok(())
    })?;
    Ok(result)
}

struct Pending {
    hit: Hit,
    path: PathBuf,
    before: String,
    after: String,
}

enum Scan {
    Skip,
    Miss,
    Found(Pending),
}

fn sample(line: &str) -> String {
    crate::redact::redact(line.trim()).chars().take(220).collect()
}

fn scan(root: &Path, name: &str, rules: &Rules, impact: bool) -> Result<Scan> {
    if crate::guard::is_secret_path(name) {
        return Ok(Scan::Skip);
    }
    let path = root.join(name);
    let meta = path.symlink_metadata()?;
    if !meta.is_file() || meta.len() > 32 * 1024 * 1024 {
        return Ok(Scan::Skip);
    }
    let bytes = fs::read(&path)?;
    if bytes.contains(&0) {
        return Ok(Scan::Skip);
    }
    let Ok(before) = String::from_utf8(bytes) else { return Ok(Scan::Skip) };
    let Some((count, first, after)) = rules.rewrite(name, &before)? else { return Ok(Scan::Miss) };
    let line = before.as_bytes()[..first].iter().filter(|&&b| b == b'\n').count() + 1;
    let start = before[..first].rfind('\n').map_or(0, |n| n + 1);
    let example = sample(before[start..].split('\n').next().unwrap_or_default());
    let replacement = (!impact).then(|| sample(after[start..].split('\n').next().unwrap_or_default()));
    Ok(Scan::Found(Pending { hit: Hit { path: name.to_owned(), line, count, example, replacement }, path, before, after }))
}

fn stage(path: &Path, data: &str) -> Result<NamedTempFile> {
    let meta = path.symlink_metadata()?;
    ensure!(meta.is_file() && !meta.permissions().readonly(), "not a writable file: {path:?}");
    let mut tmp = NamedTempFile::new_in(path.parent().context("missing parent")?)?;
    tmp.write_all(data.as_bytes())?;
    tmp.as_file().set_permissions(meta.permissions())?;
    Ok(tmp)
}

fn unchanged(item: &Pending, expected: &str) -> Result<()> {
    ensure!(item.path.symlink_metadata()?.is_file() && fs::read(&item.path)? == expected.as_bytes(), "file changed during edit: {:?}", item.path);
    Ok(())
}

fn apply(plan: &[Pending]) -> Result<()> {
    // Close staged files promptly. No open descriptor per match. All content is
    // prepared before publication and each replacement is atomic per file.
    let staged: Vec<_> = plan.par_iter().map(|p| Ok(stage(&p.path, &p.after)?.into_temp_path())).collect::<Result<_>>()?;

    let published: Vec<Result<()>> = plan
        .par_iter()
        .zip(staged.into_par_iter())
        .map(|(p, tmp)| {
            unchanged(p, &p.before)?;
            tmp.persist(&p.path).with_context(|| format!("publishing {:?}", p.path))?;
            Ok(())
        })
        .collect();
    if let Some(error) = published.iter().find_map(|result| result.as_ref().err()) {
        let mut conflicts = Vec::new();
        for (previous, result) in plan.iter().zip(&published) {
            if result.is_err() {
                continue;
            }
            let restore = unchanged(previous, &previous.after).and_then(|_| {
                stage(&previous.path, &previous.before)?.persist(&previous.path)?;
                Ok(())
            });
            if restore.is_err() {
                conflicts.push(&previous.path);
            }
        }
        bail!("publish failed: {error}; rollback conflicts: {conflicts:?}");
    }
    Ok(())
}

pub fn run(root: &Path, req: &Request) -> Result<Report> {
    let rules = Rules::new(req)?;
    let paths = paths(root, &req.extensions)?;
    let scanned = paths.len();
    let results: Vec<Scan> = paths.par_iter().map(|name| scan(root, name, &rules, req.impact).with_context(|| format!("scanning {name:?}"))).collect::<Result<_>>()?;
    let skipped = results.iter().filter(|s| matches!(s, Scan::Skip)).count();
    let plan: Vec<_> = results.into_iter().filter_map(|s| if let Scan::Found(p) = s { Some(p) } else { None }).collect();
    let matches = plan.iter().map(|p| p.hit.count).sum();
    if let Some(expected) = req.expect {
        ensure!(matches == expected, "expected {expected} matches, found {matches}; no writes");
    }
    if req.apply {
        apply(&plan)?;
    }
    Ok(Report { scanned, skipped, matches, files: plan.into_iter().map(|p| p.hit).collect(), applied: req.apply })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;
    fn request(names: &[&str]) -> Request {
        Request { names: names.iter().map(|s| s.to_string()).collect(), extensions: vec!["rs".into()], code_only: false, impact: false, apply: false, expect: None }
    }
    fn repo() -> tempfile::TempDir {
        let dir = tempdir().unwrap();
        let root = dir.path();
        assert!(Command::new("git").current_dir(root).args(["init", "-q"]).status().unwrap().success());
        fs::write(root.join("a.rs"), "fn Old() {}\n").unwrap();
        fs::write(root.join("b file.rs"), "fn f() { Old(); }\n").unwrap();
        fs::write(root.join("binary.rs"), b"Old\0").unwrap();
        assert!(Command::new("git").current_dir(root).args(["-c", "core.autocrlf=false", "add", "-f", "."]).status().unwrap().success());
        fs::write(root.join("untracked.rs"), "Old").unwrap();
        dir
    }
    #[test]
    fn swap_preserves_boundaries_and_line_endings() {
        let r = Rules::new(&request(&["Foo=Bar", "Bar=Foo"])).unwrap();
        assert_eq!(r.rewrite("p.rs", "Foo Foo2 Bar Foo_b éFoo\r\n").unwrap().unwrap().2, "Bar Foo2 Foo Foo_b éFoo\r\n");
    }
    #[test]
    fn preview_impact_and_guarded_apply() {
        let dir = repo();
        let p = dir.path();
        let mut q = request(&["Old=New"]);
        let preview = run(p, &q).unwrap();
        assert_eq!((preview.scanned, preview.skipped, preview.matches, preview.files.len()), (3, 1, 2, 2));
        assert!(!preview.applied);
        q.apply = true;
        q.expect = Some(3);
        assert!(run(p, &q).is_err());
        assert_eq!(fs::read_to_string(p.join("a.rs")).unwrap(), "fn Old() {}\n");
        q.expect = Some(2);
        assert!(run(p, &q).unwrap().applied);
        assert_eq!(fs::read_to_string(p.join("b file.rs")).unwrap(), "fn f() { New(); }\n");
        assert_eq!(fs::read_to_string(p.join("untracked.rs")).unwrap(), "Old");
        let mut imp = request(&["New"]);
        imp.impact = true;
        assert_eq!(run(p, &imp).unwrap().matches, 2);
        imp.apply = true;
        assert!(run(p, &imp).is_err());
    }
    #[test]
    fn syntax_skips_strings_and_comments_and_respects_types() {
        let mut q = request(&["Old=New"]);
        q.code_only = true;
        let r = Rules::new(&q).unwrap();
        let s = "struct Old; // Old\nfn f(){ let _ = \"Old\"; let _ = Old; }";
        let (n, _, out) = r.rewrite("x.rs", s).unwrap().unwrap();
        assert_eq!(n, 2);
        assert_eq!(out, "struct New; // Old\nfn f(){ let _ = \"Old\"; let _ = New; }");
        assert!(r.rewrite("x.rs", "fn Old( {").is_err());
    }
    #[test]
    fn reject_ambiguous_rules() {
        for edits in [vec!["A=A"], vec!["A=B", "A=C"], vec!["A=C", "B=C"], vec!["a.b=c"], vec!["A=3b"], vec!["a"]] {
            assert!(Rules::new(&request(&edits)).is_err());
        }
    }
    #[test]
    fn stale_input_preserved_and_peers_restored() {
        let dir = repo();
        let mut plan = Vec::new();
        let rules = Rules::new(&request(&["Old=New"])).unwrap();
        for name in ["a.rs", "b file.rs"] {
            if let Scan::Found(p) = scan(dir.path(), name, &rules, false).unwrap() {
                plan.push(p);
            }
        }
        fs::write(&plan[1].path, "external edit").unwrap();
        assert!(apply(&plan).is_err());
        assert_eq!(fs::read_to_string(&plan[1].path).unwrap(), "external edit");
        assert_eq!(fs::read_to_string(&plan[0].path).unwrap(), plan[0].before);
    }
    #[cfg(unix)]
    #[test]
    fn skip_symlinks_and_reject_swapped_parent() {
        use std::os::unix::fs::symlink;
        let dir = repo();
        let p = dir.path();
        let other = tempdir().unwrap();
        fs::write(other.path().join("outside.rs"), "Old").unwrap();
        fs::remove_file(p.join("a.rs")).unwrap();
        symlink(other.path().join("outside.rs"), p.join("a.rs")).unwrap();
        let mut q = request(&["Old=New"]);
        q.apply = true;
        assert_eq!(run(p, &q).unwrap().matches, 1);
        fs::create_dir(p.join("folder")).unwrap();
        let f = p.join("folder/outside.rs");
        fs::write(&f, "Old").unwrap();
        assert!(Command::new("git").current_dir(p).args(["add", "-f", "folder"]).status().unwrap().success());
        fs::remove_file(f).unwrap();
        fs::remove_dir(p.join("folder")).unwrap();
        symlink(other.path(), p.join("folder")).unwrap();
        assert!(run(p, &q).is_err());
        assert_eq!(fs::read_to_string(other.path().join("outside.rs")).unwrap(), "Old");
    }
}
