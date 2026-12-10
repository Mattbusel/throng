//! Inline terminal rendering: output goes to the normal scrollback (no
//! alternate screen). A few "live" rows at the bottom (streaming text, swarm
//! rows, the status line) are redrawn in place; everything else is printed
//! once and stays.

use std::io::Write;

pub const RESET: &str = "\x1b[0m";
pub const DIM: &str = "\x1b[2m";
pub const BOLD: &str = "\x1b[1m";
pub const ITAL: &str = "\x1b[3m";
pub const RED: &str = "\x1b[38;5;203m";
pub const GREEN: &str = "\x1b[38;5;78m";
pub const AMBER: &str = "\x1b[38;5;215m";
pub const BLUE: &str = "\x1b[38;5;111m";
pub const VIOLET: &str = "\x1b[38;5;141m";
pub const GREY: &str = "\x1b[38;5;245m";
pub const CYAN: &str = "\x1b[38;5;116m";
pub const BG_ADD: &str = "\x1b[48;5;22m";
pub const BG_DEL: &str = "\x1b[48;5;52m";

pub fn width() -> usize {
    crossterm::terminal::size().map(|(w, _)| w as usize).unwrap_or(100).clamp(40, 400)
}

/// Visible width of a string with ANSI escapes.
pub fn visible_len(s: &str) -> usize {
    let mut n = 0;
    let mut esc = false;
    for c in s.chars() {
        if esc {
            if c.is_ascii_alphabetic() {
                esc = false;
            }
            continue;
        }
        if c == '\x1b' {
            esc = true;
            continue;
        }
        n += unicode_w(c);
    }
    n
}

fn unicode_w(c: char) -> usize {
    let u = c as u32;
    if (0x1100..=0x115F).contains(&u)
        || (0x2E80..=0xA4CF).contains(&u)
        || (0xAC00..=0xD7A3).contains(&u)
        || (0xF900..=0xFAFF).contains(&u)
        || (0xFE30..=0xFE4F).contains(&u)
        || (0xFF00..=0xFF60).contains(&u)
        || (0x1F300..=0x1FAFF).contains(&u)
    {
        2
    } else if c.is_control() {
        0
    } else {
        1
    }
}

/// Cut a styled string to `w` visible columns (escapes kept, reset appended).
pub fn clip_visible(s: &str, w: usize) -> String {
    if visible_len(s) <= w {
        return s.to_string();
    }
    let mut out = String::new();
    let mut n = 0;
    let mut esc = false;
    for c in s.chars() {
        if esc {
            out.push(c);
            if c.is_ascii_alphabetic() {
                esc = false;
            }
            continue;
        }
        if c == '\x1b' {
            esc = true;
            out.push(c);
            continue;
        }
        let cw = unicode_w(c);
        if n + cw > w.saturating_sub(1) {
            out.push('…');
            break;
        }
        n += cw;
        out.push(c);
    }
    out.push_str(RESET);
    out
}

pub fn one_line(s: &str, n: usize) -> String {
    let s = s.replace(['\n', '\r', '\t'], " ");
    if s.chars().count() <= n {
        s
    } else {
        format!("{}…", s.chars().take(n.saturating_sub(1)).collect::<String>())
    }
}

/// Permanent output above a set of live rows that are redrawn in place.
pub struct Live {
    rows: Vec<String>,
    drawn: usize,
    pub tty: bool,
}

impl Live {
    pub fn new(tty: bool) -> Live {
        Live { rows: vec![], drawn: 0, tty }
    }

    fn erase(&mut self, o: &mut impl Write) {
        if self.drawn == 0 {
            return;
        }
        let _ = write!(o, "\r\x1b[2K");
        for _ in 1..self.drawn {
            let _ = write!(o, "\x1b[1A\r\x1b[2K");
        }
        self.drawn = 0;
    }

    fn draw(&mut self, o: &mut impl Write) {
        if !self.tty || self.rows.is_empty() {
            return;
        }
        let w = width();
        let body: Vec<String> = self.rows.iter().map(|r| clip_visible(r, w.saturating_sub(1))).collect();
        let _ = write!(o, "{}", body.join("\r\n"));
        self.drawn = body.len();
    }

    /// Print lines permanently (above the live rows).
    pub fn print(&mut self, text: &str) {
        let mut o = std::io::stdout().lock();
        self.erase(&mut o);
        let nl = if self.tty { "\r\n" } else { "\n" };
        for l in text.split('\n') {
            let _ = write!(o, "{l}{RESET}{nl}");
        }
        self.draw(&mut o);
        let _ = o.flush();
    }

    pub fn set_rows(&mut self, rows: Vec<String>) {
        if !self.tty {
            self.rows = rows;
            return;
        }
        let mut o = std::io::stdout().lock();
        self.erase(&mut o);
        self.rows = rows;
        self.draw(&mut o);
        let _ = o.flush();
    }

    pub fn clear(&mut self) {
        let mut o = std::io::stdout().lock();
        self.erase(&mut o);
        self.rows.clear();
        let _ = o.flush();
    }
}

// ---------- markdown ----------

#[derive(Default, Clone)]
struct Inline {
    bold: bool,
    code: bool,
    ital: bool,
}

fn style_inline(s: &str, st: &mut Inline, base: &str) -> String {
    let mut out = String::new();
    let cs: Vec<char> = s.chars().collect();
    let mut i = 0;
    let restore = |st: &Inline, out: &mut String| {
        out.push_str(RESET);
        out.push_str(base);
        if st.bold {
            out.push_str(BOLD);
        }
        if st.ital {
            out.push_str(ITAL);
        }
        if st.code {
            out.push_str(CYAN);
        }
    };
    while i < cs.len() {
        let c = cs[i];
        if c == '`' {
            st.code = !st.code;
            restore(st, &mut out);
            i += 1;
            continue;
        }
        if st.code {
            out.push(c);
            i += 1;
            continue;
        }
        if c == '*' && cs.get(i + 1) == Some(&'*') {
            st.bold = !st.bold;
            restore(st, &mut out);
            i += 2;
            continue;
        }
        // *em* only when it hugs a word, so `a * b` stays math.
        if c == '*' && (st.ital || cs.get(i + 1).map(|n| !n.is_whitespace()).unwrap_or(false)) && (i == 0 || !cs[i - 1].is_alphanumeric() || st.ital) {
            st.ital = !st.ital;
            restore(st, &mut out);
            i += 1;
            continue;
        }
        if c == '[' {
            // [text](url) -> text (url)
            if let Some(close) = cs[i..].iter().position(|x| *x == ']') {
                let j = i + close;
                if cs.get(j + 1) == Some(&'(') {
                    if let Some(pc) = cs[j..].iter().position(|x| *x == ')') {
                        let text: String = cs[i + 1..j].iter().collect();
                        let url: String = cs[j + 2..j + pc].iter().collect();
                        out.push_str(&format!("{BLUE}{text}{RESET}{DIM} ({url}){RESET}"));
                        restore(st, &mut out);
                        i = j + pc + 1;
                        continue;
                    }
                }
            }
        }
        out.push(c);
        i += 1;
    }
    out.push_str(RESET);
    out
}

/// Wrap raw text at `w` columns on spaces.
pub fn wrap(s: &str, w: usize) -> Vec<String> {
    let w = w.max(20);
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut n = 0;
    for word in s.split(' ') {
        let wl = word.chars().count();
        if n > 0 && n + 1 + wl > w {
            out.push(std::mem::take(&mut cur));
            n = 0;
        }
        if n > 0 {
            cur.push(' ');
            n += 1;
        }
        if wl > w {
            // a very long token: hard split
            for ch in word.chars() {
                if n >= w {
                    out.push(std::mem::take(&mut cur));
                    n = 0;
                }
                cur.push(ch);
                n += 1;
            }
        } else {
            cur.push_str(word);
            n += wl;
        }
    }
    out.push(cur);
    out
}

/// Streaming markdown: feed deltas, get finished lines back.
#[derive(Default)]
pub struct Md {
    buf: String,
    code: Option<String>,
    inline: Inline,
}

impl Md {
    pub fn new() -> Md {
        Md::default()
    }

    /// Complete lines rendered so far.
    pub fn push(&mut self, delta: &str) -> Vec<String> {
        self.buf.push_str(delta);
        let mut out = Vec::new();
        while let Some(i) = self.buf.find('\n') {
            let line: String = self.buf[..i].trim_end_matches('\r').to_string();
            self.buf.drain(..=i);
            out.extend(self.line(&line));
        }
        // A long paragraph without a newline yet: emit full visual lines early.
        let w = width().saturating_sub(4);
        if self.code.is_none() && self.buf.chars().count() > w + 10 && !self.buf.starts_with('#') && !self.buf.starts_with('|') {
            let parts = wrap(&self.buf, w);
            if parts.len() > 1 {
                let keep = parts.last().cloned().unwrap_or_default();
                for p in &parts[..parts.len() - 1] {
                    out.push(format!("  {}", style_inline(p, &mut self.inline, "")));
                }
                self.buf = keep;
            }
        }
        out
    }

    /// The unfinished line as it would look now (for a live row).
    pub fn partial(&self) -> String {
        if self.buf.is_empty() {
            return String::new();
        }
        if self.code.is_some() {
            return format!("  {DIM}{}{RESET}", self.buf);
        }
        let mut st = self.inline.clone();
        format!("  {}", style_inline(&self.buf, &mut st, ""))
    }

    pub fn flush(&mut self) -> Vec<String> {
        let rest = std::mem::take(&mut self.buf);
        let mut out = if rest.is_empty() { vec![] } else { self.line(&rest) };
        if self.code.take().is_some() {
            out.push(String::new());
        }
        self.inline = Inline::default();
        out
    }

    fn line(&mut self, raw: &str) -> Vec<String> {
        let w = width().saturating_sub(4);
        let t = raw.trim_start();
        if t.starts_with("```") {
            if self.code.is_some() {
                self.code = None;
                return vec![];
            }
            self.code = Some(t.trim_start_matches('`').trim().to_ascii_lowercase());
            return vec![];
        }
        if let Some(lang) = &self.code {
            return vec![format!("    {}", highlight(raw, lang))];
        }
        self.inline = Inline::default();
        if t.is_empty() {
            return vec![String::new()];
        }
        let hashes = t.chars().take_while(|c| *c == '#').count();
        if (1..=6).contains(&hashes) && t[hashes..].starts_with(' ') {
            let text = t[hashes..].trim();
            let color = if hashes <= 2 { VIOLET } else { BLUE };
            return vec![format!("  {BOLD}{color}{}{RESET}", style_inline(text, &mut Inline::default(), &format!("{BOLD}{color}")))];
        }
        if t == "---" || t == "***" || t == "___" {
            return vec![format!("  {GREY}{}{RESET}", "─".repeat(w.min(60)))];
        }
        if let Some(q) = t.strip_prefix("> ").or_else(|| t.strip_prefix('>')) {
            return wrap(q, w.saturating_sub(4)).into_iter().map(|l| format!("  {GREY}│{RESET} {DIM}{}{RESET}", style_inline(&l, &mut self.inline, DIM))).collect();
        }
        let indent = raw.len() - t.len();
        let pad = " ".repeat(indent.min(12));
        // bullets and numbered lists with hanging indent
        let (marker, body) = if let Some(b) = t.strip_prefix("- [ ] ").or_else(|| t.strip_prefix("* [ ] ")) {
            ("☐ ".to_string(), b)
        } else if let Some(b) = t.strip_prefix("- [x] ").or_else(|| t.strip_prefix("* [x] ")) {
            (format!("{GREEN}☑{RESET} "), b)
        } else if let Some(b) = t.strip_prefix("- ").or_else(|| t.strip_prefix("* ")).or_else(|| t.strip_prefix("+ ")) {
            (format!("{GREY}•{RESET} "), b)
        } else {
            let digits = t.chars().take_while(|c| c.is_ascii_digit()).count();
            if digits > 0 && digits < 4 && t[digits..].starts_with(". ") {
                (format!("{GREY}{}{RESET} ", &t[..digits + 1]), &t[digits + 2..])
            } else {
                (String::new(), t)
            }
        };
        if t.starts_with('|') {
            // tables: keep as is, dim the separators
            let row = if t.chars().all(|c| matches!(c, '|' | '-' | ':' | ' ')) { format!("{GREY}{t}{RESET}") } else { style_inline(t, &mut self.inline, "") };
            return vec![format!("  {pad}{row}")];
        }
        let hang = visible_len(&marker);
        let lines = wrap(body, w.saturating_sub(indent + hang).max(20));
        lines
            .into_iter()
            .enumerate()
            .map(|(i, l)| {
                let lead = if i == 0 { marker.clone() } else { " ".repeat(hang) };
                format!("  {pad}{lead}{}", style_inline(&l, &mut self.inline, ""))
            })
            .collect()
    }
}

// ---------- syntax color ----------

fn keywords(lang: &str) -> &'static [&'static str] {
    match lang {
        "rust" | "rs" => &[
            "fn", "let", "mut", "pub", "struct", "enum", "impl", "trait", "use", "mod", "match", "if", "else", "for", "while", "loop", "return", "async", "await", "move", "ref", "self", "Self",
            "crate", "super", "where", "const", "static", "type", "dyn", "as", "in", "break", "continue", "unsafe", "true", "false", "Some", "None", "Ok", "Err",
        ],
        "python" | "py" => &[
            "def", "class", "import", "from", "return", "if", "elif", "else", "for", "while", "in", "not", "and", "or", "is", "with", "as", "try", "except", "finally", "raise", "lambda", "yield",
            "async", "await", "pass", "None", "True", "False", "self",
        ],
        "go" => &[
            "func",
            "package",
            "import",
            "return",
            "if",
            "else",
            "for",
            "range",
            "var",
            "const",
            "type",
            "struct",
            "interface",
            "map",
            "chan",
            "go",
            "defer",
            "select",
            "switch",
            "case",
            "nil",
            "true",
            "false",
            "err",
        ],
        "sh" | "bash" | "shell" | "console" | "powershell" | "ps1" | "cmd" => {
            &["if", "then", "else", "fi", "for", "do", "done", "while", "case", "esac", "function", "export", "echo", "cd", "cargo", "git", "npm", "throng"]
        }
        "json" | "toml" | "yaml" | "yml" => &["true", "false", "null"],
        _ => &[
            "function",
            "const",
            "let",
            "var",
            "return",
            "if",
            "else",
            "for",
            "while",
            "class",
            "import",
            "export",
            "from",
            "async",
            "await",
            "new",
            "this",
            "interface",
            "type",
            "extends",
            "implements",
            "public",
            "private",
            "static",
            "void",
            "int",
            "string",
            "true",
            "false",
            "null",
            "undefined",
        ],
    }
}

/// Light syntax color for one line of code.
pub fn highlight(line: &str, lang: &str) -> String {
    let kw = keywords(lang);
    let comment = match lang {
        "python" | "py" | "sh" | "bash" | "shell" | "toml" | "yaml" | "yml" | "ruby" | "rb" | "powershell" | "ps1" => "#",
        "sql" | "lua" => "--",
        _ => "//",
    };
    let cs: Vec<char> = line.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < cs.len() {
        let c = cs[i];
        let rest: String = cs[i..].iter().take(comment.len()).collect();
        if rest == comment {
            out.push_str(GREY);
            out.extend(&cs[i..]);
            out.push_str(RESET);
            break;
        }
        if c == '"' || c == '\'' && lang != "rust" && lang != "rs" {
            let q = c;
            let mut j = i + 1;
            while j < cs.len() && cs[j] != q {
                if cs[j] == '\\' {
                    j += 1;
                }
                j += 1;
            }
            let end = (j + 1).min(cs.len());
            out.push_str(GREEN);
            out.extend(&cs[i..end]);
            out.push_str(RESET);
            i = end;
            continue;
        }
        if c.is_ascii_digit() && (i == 0 || !(cs[i - 1].is_alphanumeric() || cs[i - 1] == '_')) {
            let mut j = i;
            while j < cs.len() && (cs[j].is_ascii_alphanumeric() || cs[j] == '.' || cs[j] == '_') {
                j += 1;
            }
            out.push_str(AMBER);
            out.extend(&cs[i..j]);
            out.push_str(RESET);
            i = j;
            continue;
        }
        if c.is_alphabetic() || c == '_' {
            let mut j = i;
            while j < cs.len() && (cs[j].is_alphanumeric() || cs[j] == '_') {
                j += 1;
            }
            let word: String = cs[i..j].iter().collect();
            if kw.contains(&word.as_str()) {
                out.push_str(&format!("{VIOLET}{word}{RESET}"));
            } else if word.chars().next().map(|f| f.is_uppercase()).unwrap_or(false) && lang != "sh" {
                out.push_str(&format!("{BLUE}{word}{RESET}"));
            } else if cs.get(j) == Some(&'(') || cs.get(j) == Some(&'!') {
                out.push_str(&format!("{AMBER}{word}{RESET}"));
            } else {
                out.push_str(&word);
            }
            i = j;
            continue;
        }
        out.push(c);
        i += 1;
    }
    out
}

// ---------- diffs and badges ----------

/// A unified diff as colored rows with line numbers, at most `max` rows.
pub fn diff_rows(diff: &str, max: usize) -> Vec<String> {
    let mut out = Vec::new();
    let (mut old_n, mut new_n) = (0usize, 0usize);
    let mut shown = 0;
    let total = diff.lines().filter(|l| !l.starts_with("---") && !l.starts_with("+++")).count();
    for l in diff.lines() {
        if l.starts_with("---") || l.starts_with("+++") {
            continue;
        }
        if shown >= max {
            out.push(format!("      {DIM}… {} more lines (/diff){RESET}", total - shown));
            break;
        }
        if let Some(h) = l.strip_prefix("@@") {
            // @@ -a,b +c,d @@
            let toks: Vec<&str> = h.split_whitespace().collect();
            let num = |t: &str| t.trim_start_matches(['-', '+']).split(',').next().and_then(|x| x.parse::<usize>().ok()).unwrap_or(1);
            if toks.len() >= 2 {
                old_n = num(toks[0]);
                new_n = num(toks[1]);
            }
            if shown > 0 {
                out.push(format!("      {GREY}⋮{RESET}"));
            }
            continue;
        }
        let (num, sign, color, bg) = if let Some(_t) = l.strip_prefix('+') {
            new_n += 1;
            (new_n - 1, '+', GREEN, BG_ADD)
        } else if let Some(_t) = l.strip_prefix('-') {
            old_n += 1;
            (old_n - 1, '-', RED, BG_DEL)
        } else {
            old_n += 1;
            new_n += 1;
            (new_n - 1, ' ', DIM, "")
        };
        let text = if l.is_empty() { "" } else { &l[1..] };
        out.push(format!("    {GREY}{num:>4}{RESET} {bg}{color}{sign} {text}{RESET}"));
        shown += 1;
    }
    out
}

/// `pass test · 41 ok · cache hit · 0 ms`
pub fn check_badge(c: &throng_harness::events::CheckBrief) -> String {
    let passed: u32 = c.units.iter().map(|u| u.passed).sum();
    let failed: u32 = c.units.iter().map(|u| u.failed).sum();
    let (col, word) = if c.ok { (GREEN, "pass") } else { (RED, "fail") };
    let how = match c.outcome.as_str() {
        "hit" => "cache hit".to_string(),
        "coalesced" => "shared run".to_string(),
        "remote hit" => "remote cache hit".to_string(),
        "partial" => format!("{} of {} units cached", c.units.iter().filter(|u| u.cached).count(), c.units.len()),
        _ => "ran".to_string(),
    };
    let counts = if passed + failed > 0 { format!(" · {passed} ok{}", if failed > 0 { format!(", {failed} failing") } else { String::new() }) } else { String::new() };
    format!("{col}{BOLD}{word}{RESET} {DIM}{}{counts} · {how} · {} ms{RESET}", c.profile, c.wait_ms)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markdown_lines() {
        let mut m = Md::new();
        let mut out = m.push("# Title\nSome **bold** and `code`.\n- item one\n```rust\nfn main() {}\n```\n");
        out.extend(m.flush());
        let plain: Vec<String> = out.iter().map(|l| strip(l)).collect();
        assert_eq!(plain[0].trim(), "Title");
        assert_eq!(plain[1].trim(), "Some bold and code.");
        assert_eq!(plain[2].trim(), "• item one");
        assert_eq!(plain[3].trim(), "fn main() {}");
        assert!(out[3].contains(VIOLET), "keyword colored");
        assert_eq!(visible_len(&format!("{RED}ab{RESET}")), 2);
        assert_eq!(strip(&clip_visible(&format!("{RED}abcdef{RESET}"), 4)), "abc…");
        let rows = diff_rows("--- a/x\n+++ b/x\n@@ -1,2 +1,2 @@\n keep\n-old\n+new\n", 10);
        assert_eq!(rows.len(), 3);
        assert!(strip(&rows[1]).contains("- old") && strip(&rows[2]).contains("+ new"));
    }

    fn strip(s: &str) -> String {
        let mut out = String::new();
        let mut esc = false;
        for c in s.chars() {
            if esc {
                if c.is_ascii_alphabetic() {
                    esc = false;
                }
                continue;
            }
            if c == '\x1b' {
                esc = true;
                continue;
            }
            out.push(c);
        }
        out
    }
}
