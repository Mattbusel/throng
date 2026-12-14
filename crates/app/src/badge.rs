//! `throng badge`: a README badge with the repository's verified test count,
//! "verified by throng: N/N tests", from a real check through the engine.
//! Writes an SVG (embed it from the repository) and, with `--format shields`,
//! a shields.io endpoint JSON.

use anyhow::Result;
use serde_json::json;
use std::path::{Path, PathBuf};

pub const LABEL: &str = "verified by throng";
pub const LINK: &str = "https://github.com/Mattbusel/throng";

/// The badge message and color for a check.
pub fn message(ok: bool, passed: u64, failed: u64, units: usize) -> (String, &'static str) {
    let total = passed + failed;
    match (ok, total) {
        (true, 0) => (format!("{units} check(s) pass"), "#2ea44f"),
        (true, _) => (format!("{passed}/{total} tests"), "#2ea44f"),
        (false, 0) => ("failing".to_string(), "#d73a49"),
        (false, _) => (format!("failing: {passed}/{total} tests"), "#d73a49"),
    }
}

/// Width of `s` in Verdana 11px, near enough for a badge.
fn text_width(s: &str) -> u32 {
    s.chars()
        .map(|c| match c {
            'i' | 'l' | 'j' | '.' | ',' | ':' | '!' | '|' | '\'' => 3,
            'f' | 't' | 'r' | ' ' | '/' | '(' | ')' => 4,
            'm' | 'w' | 'M' | 'W' => 10,
            c if c.is_ascii_uppercase() || c.is_ascii_digit() => 7,
            _ => 6,
        })
        .sum::<u32>()
        + 10
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// A flat two-part badge.
pub fn svg(label: &str, message: &str, color: &str) -> String {
    let (lw, mw) = (text_width(label), text_width(message));
    let w = lw + mw;
    let (l, m) = (escape(label), escape(message));
    format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="20" role="img" aria-label="{l}: {m}"><title>{l}: {m}</title><linearGradient id="s" x2="0" y2="100%"><stop offset="0" stop-color="#bbb" stop-opacity=".1"/><stop offset="1" stop-opacity=".1"/></linearGradient><clipPath id="r"><rect width="{w}" height="20" rx="3" fill="#fff"/></clipPath><g clip-path="url(#r)"><rect width="{lw}" height="20" fill="#555"/><rect x="{lw}" width="{mw}" height="20" fill="{color}"/><rect width="{w}" height="20" fill="url(#s)"/></g><g fill="#fff" text-anchor="middle" font-family="Verdana,Geneva,DejaVu Sans,sans-serif" font-size="11"><text x="{lx}" y="14">{l}</text><text x="{mx}" y="14">{m}</text></g></svg>
"##,
        lx = lw / 2,
        mx = lw + mw / 2
    )
}

/// shields.io endpoint JSON (https://shields.io/badges/endpoint-badge).
pub fn shields(message: &str, color: &str) -> serde_json::Value {
    json!({"schemaVersion": 1, "label": LABEL, "message": message, "color": color.trim_start_matches('#')})
}

/// A static shields.io badge URL for `message` (no hosting needed).
pub fn static_url(message: &str, color: &str) -> String {
    let enc = |t: &str| t.replace('-', "--").replace('_', "__").replace('%', "%25").replace(' ', "%20").replace('/', "%2F").replace(':', "%3A");
    format!("https://img.shields.io/badge/{}-{}-{}", enc(LABEL), enc(message), color.trim_start_matches('#'))
}

/// The badge as markdown with its link, for pull request bodies.
pub fn static_markdown(message: &str, color: &str) -> String {
    format!("[![{LABEL}: {message}]({})]({LINK})", static_url(message, color))
}

/// The markdown that embeds `path` (relative to the repository root) with a link to throng.
pub fn markdown(path: &str) -> String {
    format!("[![{LABEL}]({path})]({LINK})")
}

/// Check `repo` and write the badge. Exit 0 when the check passed, 2 when not.
pub async fn run(repo: PathBuf, out: Option<PathBuf>, format: String, profile: Option<String>, data_dir: Option<PathBuf>) -> Result<i32> {
    let core = crate::core::Core::new(data_dir);
    let r = core.engine_check_full(&repo, profile.as_deref(), "badge").await?;
    let c = r.counts();
    let (msg, color) = message(r.ok, c.passed as u64, c.failed as u64, r.units.len());
    let shields_fmt = format == "shields";
    let default = if shields_fmt { ".github/throng-badge.json" } else { ".github/throng-badge.svg" };
    let out = out.unwrap_or_else(|| repo.join(default));
    if let Some(d) = out.parent() {
        std::fs::create_dir_all(d)?;
    }
    if shields_fmt {
        std::fs::write(&out, serde_json::to_string_pretty(&shields(&msg, color))?)?;
    } else {
        std::fs::write(&out, svg(LABEL, &msg, color))?;
    }
    let rel = out.strip_prefix(&repo).map(Path::to_path_buf).unwrap_or(out.clone());
    let rel = rel.to_string_lossy().replace('\\', "/");
    println!("{LABEL}: {msg}");
    println!("wrote {}", out.display());
    if shields_fmt {
        println!("embed: [![{LABEL}](https://img.shields.io/endpoint?url=<raw URL of {rel}>)]({LINK})");
    } else {
        println!("embed: {}", markdown(&rel));
    }
    Ok(if r.ok { 0 } else { 2 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages() {
        assert_eq!(message(true, 41, 0, 2), ("41/41 tests".to_string(), "#2ea44f"));
        assert_eq!(message(false, 39, 2, 2), ("failing: 39/41 tests".to_string(), "#d73a49"));
        assert_eq!(message(true, 0, 0, 1).0, "1 check(s) pass");
    }

    #[test]
    fn svg_is_well_formed_and_escaped() {
        let s = svg(LABEL, "41/41 tests", "#2ea44f");
        assert!(s.starts_with("<svg ") && s.trim_end().ends_with("</svg>"));
        assert!(s.contains(">verified by throng<") && s.contains(">41/41 tests<") && s.contains("fill=\"#2ea44f\""));
        assert!(svg("a<b", "c&d", "#000").contains("a&lt;b") && svg("a<b", "c&d", "#000").contains("c&amp;d"));
        // Wider text, wider badge.
        let w = |s: &str| s.split("width=\"").nth(1).unwrap().split('"').next().unwrap().parse::<u32>().unwrap();
        assert!(w(&svg(LABEL, "1/1 tests", "#000")) < w(&svg(LABEL, "1000/1000 tests", "#000")));
    }

    #[test]
    fn static_badge_url_escapes_shields_syntax() {
        assert_eq!(static_url("41/41 tests", "#2ea44f"), "https://img.shields.io/badge/verified%20by%20throng-41%2F41%20tests-2ea44f");
        assert_eq!(static_url("failing: 3/4 tests", "#d73a49"), "https://img.shields.io/badge/verified%20by%20throng-failing%3A%203%2F4%20tests-d73a49");
        assert!(static_markdown("41/41 tests", "#2ea44f").ends_with("](https://github.com/Mattbusel/throng)"));
    }

    #[test]
    fn shields_and_markdown() {
        let v = shields("41/41 tests", "#2ea44f");
        assert_eq!(v["schemaVersion"], 1);
        assert_eq!(v["label"], LABEL);
        assert_eq!(v["color"], "2ea44f");
        assert_eq!(markdown(".github/throng-badge.svg"), "[![verified by throng](.github/throng-badge.svg)](https://github.com/Mattbusel/throng)");
    }
}
