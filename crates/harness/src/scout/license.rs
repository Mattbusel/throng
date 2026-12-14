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

/// The SPDX id for one license name as PyPI writes it ("MIT License",
/// "Apache 2.0", "GPLv3", "BSD"). None when the name is not recognized.
fn name_to_spdx(raw: &str) -> Option<String> {
    let mut s = raw.trim().to_ascii_lowercase();
    // "license :: osi approved :: mit license" -> "mit license"
    if let Some(r) = s.strip_prefix("license ::") {
        s = r.trim().trim_start_matches("osi approved ::").trim().to_string();
    }
    let s = s.trim_start_matches("the ").trim();
    if s.is_empty() || s.len() > 80 {
        return None;
    }
    let plus = s.contains("or later") || s.contains("or newer") || s.contains("+)") || s.ends_with('+');
    let suffix = |only: &str, later: &str| if plus { later.to_string() } else { only.to_string() };
    let has = |w: &str| s.contains(w);
    let compact: String = s.chars().filter(|c| !c.is_whitespace() && *c != '-' && *c != '_').collect();
    let c = compact.as_str();
    let out = if c.starts_with("agpl") || has("affero") {
        suffix("AGPL-3.0-only", "AGPL-3.0-or-later")
    } else if c.starts_with("lgpl") || has("lesser general") || has("library general") {
        let v = if has("2.1") {
            "2.1"
        } else if has("3") {
            "3.0"
        } else if has("2") {
            "2.1"
        } else {
            "3.0"
        };
        suffix(&format!("LGPL-{v}-only"), &format!("LGPL-{v}-or-later"))
    } else if c.starts_with("gpl") || has("general public") {
        let v = if has("3") {
            "3.0"
        } else if has("2") {
            "2.0"
        } else {
            "3.0"
        };
        suffix(&format!("GPL-{v}-only"), &format!("GPL-{v}-or-later"))
    } else if c.starts_with("mpl") || has("mozilla public") {
        "MPL-2.0".into()
    } else if c.starts_with("epl") || has("eclipse public") {
        if has("1.0") {
            "EPL-1.0".into()
        } else {
            "EPL-2.0".into()
        }
    } else if c.starts_with("apache") {
        "Apache-2.0".into()
    } else if c.starts_with("mit") {
        "MIT".into()
    } else if c.starts_with("isc") {
        "ISC".into()
    } else if c.starts_with("unlicense") {
        "Unlicense".into()
    } else if has("bsd") {
        if has("2-clause") || has("2 clause") || has("simplified") || has("freebsd") || c.contains("bsd2") {
            "BSD-2-Clause".into()
        } else {
            // 3-clause, "new", or the unqualified "BSD": all permissive.
            "BSD-3-Clause".into()
        }
    } else {
        return None;
    };
    Some(out)
}

/// Map a reported license string to an SPDX expression. A valid expression
/// comes back unchanged; None when nothing in it is recognized.
pub fn normalize(raw: &str) -> Option<String> {
    let first = raw.lines().map(str::trim).find(|l| !l.is_empty())?;
    if classify(first).class != Class::Unknown {
        return Some(first.to_string());
    }
    // "MIT or Apache 2.0", "GPL and BSD"
    let lower = first.to_ascii_lowercase();
    for (word, op) in [(" or ", "OR"), (" and ", "AND")] {
        if lower.contains(word) && !lower.contains("or later") && !lower.contains("or newer") {
            let mut parts = Vec::new();
            let mut at = 0;
            while let Some(i) = lower[at..].find(word) {
                parts.push(&first[at..at + i]);
                at += i + word.len();
            }
            parts.push(&first[at..]);
            let ids: Option<Vec<String>> = parts.iter().map(|p| name_to_spdx(p)).collect();
            return ids.map(|v| v.join(&format!(" {op} ")));
        }
    }
    name_to_spdx(first)
}

/// SPDX from Trove "License :: ..." classifiers. Several classifiers all apply.
pub fn from_classifiers(classifiers: &[String]) -> Option<String> {
    let mut ids: Vec<String> = Vec::new();
    for c in classifiers.iter().filter(|c| c.starts_with("License :: ")) {
        if let Some(id) = name_to_spdx(c) {
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
    }
    (!ids.is_empty()).then(|| ids.join(" AND "))
}

/// Classify the license field, then the classifiers when the field is empty or
/// not recognized. Returns the verdict and the SPDX text it was read from;
/// unknown stays unknown.
pub fn classify_loose(license: &str, classifiers: &[String]) -> (Verdict, String) {
    for spdx in [normalize(license), from_classifiers(classifiers)].into_iter().flatten() {
        let v = classify(&spdx);
        if v.class != Class::Unknown {
            return (v, spdx);
        }
    }
    (UNKNOWN, String::new())
}
