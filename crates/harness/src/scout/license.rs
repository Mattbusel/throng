//! SPDX license expressions, classified for an MIT-licensed binary that throng
//! ships.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Class {
    Permissive,
    WeakCopyleft,
    StrongCopyleft,
    Unknown,
}

impl Class {
    pub fn as_str(self) -> &'static str {
        match self {
            Class::Permissive => "permissive",
            Class::WeakCopyleft => "weak-copyleft",
            Class::StrongCopyleft => "strong-copyleft",
            Class::Unknown => "unknown",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Verdict {
    pub class: Class,
    /// May be linked into the shipped binary (permissive or MPL-2.0).
    pub link_ok: bool,
}

impl Verdict {
    /// May be run as an external process (the license is known).
    pub fn process_ok(self) -> bool {
        self.class != Class::Unknown
    }
}

const UNKNOWN: Verdict = Verdict { class: Class::Unknown, link_ok: false };

fn leaf(id: &str) -> Verdict {
    let id = id.trim_end_matches('+').to_ascii_lowercase();
    let permissive = ["mit", "apache-2.0", "isc", "zlib", "unlicense", "bsl-1.0", "0bsd", "cc0-1.0"];
    if permissive.contains(&id.as_str()) || id.starts_with("bsd-") {
        Verdict { class: Class::Permissive, link_ok: true }
    } else if id == "mpl-2.0" {
        Verdict { class: Class::WeakCopyleft, link_ok: true }
    } else if id.starts_with("lgpl-") || id.starts_with("epl-") {
        Verdict { class: Class::WeakCopyleft, link_ok: false }
    } else if id.starts_with("gpl-") || id.starts_with("agpl-") {
        Verdict { class: Class::StrongCopyleft, link_ok: false }
    } else {
        UNKNOWN
    }
}

struct Parser<'a> {
    tokens: Vec<&'a str>,
    at: usize,
    depth: usize,
}

impl Parser<'_> {
    fn eat(&mut self, word: &str) -> bool {
        let hit = self.tokens.get(self.at).is_some_and(|t| t.eq_ignore_ascii_case(word));
        self.at += hit as usize;
        hit
    }
    /// The licensee picks one side of an OR.
    fn or(&mut self) -> Option<Verdict> {
        let mut v = self.and()?;
        while self.eat("OR") || self.eat("/") {
            let w = self.and()?;
            if (!w.link_ok, w.class) < (!v.link_ok, v.class) {
                v = w;
            }
        }
        Some(v)
    }
    /// Both sides of an AND apply.
    fn and(&mut self) -> Option<Verdict> {
        let mut v = self.atom()?;
        while self.eat("AND") {
            let w = self.atom()?;
            v = Verdict { class: v.class.max(w.class), link_ok: v.link_ok && w.link_ok };
        }
        Some(v)
    }
    fn atom(&mut self) -> Option<Verdict> {
        if self.eat("(") {
            self.depth += 1;
            if self.depth > 16 {
                return None;
            }
            let v = self.or()?;
            self.depth -= 1;
            return self.eat(")").then_some(v);
        }
        let id = *self.tokens.get(self.at)?;
        if ["OR", "AND", "WITH", ")", "/"].iter().any(|w| id.eq_ignore_ascii_case(w)) {
            return None;
        }
        self.at += 1;
        // An exception only adds permissions; the base license's class stands.
        if self.eat("WITH") {
            self.tokens.get(self.at)?;
            self.at += 1;
        }
        Some(leaf(id))
    }
}

/// Classify a reported SPDX expression. Missing or unparseable is unknown.
pub fn classify(expr: &str) -> Verdict {
    if expr.len() > 500 {
        return UNKNOWN;
    }
    let spaced = expr.replace('(', " ( ").replace(')', " ) ").replace('/', " / ");
    let mut p = Parser { tokens: spaced.split_whitespace().collect(), at: 0, depth: 0 };
    match p.or() {
        Some(v) if p.at == p.tokens.len() => v,
        _ => UNKNOWN,
    }
}
