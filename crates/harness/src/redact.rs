//! Secret redaction: masks API keys, tokens, private keys and the values of
//! secret-looking environment variables wherever text leaves the agent loop
//! (tool output, events, session files, worker transcripts).

use regex::{Captures, Regex};
use std::borrow::Cow;
use std::sync::LazyLock;

/// Shapes with a fixed marker, in one alternation (leftmost match wins; the
/// capture group that matched names the marker).
const SHAPES: &[(&str, &str)] = &[
    ("private-key", r"-----BEGIN [A-Z ]*PRIVATE KEY-----[\s\S]*?(?:-----END [A-Z ]*PRIVATE KEY-----|\z)"),
    ("anthropic-key", r"sk-ant-[A-Za-z0-9_\-]{8,}"),
    ("openai-key", r"sk-(?:proj-)?[A-Za-z0-9_\-]{20,}"),
    ("github-token", r"gh[pos]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,}"),
    ("aws-key", r"\bAKIA[0-9A-Z]{16}\b"),
    ("google-key", r"AIza[0-9A-Za-z_\-]{35}"),
    ("stripe-key", r"\b(?:sk|rk)_(?:live|test)_[0-9A-Za-z]{10,}"),
    ("slack-token", r"xox[abp]-[A-Za-z0-9\-]{10,}"),
];

static SHAPE_RE: LazyLock<Regex> = LazyLock::new(|| {
    let alts: Vec<String> = SHAPES.iter().enumerate().map(|(i, (_, p))| format!("(?P<s{i}>{p})")).collect();
    Regex::new(&alts.join("|")).expect("shape regex")
});

static BEARER_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\b(bearer\s+)([A-Za-z0-9._~+/=\-]{16,})").expect("bearer regex"));

static GENERIC_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)(["']?([A-Za-z0-9_\-.]*(?:api[_-]?key|secret|passw(?:or)?d|passwd|token|auth[_-]?key|private[_-]?key|access[_-]?key|credential)[A-Za-z0-9_\-.]*)["']?\s*[:=]\s*)("[^"\s]{8,}"|'[^'\s]{8,}'|[A-Za-z0-9_\-+/=.:~]{8,})"#,
    )
    .expect("generic regex")
});

static ENV_VALUES: LazyLock<Vec<String>> = LazyLock::new(|| {
    let mut v: Vec<String> = std::env::vars()
        .filter(|(k, val)| {
            let k = k.to_uppercase();
            val.chars().count() >= 8 && (k.ends_with("_KEY") || k.ends_with("_TOKEN") || k.ends_with("_SECRET") || k.ends_with("_PASSWORD") || k.contains("API_KEY"))
        })
        .map(|(_, v)| v)
        .collect();
    v.sort_by_key(|s| std::cmp::Reverse(s.len()));
    v.dedup();
    v
});

fn marker(label: &str) -> String {
    format!("[redacted:{label}]")
}

/// Mask secrets in `text`. Borrows when nothing needed masking.
pub fn redact(text: &str) -> Cow<'_, str> {
    let mut cur: Cow<str> = Cow::Borrowed(text);
    if text.len() < 8 {
        return cur;
    }
    for v in ENV_VALUES.iter() {
        if cur.contains(v.as_str()) {
            cur = Cow::Owned(cur.replace(v.as_str(), &marker("env-secret")));
        }
    }
    if SHAPE_RE.is_match(&cur) {
        let r = SHAPE_RE.replace_all(&cur, |c: &Captures| {
            let label = (0..SHAPES.len()).find(|i| c.name(&format!("s{i}")).is_some()).map(|i| SHAPES[i].0).unwrap_or("secret");
            marker(label)
        });
        cur = Cow::Owned(r.into_owned());
    }
    if cur.len() >= 16 && cur.as_bytes().windows(6).any(|w| w.eq_ignore_ascii_case(b"bearer")) {
        if BEARER_RE.is_match(&cur) {
            cur = Cow::Owned(BEARER_RE.replace_all(&cur, |c: &Captures| format!("{}{}", &c[1], marker("bearer-token"))).into_owned());
        }
    }
    if GENERIC_RE.is_match(&cur) {
        let changed = std::cell::Cell::new(false);
        let r = GENERIC_RE.replace_all(&cur, |c: &Captures| {
            let whole = c.get(0).unwrap();
            let key = c[2].to_lowercase();
            let val = &c[3];
            let inner = val.trim_matches(|ch| ch == '"' || ch == '\'');
            let quoted = inner.len() != val.len();
            let after = cur[whole.end()..].chars().next();
            let ident_like = key.ends_with("tokens") || key.ends_with("count") || key.ends_with("_len") || key.ends_with("_type") || key.ends_with("_name");
            let keep = inner.starts_with("[redacted:")
                || ident_like
                || (!quoted && (!inner.chars().any(|ch| ch.is_ascii_digit()) || matches!(after, Some('(') | Some('<'))))
                || (quoted && inner.starts_with("${"));
            if keep {
                whole.as_str().to_string()
            } else {
                changed.set(true);
                let q = if quoted { &val[..1] } else { "" };
                format!("{}{q}{}{q}", &c[1], marker("secret"))
            }
        });
        if changed.get() {
            cur = Cow::Owned(r.into_owned());
        }
    }
    cur
}

/// Redact every string inside a JSON value, in place.
pub fn redact_json(v: &mut serde_json::Value) {
    match v {
        serde_json::Value::String(s) => {
            if let Cow::Owned(n) = redact(s) {
                *s = n;
            }
        }
        serde_json::Value::Array(a) => a.iter_mut().for_each(redact_json),
        serde_json::Value::Object(o) => o.iter_mut().for_each(|(_, x)| redact_json(x)),
        _ => {}
    }
}

/// Redact the text fields of an event.
pub fn redact_event(e: &mut crate::events::SwarmEvent) {
    use crate::events::SwarmEvent as E;
    fn r(s: &mut String) {
        if let Cow::Owned(n) = redact(s) {
            *s = n;
        }
    }
    match e {
        E::SwarmStarted { goal, .. } => r(goal),
        E::AgentSpawned { task, .. } => r(task),
        E::AgentState { detail, .. } => r(detail),
        E::Token { text, .. } => r(text),
        E::ToolCall { args, .. } => r(args),
        E::ToolResult { preview, diff, .. } => {
            r(preview);
            if let Some(d) = diff {
                r(d);
            }
        }
        E::Check { check, .. } => redact_check(check),
        E::Bus { message } => r(&mut message.text),
        E::AgentDone { summary, .. } => r(summary),
        E::Merge { detail, .. } => r(detail),
        E::ToolRequested { why, install, .. } => {
            r(why);
            r(install);
        }
        E::Learned { lessons, .. } => lessons.iter_mut().for_each(r),
        E::Log { text, .. } => r(text),
        E::SwarmDone { summary, verified, .. } => {
            r(summary);
            if let Some(c) = verified {
                redact_check(c);
            }
        }
        _ => {}
    }
}

fn redact_check(c: &mut crate::events::CheckBrief) {
    if let Cow::Owned(n) = redact(&c.summary) {
        c.summary = n;
    }
    for u in &mut c.units {
        if let Cow::Owned(n) = redact(&u.output_tail) {
            u.output_tail = n;
        }
    }
}

/// Whether `s` contains something shaped like a secret key (not the generic key=value form).
pub fn has_key_shape(s: &str) -> bool {
    SHAPE_RE.is_match(s)
}

/// Warning text when a unified patch adds a line containing a key shape.
pub fn patch_warning(patch: &str) -> Option<String> {
    let mut files = Vec::new();
    let mut cur = String::new();
    for l in patch.lines() {
        if let Some(f) = l.strip_prefix("+++ ") {
            cur = f.trim_start_matches("b/").to_string();
        } else if l.starts_with('+') && has_key_shape(l) && !files.contains(&cur) {
            files.push(cur.clone());
        }
    }
    if files.is_empty() {
        None
    } else {
        Some(format!("WARNING: the patch adds what looks like a secret key in: {}. Review before applying.", files.join(", ")))
    }
}
