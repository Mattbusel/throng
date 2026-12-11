//! Small text utilities: locating lines in source files and loosening
//! JSON-with-comments so it can be parsed by serde_json.

/// Find the first 1-based line at or after `from` (1-based) containing `needle`.
pub fn find_line_from(text: &str, from: usize, needle: &str) -> Option<usize> {
    if needle.is_empty() {
        return None;
    }
    text.lines()
        .enumerate()
        .skip(from.saturating_sub(1))
        .find(|(_, l)| l.contains(needle))
        .map(|(i, _)| i + 1)
}

/// Find the first 1-based line at or after `from` matching a predicate.
pub fn find_line_where(text: &str, from: usize, pred: impl Fn(&str) -> bool) -> Option<usize> {
    text.lines()
        .enumerate()
        .skip(from.saturating_sub(1))
        .find(|(_, l)| pred(l))
        .map(|(i, _)| i + 1)
}

/// Locate a nested position by finding each needle in turn, each one searched
/// from the line of the previous match. Needles that are not found are
/// skipped. Returns the line of the last match, or 1.
pub fn locate(text: &str, needles: &[&str]) -> usize {
    locate_from(text, 1, needles)
}

/// Like [`locate`], starting at a given line.
pub fn locate_from(text: &str, from: usize, needles: &[&str]) -> usize {
    let mut cur = from.max(1);
    for n in needles {
        if let Some(l) = find_line_from(text, cur, n) {
            cur = l;
        }
    }
    cur
}

/// Return the 1-based line `n` of `text`, if it exists.
pub fn line_at(text: &str, n: usize) -> Option<&str> {
    if n == 0 {
        return None;
    }
    text.lines().nth(n - 1)
}

/// Remove `//` and `/* */` comments and trailing commas from JSONC text,
/// preserving line structure (so line numbers stay correct).
pub fn strip_jsonc(src: &str) -> String {
    let b: Vec<char> = src.chars().collect();
    let mut out = String::with_capacity(src.len());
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
            if c == '"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        if c == '"' {
            in_str = true;
            out.push(c);
            i += 1;
            continue;
        }
        if c == '/' && i + 1 < b.len() && b[i + 1] == '/' {
            while i < b.len() && b[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if c == '/' && i + 1 < b.len() && b[i + 1] == '*' {
            i += 2;
            while i + 1 < b.len() && !(b[i] == '*' && b[i + 1] == '/') {
                if b[i] == '\n' {
                    out.push('\n');
                }
                i += 1;
            }
            i += 2;
            continue;
        }
        out.push(c);
        i += 1;
    }
    // Drop trailing commas before a closing bracket/brace.
    let chars: Vec<char> = out.chars().collect();
    let mut res = String::with_capacity(out.len());
    let mut in_str = false;
    let mut k = 0;
    while k < chars.len() {
        let c = chars[k];
        if in_str {
            res.push(c);
            if c == '\\' && k + 1 < chars.len() {
                res.push(chars[k + 1]);
                k += 2;
                continue;
            }
            if c == '"' {
                in_str = false;
            }
            k += 1;
            continue;
        }
        if c == '"' {
            in_str = true;
        }
        if c == ',' {
            let mut j = k + 1;
            while j < chars.len() && chars[j].is_whitespace() {
                j += 1;
            }
            if j < chars.len() && (chars[j] == '}' || chars[j] == ']') {
                k += 1;
                continue;
            }
        }
        res.push(c);
        k += 1;
    }
    res
}

/// Parse JSON, falling back to JSONC (comments / trailing commas).
pub fn parse_json_lenient(text: &str) -> Option<serde_json::Value> {
    serde_json::from_str(text)
        .ok()
        .or_else(|| serde_json::from_str(&strip_jsonc(text)).ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locate_nested() {
        let t = "a:\n  b:\n    c: 1\nb:\n  c: 2\n";
        assert_eq!(locate(t, &["b:", "c:"]), 3);
        assert_eq!(locate(t, &["missing", "c: 2"]), 5);
    }

    #[test]
    fn jsonc() {
        let t = "{\n // hi\n \"a\": \"//x\", /* c */\n \"b\": [1,2,],\n}\n";
        let v = parse_json_lenient(t).unwrap();
        assert_eq!(v["a"], "//x");
        assert_eq!(strip_jsonc(t).lines().count(), t.lines().count());
    }
}
