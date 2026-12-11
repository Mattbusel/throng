//! The evolutionary archive: islands, each a MAP-Elites grid over two
//! descriptors keeping the best candidate per cell, plus a global top-K.
//! Identical programs are recognised by a normalized-content hash.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

/// A candidate is its file set: path (relative, `/`) to text.
pub type Files = BTreeMap<String, String>;

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum Direction {
    #[default]
    Max,
    Min,
}

impl Direction {
    pub fn parse(s: &str) -> Option<Direction> {
        match s.trim().to_ascii_lowercase().as_str() {
            "max" | "maximize" | "maximise" => Some(Direction::Max),
            "min" | "minimize" | "minimise" => Some(Direction::Min),
            _ => None,
        }
    }
    /// Utility: higher is always better.
    pub fn util(self, score: f64) -> f64 {
        match self {
            Direction::Max => score,
            Direction::Min => -score,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Candidate {
    pub id: u64,
    pub parent: Option<u64>,
    pub island: usize,
    pub model: String,
    pub files: Files,
    pub score: f64,
    #[serde(default)]
    pub metrics: BTreeMap<String, f64>,
    #[serde(default)]
    pub feedback: String,
    pub norm: String,
    #[serde(default)]
    pub gen: u64,
}

impl Candidate {
    pub fn chars(&self) -> usize {
        self.files.values().map(|s| s.chars().count()).sum()
    }
}

/// Strip `//`, `#` and `/* */` comments (outside double-quoted strings) and
/// all whitespace, so programs differing only in layout or comments compare equal.
pub fn normalize(text: &str) -> String {
    let b: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(b.len());
    let mut i = 0;
    let mut in_str = false;
    while i < b.len() {
        let c = b[i];
        if in_str {
            out.push(c);
            if c == '\\' && i + 1 < b.len() {
                out.push(b[i + 1]);
                i += 2;
                continue;
            }
            if c == '"' || c == '\n' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        if c == '"' {
            in_str = true;
            out.push(c);
            i += 1;
        } else if c == '#' || (c == '/' && b.get(i + 1) == Some(&'/')) {
            while i < b.len() && b[i] != '\n' {
                i += 1;
            }
        } else if c == '/' && b.get(i + 1) == Some(&'*') {
            i += 2;
            while i < b.len() && !(b[i] == '*' && b.get(i + 1) == Some(&'/')) {
                i += 1;
            }
            i += 2;
        } else if c.is_whitespace() {
            i += 1;
        } else {
            out.push(c);
            i += 1;
        }
    }
    out
}

/// Normalized-content hash of a whole candidate (all files, by path).
pub fn norm_hash(files: &Files) -> String {
    let mut h = blake3::Hasher::new();
    for (p, t) in files {
        h.update(p.as_bytes());
        h.update(&[0]);
        h.update(normalize(t).as_bytes());
        h.update(&[1]);
    }
    h.finalize().to_hex()[..32].to_string()
}

/// Hash of the exact file contents (for the evaluation cache).
pub fn content_hash(files: &Files) -> String {
    let mut h = blake3::Hasher::new();
    for (p, t) in files {
        h.update(&(p.len() as u64).to_le_bytes());
        h.update(p.as_bytes());
        h.update(&(t.len() as u64).to_le_bytes());
        h.update(t.as_bytes());
    }
    h.finalize().to_hex().to_string()
}

pub type Cell = (i64, i64);

/// Bucket a descriptor value. Lengths use half-octaves; everything else a
/// signed log scale, so no range has to be known in advance.
pub fn bucket(feature: &str, x: f64) -> i64 {
    if !x.is_finite() {
        return 0;
    }
    if feature == "length" {
        ((1.0 + x.max(0.0)).log2() * 2.0).floor() as i64
    } else {
        (x.signum() * (1.0 + x.abs()).ln() * 4.0).floor() as i64
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Inserted {
    /// The candidate is now the elite of its cell.
    pub kept: bool,
    /// The cell had no elite before.
    pub new_cell: bool,
    /// An older elite was replaced.
    pub replaced: bool,
}

#[derive(Default, Clone)]
pub struct Island {
    pub cells: BTreeMap<Cell, u64>,
}

pub struct Archive {
    pub direction: Direction,
    pub features: (String, String),
    pub islands: Vec<Island>,
    pub all: HashMap<u64, Arc<Candidate>>,
    top: Vec<u64>,
    top_k: usize,
}

impl Archive {
    pub fn new(direction: Direction, features: (String, String), islands: usize, top_k: usize) -> Archive {
        Archive { direction, features, islands: vec![Island::default(); islands.max(1)], all: HashMap::new(), top: vec![], top_k: top_k.max(1) }
    }

    fn feature_value(&self, name: &str, c: &Candidate) -> f64 {
        match name {
            "length" => c.chars() as f64,
            "score" => c.score,
            m => c.metrics.get(m).copied().unwrap_or(0.0),
        }
    }

    pub fn cell_of(&self, c: &Candidate) -> Cell {
        (bucket(&self.features.0, self.feature_value(&self.features.0, c)), bucket(&self.features.1, self.feature_value(&self.features.1, c)))
    }

    fn util(&self, id: u64) -> f64 {
        self.all.get(&id).map(|c| self.direction.util(c.score)).unwrap_or(f64::NEG_INFINITY)
    }

    /// Offer a valid candidate to an island. The best per cell is kept.
    pub fn insert(&mut self, island: usize, c: Arc<Candidate>) -> Inserted {
        let island = island % self.islands.len();
        let cell = self.cell_of(&c);
        let u = self.direction.util(c.score);
        self.all.entry(c.id).or_insert_with(|| c.clone());
        let cur = self.islands[island].cells.get(&cell).copied();
        let mut r = Inserted::default();
        match cur {
            None => {
                r.kept = true;
                r.new_cell = true;
            }
            Some(old) if old == c.id => {
                r.kept = true;
            }
            Some(old) if u > self.util(old) => {
                r.kept = true;
                r.replaced = true;
            }
            _ => {}
        }
        if r.kept {
            self.islands[island].cells.insert(cell, c.id);
        }
        if !self.top.contains(&c.id) {
            self.top.push(c.id);
            let mut v: Vec<(u64, f64)> = self.top.iter().map(|&i| (i, self.util(i))).collect();
            v.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal).then(a.0.cmp(&b.0)));
            v.truncate(self.top_k);
            self.top = v.into_iter().map(|x| x.0).collect();
        }
        r
    }

    pub fn global_top(&self) -> Vec<Arc<Candidate>> {
        self.top.iter().filter_map(|i| self.all.get(i).cloned()).collect()
    }

    pub fn best(&self) -> Option<Arc<Candidate>> {
        self.global_top().into_iter().next()
    }

    pub fn island_best(&self, island: usize) -> Option<Arc<Candidate>> {
        self.islands[island % self.islands.len()]
            .cells
            .values()
            .filter_map(|i| self.all.get(i))
            .max_by(|a, b| self.direction.util(a.score).partial_cmp(&self.direction.util(b.score)).unwrap_or(std::cmp::Ordering::Equal).then(b.id.cmp(&a.id)))
            .cloned()
    }

    /// Send each island's best to the next island.
    pub fn migrate(&mut self) -> usize {
        let n = self.islands.len();
        if n < 2 {
            return 0;
        }
        let bests: Vec<Option<Arc<Candidate>>> = (0..n).map(|i| self.island_best(i)).collect();
        let mut moved = 0;
        for (i, b) in bests.into_iter().enumerate() {
            if let Some(b) = b {
                if self.insert((i + 1) % n, b).kept {
                    moved += 1;
                }
            }
        }
        moved
    }

    pub fn cells_filled(&self) -> usize {
        self.islands.iter().map(|i| i.cells.len()).sum()
    }

    /// A parent from an island: mostly a good elite (best of two random
    /// cells), sometimes any elite.
    pub fn pick_parent(&self, island: usize, rng: &mut fastrand::Rng) -> Option<Arc<Candidate>> {
        let elites: Vec<&u64> = self.islands[island % self.islands.len()].cells.values().collect();
        if elites.is_empty() {
            return self.best();
        }
        let a = *elites[rng.usize(..elites.len())];
        let pick = if rng.f64() < 0.7 {
            let b = *elites[rng.usize(..elites.len())];
            if self.util(a) >= self.util(b) {
                a
            } else {
                b
            }
        } else {
            a
        };
        self.all.get(&pick).cloned()
    }

    /// Two inspirations for a parent: a top program and one from a
    /// different cell of the island.
    pub fn inspirations(&self, island: usize, parent: u64, rng: &mut fastrand::Rng) -> (Option<Arc<Candidate>>, Option<Arc<Candidate>>) {
        let top = self.global_top().into_iter().find(|c| c.id != parent);
        let top_id = top.as_ref().map(|c| c.id);
        let others: Vec<u64> = self.islands[island % self.islands.len()].cells.values().copied().filter(|i| *i != parent && Some(*i) != top_id).collect();
        let diverse = if others.is_empty() { None } else { self.all.get(&others[rng.usize(..others.len())]).cloned() };
        (top, diverse)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cand(id: u64, score: f64, text: &str) -> Arc<Candidate> {
        let files: Files = [("a.txt".to_string(), text.to_string())].into();
        Arc::new(Candidate { id, parent: None, island: 0, model: "m".into(), norm: norm_hash(&files), files, score, metrics: BTreeMap::new(), feedback: String::new(), gen: 0 })
    }

    #[test]
    fn normalize_ignores_layout_and_comments() {
        assert_eq!(normalize("x = 1  # one\n\ny=2 // two\n/* z */"), normalize("x=1\ny =2"));
        assert_ne!(normalize("x = 1"), normalize("x = 2"));
    }

    #[test]
    fn keeps_best_per_cell_and_top_k() {
        let mut a = Archive::new(Direction::Max, ("length".into(), "score".into()), 2, 2);
        assert!(a.insert(0, cand(1, 5.0, "aaaa")).new_cell);
        // Same cell (same length and score bucket), better score: replaces only if better.
        let r = a.insert(0, cand(2, 5.0, "bbbb"));
        assert!(!r.kept);
        assert_eq!(a.islands[0].cells.len(), 1);
        a.insert(0, cand(3, 9.0, "cccccccccccc"));
        a.insert(0, cand(4, 50.0, "dddddddddddddddddddddddd"));
        assert_eq!(a.best().unwrap().id, 4);
        assert_eq!(a.global_top().len(), 2);
    }

    #[test]
    fn min_direction_prefers_lower() {
        let mut a = Archive::new(Direction::Min, ("score".into(), "score".into()), 1, 3);
        a.insert(0, cand(1, 5.0, "x"));
        a.insert(0, cand(2, 1.0, "y"));
        assert_eq!(a.best().unwrap().id, 2);
    }

    #[test]
    fn migration_moves_island_best() {
        let mut a = Archive::new(Direction::Max, ("length".into(), "score".into()), 3, 4);
        a.insert(0, cand(1, 7.0, "abc"));
        assert!(a.islands[1].cells.is_empty());
        a.migrate();
        assert_eq!(a.islands[1].cells.len(), 1);
    }
}
