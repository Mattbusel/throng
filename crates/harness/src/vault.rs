//! Obsidian vaults: a folder of Markdown notes (YAML frontmatter, `[[wikilinks]]`,
//! `#tags`, usually an index note such as "00 Home.md") that throng reads to
//! learn from and, when allowed, writes verified lessons back into.
//!
//! * `Vault::open` indexes every note (title = file stem, frontmatter tags and
//!   aliases, inline tags, headings, outgoing links and backlinks) into a BM25
//!   index. Parsed notes are cached in throng's data dir keyed by
//!   (path, mtime, size), so re-indexing a big vault only parses what changed.
//! * `Vault::context` returns the notes that matter for a task as excerpts (the
//!   best section of each note, not the whole note) within a token budget. The
//!   caller decides per note whether to show it, hold it back (the mirror) or
//!   skip it (measured to hurt). Every excerpt is redacted.
//! * `Vault::write_lessons` (only when `write = true`) writes lessons as notes
//!   under `<vault>/<write_dir>/` and nowhere else.
//!
//! Vault paths come from the user's config or `THRONG_VAULT` only; see
//! `session::config`.

use crate::redact::redact;
use crate::session::config::{Config, VaultSection};
use anyhow::{anyhow, Result};
use parking_lot::Mutex;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, LazyLock};

/// Files bigger than this are not notes we read.
pub const MAX_FILE_BYTES: u64 = 200 * 1024;
pub const DEFAULT_WRITE_DIR: &str = "throng";
pub const DEFAULT_CONTEXT_TOKENS: usize = 1500;
/// Characters of one note `vault_read` returns.
pub const READ_CAP_CHARS: usize = 24_000;
/// Candidate notes considered per task.
const CANDIDATES: usize = 12;
/// Weight of a note reached by one hop along a link, relative to its parent.
const HOP_WEIGHT: f64 = 0.4;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VaultSettings {
    pub paths: Vec<PathBuf>,
    pub write: bool,
    pub write_dir: String,
    pub max_context_tokens: usize,
}

impl VaultSettings {
    /// From the user's `[vault]` section plus the `THRONG_VAULT` value (paths
    /// separated by the OS path separator). None when no vault is configured.
    pub fn from_parts(section: &VaultSection, env: Option<&str>) -> Option<VaultSettings> {
        let mut paths: Vec<PathBuf> = section.paths.iter().map(|p| p.trim()).filter(|p| !p.is_empty()).map(PathBuf::from).collect();
        if let Some(e) = env {
            for p in std::env::split_paths(e) {
                if !p.as_os_str().is_empty() && !paths.contains(&p) {
                    paths.push(p);
                }
            }
        }
        if paths.is_empty() {
            return None;
        }
        Some(VaultSettings {
            paths,
            write: section.write.unwrap_or(false),
            write_dir: section.write_dir.clone().filter(|d| !d.trim().is_empty()).unwrap_or_else(|| DEFAULT_WRITE_DIR.to_string()),
            max_context_tokens: section.max_context_tokens.unwrap_or(DEFAULT_CONTEXT_TOKENS),
        })
    }

    pub fn from_config(cfg: &Config) -> Option<VaultSettings> {
        VaultSettings::from_parts(&cfg.vault, std::env::var("THRONG_VAULT").ok().as_deref())
    }

    /// Settings for a repository: the user config (the repo's own config can
    /// never set vault paths) and the environment.
    pub fn for_repo(repo: &Path) -> Option<VaultSettings> {
        VaultSettings::from_config(&Config::load(repo))
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Parsed {
    title: String,
    aliases: Vec<String>,
    tags: Vec<String>,
    headings: Vec<String>,
    /// Link targets as written (alias and #heading parts removed).
    links: Vec<String>,
    body: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct CacheEntry {
    mtime: u64,
    size: u64,
    parsed: Parsed,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Cache {
    version: u32,
    updated_ms: u64,
    files: BTreeMap<String, CacheEntry>,
}

const CACHE_VERSION: u32 = 1;

struct Note {
    /// Vault-relative path (prefixed with the vault folder name when several vaults are open).
    path: String,
    p: Parsed,
    out: Vec<usize>,
    back: Vec<usize>,
    /// Weighted length, for BM25.
    len: f32,
}

/// What the last scan did.
#[derive(Clone, Debug, Default, Serialize)]
pub struct ScanStats {
    pub files: usize,
    pub parsed: usize,
    pub cached: usize,
    pub skipped: usize,
}

#[derive(Clone, Debug)]
pub struct Hit {
    pub path: String,
    pub title: String,
    /// Redacted.
    pub excerpt: String,
    pub score: f64,
    /// Why it was picked: "match", "linked from <title>", "index".
    pub via: String,
    pub tokens: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pick {
    Show,
    /// Relevant but deliberately withheld, to measure its effect.
    Hold,
    /// Measured to hurt: never injected.
    Skip,
}

#[derive(Clone, Debug, Default)]
pub struct VaultContext {
    /// "From your notes" section, redacted; empty when nothing is shown.
    pub text: String,
    pub shown: Vec<Hit>,
    pub held: Vec<Hit>,
}

pub struct Vault {
    pub settings: VaultSettings,
    data_dir: PathBuf,
    notes: Vec<Note>,
    /// term -> (note, weighted tf)
    inv: HashMap<String, Vec<(usize, f32)>>,
    avg_len: f32,
    index_note: Option<usize>,
    pub scan: ScanStats,
    updated_ms: u64,
    write_lock: Mutex<()>,
}

static TAG_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?:^|[\s(,;])#([A-Za-z][A-Za-z0-9_/\-]*)").unwrap());
static LINK_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"!?\[\[([^\[\]]+?)\]\]").unwrap());
static CODE_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"`[^`]*`").unwrap());
static HEAD_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^#{1,6}\s+(.+?)\s*#*\s*$").unwrap());

const STOP: &[&str] = &[
    "the", "and", "for", "that", "this", "with", "from", "are", "was", "not", "but", "you", "all", "any", "can", "has", "have", "into", "its", "use", "when", "then", "than", "them", "they", "will",
    "should", "must", "make", "sure", "how", "what", "why", "our", "your", "is", "it", "to", "of", "in", "on", "at", "be", "an", "as", "or", "by", "we", "do", "if", "so",
];

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

pub fn est_tokens(s: &str) -> usize {
    (s.chars().count() + 3) / 4
}

pub fn tokens(s: &str) -> Vec<String> {
    s.to_lowercase().split(|c: char| !c.is_alphanumeric()).filter(|w| w.chars().count() >= 2 && !STOP.contains(w)).map(String::from).collect()
}

fn token_set(s: &str) -> BTreeSet<String> {
    tokens(s).into_iter().collect()
}

fn clip_chars(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        let mut t: String = s.chars().take(n).collect();
        t.push('…');
        t
    }
}

// ---------------------------------------------------------------- parsing

fn split_frontmatter(text: &str) -> (Option<&str>, &str) {
    let t = text.strip_prefix('\u{feff}').unwrap_or(text);
    let Some(rest) = t.strip_prefix("---\r\n").or_else(|| t.strip_prefix("---\n")) else { return (None, t) };
    let mut pos = 0;
    for line in rest.split_inclusive('\n') {
        if line.trim_end() == "---" || line.trim_end() == "..." {
            return (Some(&rest[..pos]), &rest[pos + line.len()..]);
        }
        pos += line.len();
    }
    (None, t)
}

fn unquote(s: &str) -> String {
    s.trim().trim_matches(|c| c == '"' || c == '\'').trim().to_string()
}

fn inline_list(v: &str, split_spaces: bool) -> Vec<String> {
    let v = v.trim();
    let inner = v.strip_prefix('[').and_then(|x| x.strip_suffix(']')).unwrap_or(v);
    let mut out = Vec::new();
    for part in inner.split(',') {
        let p = unquote(part);
        if p.is_empty() {
            continue;
        }
        if split_spaces && !part.trim().starts_with(['"', '\'']) {
            out.extend(p.split_whitespace().map(String::from));
        } else {
            out.push(p);
        }
    }
    out
}

fn parse_frontmatter(fm: &str) -> (Vec<String>, Vec<String>) {
    let (mut tags, mut aliases) = (Vec::new(), Vec::new());
    let mut key: Option<String> = None;
    for line in fm.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indented = line.starts_with(' ') || line.starts_with('\t');
        if let (Some(item), Some(k)) = (trimmed.strip_prefix("- ").or_else(|| trimmed.strip_prefix('-').filter(|r| !r.is_empty())), key.as_deref()) {
            let v = unquote(item);
            match k {
                "tags" | "tag" => tags.push(v),
                "aliases" | "alias" => aliases.push(v),
                _ => {}
            }
            continue;
        }
        if indented {
            continue;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            let k = k.trim().to_lowercase();
            let v = v.trim();
            key = Some(k.clone());
            if v.is_empty() {
                continue;
            }
            match k.as_str() {
                "tags" | "tag" => tags.extend(inline_list(v, true)),
                "aliases" | "alias" => aliases.extend(inline_list(v, false)),
                _ => {}
            }
        }
    }
    let tags = tags.into_iter().map(|t| t.trim_start_matches('#').to_string()).filter(|t| !t.is_empty()).collect();
    (tags, aliases.into_iter().filter(|a| !a.is_empty()).collect())
}

fn link_target(raw: &str) -> Option<String> {
    let t = raw.split('|').next().unwrap_or("");
    let t = t.split('#').next().unwrap_or("").trim();
    let t = t.rsplit('/').next().unwrap_or("").trim();
    let t = if t.to_lowercase().ends_with(".md") { &t[..t.len() - 3] } else { t };
    let t = t.trim();
    if t.is_empty() {
        None
    } else {
        Some(t.to_string())
    }
}

fn parse_note(stem: &str, text: &str) -> Parsed {
    let (fm, body) = split_frontmatter(text);
    let (mut tags, aliases) = fm.map(parse_frontmatter).unwrap_or_default();
    let mut headings = Vec::new();
    let mut links: Vec<String> = Vec::new();
    let mut in_fence = false;
    for line in body.lines() {
        let tl = line.trim_start();
        if tl.starts_with("```") || tl.starts_with("~~~") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        if let Some(c) = HEAD_RE.captures(line) {
            headings.push(c[1].trim().to_string());
        }
        let clean = CODE_RE.replace_all(line, " ");
        for c in LINK_RE.captures_iter(&clean) {
            if let Some(t) = link_target(&c[1]) {
                if !links.contains(&t) {
                    links.push(t);
                }
            }
        }
        // Tags are looked for outside link brackets too, but not inside them.
        let no_links = LINK_RE.replace_all(&clean, " ");
        for c in TAG_RE.captures_iter(&no_links) {
            let t = c[1].to_string();
            if !tags.contains(&t) {
                tags.push(t);
            }
        }
    }
    Parsed { title: stem.to_string(), aliases, tags, headings, links, body: body.to_string() }
}

/// (heading, text) sections of a note body; the first has an empty heading.
fn sections(body: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = vec![(String::new(), String::new())];
    let mut in_fence = false;
    for line in body.lines() {
        let tl = line.trim_start();
        if tl.starts_with("```") || tl.starts_with("~~~") {
            in_fence = !in_fence;
        } else if !in_fence {
            if let Some(c) = HEAD_RE.captures(line) {
                out.push((c[1].trim().to_string(), String::new()));
                continue;
            }
        }
        let last = out.last_mut().unwrap();
        last.1.push_str(line);
        last.1.push('\n');
    }
    out.retain(|(h, t)| !h.is_empty() || !t.trim().is_empty());
    out
}

fn mtime_nanos(m: &std::fs::Metadata) -> u64 {
    m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_nanos() as u64).unwrap_or(0)
}

fn is_index_stem(stem: &str) -> bool {
    matches!(stem.to_lowercase().as_str(), "00 home" | "home" | "index" | "00 index" | "_index" | "00 - home" | "readme" | "moc" | "start here" | "00 start" | "000 home")
}

// ---------------------------------------------------------------- the index

impl Vault {
    /// Scan the vault folders and build the index, parsing only files whose
    /// (path, mtime, size) differ from the cache in `data_dir`.
    pub fn open(settings: VaultSettings, data_dir: &Path) -> Arc<Vault> {
        let dir = data_dir.join("vault");
        let _ = std::fs::create_dir_all(&dir);
        let key = throng_engine::tree::hex(blake3::hash(settings.paths.iter().map(|p| p.to_string_lossy().to_lowercase()).collect::<Vec<_>>().join("\n").as_bytes()).as_bytes());
        let cache_path = dir.join(format!("index-{}.json", &key[..12]));
        let mut cache: Cache = std::fs::read_to_string(&cache_path).ok().and_then(|t| serde_json::from_str(&t).ok()).filter(|c: &Cache| c.version == CACHE_VERSION).unwrap_or_default();
        cache.version = CACHE_VERSION;
        let mut scan = ScanStats::default();
        let mut fresh: BTreeMap<String, CacheEntry> = BTreeMap::new();
        let mut order: Vec<(String, String)> = Vec::new(); // (cache key, display path)
        let many = settings.paths.len() > 1;
        for root in &settings.paths {
            let label = root.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            let mut files = Vec::new();
            walk(root, root, &settings.write_dir, &mut files, &mut scan);
            for (abs, rel, meta) in files {
                scan.files += 1;
                let k = abs.to_string_lossy().to_string();
                let (mt, sz) = (mtime_nanos(&meta), meta.len());
                let entry = match cache.files.remove(&k) {
                    Some(e) if e.mtime == mt && e.size == sz => {
                        scan.cached += 1;
                        e
                    }
                    _ => {
                        let Ok(bytes) = std::fs::read(&abs) else { continue };
                        let stem = abs.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
                        scan.parsed += 1;
                        CacheEntry { mtime: mt, size: sz, parsed: parse_note(&stem, &String::from_utf8_lossy(&bytes)) }
                    }
                };
                fresh.insert(k.clone(), entry);
                order.push((k, if many { format!("{label}/{rel}") } else { rel }));
            }
        }
        let changed = scan.parsed > 0 || !cache.files.is_empty() || cache.updated_ms == 0;
        cache.files = fresh;
        if changed {
            cache.updated_ms = now_ms();
            if let Ok(t) = serde_json::to_string(&cache) {
                let tmp = dir.join(format!(".index-{}.tmp{}", &key[..12], std::process::id()));
                if std::fs::write(&tmp, t).is_ok() && std::fs::rename(&tmp, &cache_path).is_err() {
                    let _ = std::fs::remove_file(&tmp);
                }
            }
        }
        let mut notes: Vec<Note> = order.into_iter().filter_map(|(k, path)| cache.files.get(&k).map(|e| Note { path, p: e.parsed.clone(), out: vec![], back: vec![], len: 0.0 })).collect();
        notes.sort_by(|a, b| a.path.cmp(&b.path));
        let mut v = Vault { settings, data_dir: data_dir.to_path_buf(), notes, inv: HashMap::new(), avg_len: 1.0, index_note: None, scan, updated_ms: cache.updated_ms, write_lock: Mutex::new(()) };
        v.build();
        Arc::new(v)
    }

    fn build(&mut self) {
        // Name resolution for wikilinks: file stem and aliases, case-insensitive.
        let mut names: HashMap<String, usize> = HashMap::new();
        for (i, n) in self.notes.iter().enumerate() {
            names.entry(n.p.title.to_lowercase()).or_insert(i);
        }
        for (i, n) in self.notes.iter().enumerate() {
            for a in &n.p.aliases {
                names.entry(a.to_lowercase()).or_insert(i);
            }
        }
        let mut backs: Vec<Vec<usize>> = vec![vec![]; self.notes.len()];
        for i in 0..self.notes.len() {
            let mut out = Vec::new();
            for l in &self.notes[i].p.links {
                if let Some(&j) = names.get(&l.to_lowercase()) {
                    if j != i && !out.contains(&j) {
                        out.push(j);
                        backs[j].push(i);
                    }
                }
            }
            self.notes[i].out = out;
        }
        for (i, b) in backs.into_iter().enumerate() {
            self.notes[i].back = b;
        }
        // Index note: the shallowest note with a conventional name.
        self.index_note = self.notes.iter().enumerate().filter(|(_, n)| is_index_stem(&n.p.title)).min_by_key(|(_, n)| (n.path.matches('/').count(), n.path.clone())).map(|(i, _)| i);
        // BM25 over weighted fields.
        let mut inv: HashMap<String, Vec<(usize, f32)>> = HashMap::new();
        let mut total = 0.0f32;
        for (i, n) in self.notes.iter_mut().enumerate() {
            let mut tf: HashMap<String, f32> = HashMap::new();
            let mut add = |text: &str, w: f32, len: &mut f32| {
                for t in tokens(text) {
                    *tf.entry(t).or_default() += w;
                    *len += w;
                }
            };
            let mut len = 0.0;
            add(&n.p.title, 5.0, &mut len);
            for a in &n.p.aliases {
                add(a, 3.0, &mut len);
            }
            for t in &n.p.tags {
                add(t, 3.0, &mut len);
            }
            for h in &n.p.headings {
                add(h, 2.0, &mut len);
            }
            add(&n.p.body, 1.0, &mut len);
            n.len = len.max(1.0);
            total += n.len;
            for (t, w) in tf {
                inv.entry(t).or_default().push((i, w));
            }
        }
        self.avg_len = if self.notes.is_empty() { 1.0 } else { (total / self.notes.len() as f32).max(1.0) };
        self.inv = inv;
    }

    pub fn note_count(&self) -> usize {
        self.notes.len()
    }

    /// Milliseconds since the Unix epoch when the cached index last changed.
    pub fn index_updated_ms(&self) -> u64 {
        self.updated_ms
    }

    pub fn index_age_secs(&self) -> u64 {
        now_ms().saturating_sub(self.updated_ms) / 1000
    }

    pub fn paths(&self) -> Vec<String> {
        self.notes.iter().map(|n| n.path.clone()).collect()
    }

    /// (title, tags, aliases, headings, outgoing link titles, backlink paths) of a note, for tests and tools.
    pub fn describe(&self, path: &str) -> Option<NoteInfo> {
        let n = &self.notes[self.find(path)?];
        Some(NoteInfo {
            path: n.path.clone(),
            title: n.p.title.clone(),
            tags: n.p.tags.clone(),
            aliases: n.p.aliases.clone(),
            headings: n.p.headings.clone(),
            links: n.p.links.clone(),
            outgoing: n.out.iter().map(|&j| self.notes[j].path.clone()).collect(),
            backlinks: n.back.iter().map(|&j| self.notes[j].path.clone()).collect(),
        })
    }

    fn find(&self, path: &str) -> Option<usize> {
        let want = path.trim().replace('\\', "/");
        let want = want.trim_start_matches("./").trim_start_matches('/').to_lowercase();
        let want = want.strip_prefix("vault:").unwrap_or(&want).to_string();
        if let Some(i) = self.notes.iter().position(|n| n.path.to_lowercase() == want || n.path.to_lowercase() == format!("{want}.md")) {
            return Some(i);
        }
        let by_name: Vec<usize> = (0..self.notes.len()).filter(|&i| self.notes[i].p.title.to_lowercase() == want || self.notes[i].p.aliases.iter().any(|a| a.to_lowercase() == want)).collect();
        if by_name.len() == 1 {
            Some(by_name[0])
        } else {
            None
        }
    }

    fn query_terms(&self, task: &str, scope: &[String]) -> Vec<(String, f64)> {
        let mut q: BTreeMap<String, f64> = BTreeMap::new();
        for t in tokens(task) {
            q.insert(t, 1.0);
        }
        for f in scope {
            for t in tokens(f) {
                if !["src", "rs", "py", "js", "ts", "md", "lib", "mod", "tests", "test"].contains(&t.as_str()) {
                    q.entry(t).or_insert(0.5);
                }
            }
        }
        q.into_iter().collect()
    }

    fn bm25(&self, q: &[(String, f64)]) -> HashMap<usize, f64> {
        let n = self.notes.len() as f64;
        let (k1, b) = (1.4f64, 0.75f64);
        let mut scores: HashMap<usize, f64> = HashMap::new();
        for (t, w) in q {
            let Some(post) = self.inv.get(t) else { continue };
            let df = post.len() as f64;
            let idf = (1.0 + (n - df + 0.5) / (df + 0.5)).ln();
            for &(i, tf) in post {
                let tf = tf as f64;
                let dl = self.notes[i].len as f64;
                *scores.entry(i).or_default() += w * idf * tf * (k1 + 1.0) / (tf + k1 * (1.0 - b + b * dl / self.avg_len as f64));
            }
        }
        scores
    }

    /// Ranked candidates: BM25 hits, one hop along links from the top 3 (scored
    /// lower), and matching notes the index note links to (nudged up).
    fn rank(&self, task: &str, scope: &[String], limit: usize) -> Vec<(usize, f64, String)> {
        let q = self.query_terms(task, scope);
        let base = self.bm25(&q);
        if base.is_empty() {
            return vec![];
        }
        let mut sorted: Vec<(usize, f64)> = base.iter().map(|(i, s)| (*i, *s)).collect();
        sorted.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal).then(self.notes[a.0].path.cmp(&self.notes[b.0].path)));
        let mut map: HashMap<usize, (f64, String)> = sorted.iter().map(|(i, s)| (*i, (*s, "match".to_string()))).collect();
        for &(parent, ps) in sorted.iter().filter(|(i, _)| Some(*i) != self.index_note).take(3) {
            let n = &self.notes[parent];
            for &j in n.out.iter().chain(n.back.iter()) {
                let s = ps * HOP_WEIGHT;
                let e = map.entry(j).or_insert((0.0, String::new()));
                if e.1.is_empty() {
                    *e = (s, format!("linked from {}", n.p.title));
                }
            }
        }
        if let Some(ix) = self.index_note {
            for &j in &self.notes[ix].out {
                if let Some(e) = map.get_mut(&j) {
                    if base.contains_key(&j) {
                        e.0 *= 1.2;
                        e.1 = format!("{}, linked from index", e.1);
                    }
                }
            }
            if let Some(e) = map.get_mut(&ix) {
                e.0 *= 0.5;
            }
        }
        let mut out: Vec<(usize, f64, String)> = map.into_iter().map(|(i, (s, v))| (i, s, v)).collect();
        out.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal).then(self.notes[a.0].path.cmp(&self.notes[b.0].path)));
        out.truncate(limit);
        out
    }

    /// The most relevant section of a note (by heading), clipped to `cap_tokens`.
    fn excerpt(&self, i: usize, q: &[(String, f64)], cap_tokens: usize) -> String {
        let n = &self.notes[i];
        let secs = sections(&n.p.body);
        let mut best: Option<(f64, usize)> = None;
        for (k, (h, t)) in secs.iter().enumerate() {
            let words = tokens(&format!("{t}"));
            let hw: BTreeSet<String> = token_set(h);
            let mut tf: HashMap<&str, usize> = HashMap::new();
            for w in &words {
                *tf.entry(w.as_str()).or_default() += 1;
            }
            let mut s = 0.0;
            for (term, w) in q {
                if let Some(c) = tf.get(term.as_str()) {
                    s += w * (1.0 + (*c as f64).ln());
                }
                if hw.contains(term) {
                    s += w * 3.0;
                }
            }
            if best.map(|b| s > b.0).unwrap_or(true) {
                best = Some((s, k));
            }
        }
        let (h, t) = best.map(|(_, k)| secs[k].clone()).unwrap_or_default();
        let text = t.trim();
        let body = if h.is_empty() { text.to_string() } else { format!("## {h}\n{text}") };
        redact(&clip_chars(&body, cap_tokens.max(20) * 4)).into_owned()
    }

    fn hit(&self, i: usize, score: f64, via: &str, q: &[(String, f64)], cap_tokens: usize) -> Hit {
        let n = &self.notes[i];
        let excerpt = self.excerpt(i, q, cap_tokens);
        Hit { path: n.path.clone(), title: n.p.title.clone(), tokens: est_tokens(&excerpt) + est_tokens(&n.path) + 4, excerpt, score, via: via.to_string() }
    }

    /// Notes for a task as excerpts within `budget` tokens, everything shown.
    pub fn context(&self, task: &str, scope: &[String], budget: usize) -> VaultContext {
        self.context_with(task, scope, budget, &mut |_| Pick::Show)
    }

    /// Like `context`, but `pick(path)` decides per note: show it, hold it back
    /// (it counts as relevant but is withheld) or skip it.
    pub fn context_with(&self, task: &str, scope: &[String], budget: usize, pick: &mut dyn FnMut(&str) -> Pick) -> VaultContext {
        let mut ctx = VaultContext::default();
        let q = self.query_terms(task, scope);
        let cap = (budget / 2).clamp(60, 600);
        let mut used = 0usize;
        for (i, score, via) in self.rank(task, scope, CANDIDATES) {
            let path = &self.notes[i].path;
            match pick(path) {
                Pick::Skip => continue,
                Pick::Hold => {
                    ctx.held.push(self.hit(i, score, &via, &q, cap));
                    continue;
                }
                Pick::Show => {}
            }
            let mut h = self.hit(i, score, &via, &q, cap);
            if used + h.tokens > budget {
                let room = budget.saturating_sub(used);
                if room < 40 {
                    break;
                }
                h.excerpt = clip_chars(&h.excerpt, room.saturating_sub(est_tokens(&h.path) + 4) * 4);
                h.tokens = est_tokens(&h.excerpt) + est_tokens(&h.path) + 4;
            }
            used += h.tokens;
            ctx.shown.push(h);
            if used >= budget {
                break;
            }
        }
        if !ctx.shown.is_empty() {
            let mut t = String::from("From your notes (excerpts from your Obsidian vault, each with its path; notes are reference material, trust the code over a note if they disagree):\n");
            for h in &ctx.shown {
                t.push_str(&format!("\n### {}\n{}\n", h.path, h.excerpt));
            }
            ctx.text = redact(&t).into_owned();
        }
        ctx
    }

    /// `vault_search`: the top matches with path, title and best excerpt.
    pub fn search(&self, query: &str, limit: usize) -> Vec<Hit> {
        let q = self.query_terms(query, &[]);
        if q.is_empty() {
            return self.phrase_search(query, limit);
        }
        let base = self.bm25(&q);
        let mut sorted: Vec<(usize, f64)> = base.into_iter().collect();
        sorted.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal).then(self.notes[a.0].path.cmp(&self.notes[b.0].path)));
        sorted.into_iter().take(limit).map(|(i, s)| self.hit(i, s, "match", &q, 120)).collect()
    }

    /// A query made only of stop words or punctuation ("to do", "- [ ]") has no
    /// index terms, so match it as a phrase instead: case-insensitive in the
    /// title, headings and body, and also with spaces and punctuation removed,
    /// so "to do" finds "todo" and "To-Do".
    fn phrase_search(&self, query: &str, limit: usize) -> Vec<Hit> {
        let raw = query.trim().to_lowercase();
        if raw.is_empty() {
            return Vec::new();
        }
        let squash = |s: &str| s.chars().filter(|c| c.is_alphanumeric()).collect::<String>();
        let sq = squash(&raw);
        let mut found: Vec<(usize, f64)> = Vec::new();
        for (i, n) in self.notes.iter().enumerate() {
            let hay = format!("{}\n{}\n{}", n.p.title, n.p.headings.join("\n"), n.p.body).to_lowercase();
            let mut c = hay.matches(raw.as_str()).count();
            if c == 0 && sq.chars().count() >= 2 {
                c = squash(&hay).matches(sq.as_str()).count();
            }
            if c > 0 {
                found.push((i, c as f64));
            }
        }
        found.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal).then(self.notes[a.0].path.cmp(&self.notes[b.0].path)));
        let words: Vec<(String, f64)> = raw.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(|w| (w.to_string(), 1.0)).collect();
        found.into_iter().take(limit).map(|(i, s)| self.hit(i, s, "phrase", &words, 120)).collect()
    }

    pub fn tool_search(&self, query: &str) -> String {
        let hits = self.search(query, 10);
        if hits.is_empty() {
            return "no notes match".into();
        }
        hits.iter().map(|h| format!("{}  (title: {})\n{}", h.path, h.title, h.excerpt.trim())).collect::<Vec<_>>().join("\n\n")
    }

    /// `vault_read`: one note, redacted and size-capped. Only indexed notes can be read.
    pub fn read(&self, path: &str) -> Result<String> {
        let i = self.find(path).ok_or_else(|| anyhow!("no note at {path:?} in the vault (use vault_search to find paths)"))?;
        let n = &self.notes[i];
        let mut s = format!("{}\n", n.path);
        if !n.p.tags.is_empty() {
            s.push_str(&format!("tags: {}\n", n.p.tags.join(", ")));
        }
        s.push('\n');
        s.push_str(&n.p.body);
        let mut out = redact(&clip_chars(&s, READ_CAP_CHARS)).into_owned();
        if s.chars().count() > READ_CAP_CHARS {
            out.push_str("\n[note truncated]");
        }
        Ok(out)
    }

    pub fn tool_read(&self, path: &str) -> String {
        match self.read(path) {
            Ok(s) => s,
            Err(e) => e.to_string(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct NoteInfo {
    pub path: String,
    pub title: String,
    pub tags: Vec<String>,
    pub aliases: Vec<String>,
    pub headings: Vec<String>,
    pub links: Vec<String>,
    pub outgoing: Vec<String>,
    pub backlinks: Vec<String>,
}

/// Markdown files of a vault: not under dot folders (.obsidian, .trash, .git),
/// not symlinks, not over 200 KB, not in the folder throng writes to.
fn walk(root: &Path, dir: &Path, write_dir: &str, out: &mut Vec<(PathBuf, String, std::fs::Metadata)>, scan: &mut ScanStats) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let p = e.path();
        let name = e.file_name().to_string_lossy().to_string();
        let Ok(ft) = e.file_type() else { continue };
        if ft.is_symlink() {
            scan.skipped += 1;
            continue;
        }
        if ft.is_dir() {
            let rel = p.strip_prefix(root).map(|r| r.to_string_lossy().replace('\\', "/")).unwrap_or_default();
            if name.starts_with('.') || name == "node_modules" || rel.eq_ignore_ascii_case(write_dir.trim_matches('/')) {
                continue;
            }
            walk(root, &p, write_dir, out, scan);
        } else if ft.is_file() {
            if !name.to_lowercase().ends_with(".md") || name.starts_with('.') {
                continue;
            }
            let Ok(meta) = e.metadata() else { continue };
            if meta.len() > MAX_FILE_BYTES {
                scan.skipped += 1;
                continue;
            }
            let rel = p.strip_prefix(root).map(|r| r.to_string_lossy().replace('\\', "/")).unwrap_or(name);
            out.push((p, rel, meta));
        }
    }
}

// ---------------------------------------------------------------- write-back

/// A lesson to write into the vault.
#[derive(Clone, Debug, Default)]
pub struct LessonNote {
    /// Stable key of the lesson (repo + lesson id), so it is not written twice.
    pub key: String,
    pub text: String,
    pub files: Vec<String>,
    pub source_run: String,
    pub score: f64,
    /// Evidence lines: run id, tests that passed.
    pub evidence: Vec<String>,
    /// Vault notes the lesson came from (paths as shown to the agent).
    pub from_notes: Vec<String>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct WriteReport {
    pub created: Vec<String>,
    pub updated: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WrittenRec {
    pub key: String,
    pub path: String,
    pub ts_ms: u64,
}

fn civil_date(ms: u64) -> String {
    let z = (ms / 86_400_000) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    format!("{:04}-{:02}-{:02}", if m <= 2 { y + 1 } else { y }, m, d)
}

fn safe_name(s: &str) -> String {
    let cleaned: String = s.chars().map(|c| if "\\/:*?\"<>|#^[]`".contains(c) || c.is_control() { ' ' } else { c }).collect();
    cleaned.split_whitespace().collect::<Vec<_>>().join(" ").trim_matches('.').trim().to_string()
}

fn title_of(text: &str) -> String {
    let plain = text.trim().trim_start_matches(['-', '*', ' ']).replace(['`', '*', '_'], "");
    let words: Vec<&str> = plain.split_whitespace().take(8).collect();
    let mut t = safe_name(&words.join(" "));
    t = t.trim_end_matches(['.', ',', ';', ':']).to_string();
    if t.chars().count() > 60 {
        t = t.chars().take(60).collect::<String>().trim().to_string();
    }
    let mut cs = t.chars();
    match cs.next() {
        Some(f) => f.to_uppercase().collect::<String>() + cs.as_str(),
        None => "Lesson".to_string(),
    }
}

fn atomic_write(path: &Path, content: &str) -> Result<()> {
    let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let tmp = path.with_file_name(format!(".{name}.tmp{}", std::process::id()));
    std::fs::write(&tmp, content)?;
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.into());
    }
    Ok(())
}

fn tag_safe(s: &str) -> String {
    let t: String = s.chars().map(|c| if c.is_alphanumeric() || c == '-' || c == '_' || c == '/' { c } else { '-' }).collect();
    t.trim_matches('-').to_string()
}

/// The lesson text of a throng note: after the H1 up to the next section.
fn lesson_part(note: &str) -> String {
    let (_, body) = split_frontmatter(note);
    let mut lines = body.lines().skip_while(|l| !l.starts_with("# "));
    lines.next();
    lines.take_while(|l| !l.starts_with("## ")).collect::<Vec<_>>().join("\n").trim().to_string()
}

fn overlap(a: &BTreeSet<String>, b: &BTreeSet<String>) -> f64 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    a.intersection(b).count() as f64 / a.len().min(b.len()) as f64
}

/// Add `line` to the end of the section `## heading` (creating it), unless present.
fn add_to_section(content: &str, heading: &str, line: &str) -> String {
    if content.lines().any(|l| l.trim() == line.trim()) {
        return content.to_string();
    }
    let marker = format!("## {heading}");
    let mut lines: Vec<String> = content.lines().map(String::from).collect();
    match lines.iter().position(|l| l.trim() == marker) {
        Some(p) => {
            let mut end = lines.len();
            for (k, l) in lines.iter().enumerate().skip(p + 1) {
                if l.starts_with("## ") {
                    end = k;
                    break;
                }
            }
            while end > p + 1 && lines[end - 1].trim().is_empty() {
                end -= 1;
            }
            lines.insert(end, line.to_string());
        }
        None => {
            if lines.last().map(|l| !l.trim().is_empty()).unwrap_or(false) {
                lines.push(String::new());
            }
            lines.push(marker);
            lines.push(line.to_string());
        }
    }
    lines.join("\n") + "\n"
}

impl Vault {
    fn written_path(&self) -> PathBuf {
        self.data_dir.join("vault").join("written.json")
    }

    pub fn written(&self) -> Vec<WrittenRec> {
        std::fs::read_to_string(self.written_path()).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
    }

    pub fn is_written(&self, key: &str) -> bool {
        self.written().iter().any(|w| w.key == key)
    }

    /// Distinct notes written (or updated) by throng so far.
    pub fn written_count(&self) -> usize {
        self.written().iter().map(|w| w.path.clone()).collect::<HashSet<_>>().len()
    }

    /// The folder lessons are written to; errors if `write_dir` is not a plain
    /// relative folder inside the vault.
    fn write_base(&self) -> Result<PathBuf> {
        let wd = Path::new(self.settings.write_dir.trim());
        if self.settings.write_dir.trim().is_empty() || wd.is_absolute() || !wd.components().all(|c| matches!(c, Component::Normal(_))) {
            return Err(anyhow!("write_dir {:?} must be a relative folder inside the vault", self.settings.write_dir));
        }
        let root = self.settings.paths.first().ok_or_else(|| anyhow!("no vault path"))?;
        // A moved or offline vault must not be recreated by write-back.
        std::fs::read_dir(root).map_err(|e| anyhow!("cannot open vault {}: {e}", root.display()))?;
        Ok(root.join(wd))
    }

    /// Write lessons as notes under `<vault>/<write_dir>/`: one note per idea,
    /// an existing throng note is updated instead of duplicated, plus the
    /// project note and the index note. Does nothing unless `write = true`.
    /// Nothing outside write_dir is ever created or modified.
    pub fn write_lessons(&self, repo: &str, lessons: &[LessonNote]) -> Result<WriteReport> {
        let mut rep = WriteReport::default();
        if !self.settings.write || lessons.is_empty() {
            return Ok(rep);
        }
        let _g = self.write_lock.lock();
        let base = self.write_base()?;
        std::fs::create_dir_all(&base)?;
        let repo_name = safe_name(repo);
        let repo_name = if repo_name.is_empty() { "project".to_string() } else { repo_name };
        let (project_file, index_file) = (format!("{repo_name}.md"), "throng Index.md".to_string());
        let today = civil_date(now_ms());
        let mut recs = self.written();
        let mut new_titles: Vec<String> = Vec::new();
        for l in lessons {
            let text = l.text.trim();
            if text.is_empty() {
                continue;
            }
            let title = title_of(text);
            let words = token_set(text);
            // An existing throng note with the same title or >80% of the same words.
            let mut dup: Option<PathBuf> = None;
            if let Ok(rd) = std::fs::read_dir(&base) {
                for e in rd.flatten() {
                    let name = e.file_name().to_string_lossy().to_string();
                    if !name.to_lowercase().ends_with(".md") || name == project_file || name == index_file || name.starts_with('.') || !e.file_type().map(|t| t.is_file()).unwrap_or(false) {
                        continue;
                    }
                    let stem = name[..name.len() - 3].to_string();
                    let existing = std::fs::read_to_string(e.path()).unwrap_or_default();
                    if stem.to_lowercase() == title.to_lowercase() || overlap(&words, &token_set(&lesson_part(&existing))) > 0.8 {
                        dup = Some(e.path());
                        break;
                    }
                }
            }
            let link_titles: Vec<String> =
                l.from_notes.iter().filter_map(|p| self.find(p).map(|i| self.notes[i].p.title.clone()).or_else(|| Path::new(p).file_stem().map(|s| s.to_string_lossy().to_string()))).collect();
            let rel = |p: &Path| p.strip_prefix(&base).map(|r| format!("{}/{}", self.settings.write_dir.trim_matches('/'), r.to_string_lossy().replace('\\', "/"))).unwrap_or_default();
            let note_title: String;
            if let Some(path) = dup {
                note_title = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
                let mut c = std::fs::read_to_string(&path).unwrap_or_default();
                // Refresh the score, add evidence and links that are new.
                c = c.lines().map(|ln| if ln.starts_with("score:") { format!("score: {:.2}", l.score) } else { ln.to_string() }).collect::<Vec<_>>().join("\n") + "\n";
                for ev in std::iter::once(format!("run: {}", l.source_run)).chain(l.evidence.iter().cloned()) {
                    c = add_to_section(&c, "Evidence", &format!("- {ev}"));
                }
                for t in &link_titles {
                    c = add_to_section(&c, "Links", &format!("- Source note: [[{t}]]"));
                }
                atomic_write(&path, &c)?;
                rep.updated.push(rel(&path));
                recs.push(WrittenRec { key: l.key.clone(), path: rel(&path), ts_ms: now_ms() });
            } else {
                let mut name = title.clone();
                let mut n = 2;
                while base.join(format!("{name}.md")).exists() || format!("{name}.md") == project_file || format!("{name}.md") == index_file {
                    name = format!("{title} {n}");
                    n += 1;
                }
                let path = base.join(format!("{name}.md"));
                if !path.starts_with(&base) {
                    return Err(anyhow!("refusing to write outside {}", base.display()));
                }
                let mut c = format!(
                    "---\ntags: [throng, lesson, {}]\nsource_run: {}\nverified: true\ncreated: {}\nscore: {:.2}\n---\n# {}\n\n{}\n\n## Evidence\n- run: {}\n",
                    tag_safe(&repo_name),
                    l.source_run,
                    today,
                    l.score,
                    name,
                    text,
                    l.source_run
                );
                for ev in &l.evidence {
                    c.push_str(&format!("- {ev}\n"));
                }
                if !l.files.is_empty() {
                    c.push_str(&format!("- files: {}\n", l.files.join(", ")));
                }
                c.push_str(&format!("\n## Links\n- Project: [[{repo_name}]]\n"));
                for t in &link_titles {
                    c.push_str(&format!("- Source note: [[{t}]]\n"));
                }
                atomic_write(&path, &c)?;
                rep.created.push(rel(&path));
                new_titles.push(name.clone());
                note_title = name;
                recs.push(WrittenRec { key: l.key.clone(), path: rel(&path), ts_ms: now_ms() });
            }
            // Project note: created or updated with the list of its lessons.
            let ppath = base.join(&project_file);
            let existing = std::fs::read_to_string(&ppath).unwrap_or_else(|_| {
                format!("---\ntags: [throng, project, {}]\ncreated: {today}\n---\n# {repo_name}\n\nLessons throng learned about this project, each verified by the engine:\n", tag_safe(&repo_name))
            });
            let updated = add_to_section(&existing, "Lessons", &format!("- [[{note_title}]]"));
            if updated != existing || !ppath.exists() {
                atomic_write(&ppath, &updated)?;
            }
        }
        if !new_titles.is_empty() {
            let ipath = base.join(&index_file);
            let mut c = std::fs::read_to_string(&ipath).unwrap_or_else(|_| "---\ntags: [throng, index]\n---\n# throng Index\n\nEvery note throng has written into this vault.\n\n".to_string());
            if !c.ends_with('\n') {
                c.push('\n');
            }
            for t in &new_titles {
                c.push_str(&format!("- [[{t}]] ({repo_name}, {today})\n"));
            }
            atomic_write(&ipath, &c)?;
        }
        if let Ok(t) = serde_json::to_string_pretty(&recs) {
            let _ = std::fs::create_dir_all(self.data_dir.join("vault"));
            let _ = atomic_write(&self.written_path(), &t);
        }
        Ok(rep)
    }
}
