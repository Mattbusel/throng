//! Context compaction for long sessions. Past ~80% of the model's window the
//! older turns are summarized by the model into a structured digest (goal,
//! decisions, files, checks, open todos, dead ends); the last turns stay
//! verbatim and big tool outputs keep their head and tail. The todo list and
//! the files with unapplied edits are appended from session state, so they
//! survive compaction even when the summary misses them.

use super::Todo;
use crate::llm::{Message, Role};

pub const DIGEST_MARK: &str = "[throng: summary of the earlier conversation, written when the context filled up]";

pub const SUMMARY_PROMPT: &str = "You compress a coding session transcript so the work can continue from your summary alone. Write these sections, each short and specific (file paths, function names, commands, numbers). Do not invent anything.
## Goal
What the user wants overall, and what they asked for most recently.
## Decisions
Choices made and why.
## Files
Every file read or changed, one line each: `path`: what matters about it.
## Checks
The latest check results: pass or fail, failing tests, the key error.
## Open todos
What is left to do.
## Dead ends
Approaches that failed and why, so they are not repeated.";

/// Rough token count (4 characters per token).
pub fn approx_tokens(msgs: &[Message]) -> u64 {
    (msgs.iter().map(|m| m.content.len() + m.tool_calls.iter().map(|c| c.args.to_string().len() + c.name.len()).sum::<usize>()).sum::<usize>() / 4) as u64
}

/// First `head` and last `tail` lines' worth of a long text, with a marker.
pub fn head_tail(s: &str, limit: usize) -> String {
    if s.len() <= limit {
        return s.to_string();
    }
    let lines: Vec<&str> = s.lines().collect();
    let budget = limit / 2;
    let mut head = Vec::new();
    let mut used = 0;
    for l in &lines {
        if used + l.len() + 1 > budget {
            break;
        }
        used += l.len() + 1;
        head.push(*l);
    }
    let mut tail = Vec::new();
    used = 0;
    for l in lines.iter().rev() {
        if used + l.len() + 1 > budget || head.len() + tail.len() >= lines.len() {
            break;
        }
        used += l.len() + 1;
        tail.push(*l);
    }
    tail.reverse();
    let cut = lines.len().saturating_sub(head.len() + tail.len());
    if head.is_empty() && tail.is_empty() {
        let h: String = s.chars().take(budget).collect();
        let t: String = s.chars().rev().take(budget).collect::<String>().chars().rev().collect();
        return format!("{h}\n[... {} characters cut to save context ...]\n{t}", s.len().saturating_sub(2 * budget));
    }
    format!("{}\n[... {cut} lines cut to save context ...]\n{}", head.join("\n"), tail.join("\n"))
}

/// Shorten tool outputs longer than `limit` characters in `msgs`.
pub fn shrink_tool_outputs(msgs: &mut [Message], limit: usize) -> usize {
    let mut n = 0;
    for m in msgs.iter_mut() {
        let is_result = m.role == Role::Tool || (m.role == Role::User && m.content.starts_with("[tool result"));
        if is_result && m.content.len() > limit {
            m.content = head_tail(&m.content, limit);
            n += 1;
        }
    }
    n
}

/// Index where the kept tail starts: at least `keep` messages, and never in
/// the middle of an assistant tool call and its results.
pub fn cut_point(msgs: &[Message], keep: usize) -> usize {
    if msgs.len() <= keep {
        return 0;
    }
    let mut c = msgs.len() - keep;
    while c > 0 && msgs[c].role == Role::Tool {
        c -= 1;
    }
    c
}

/// The conversation after compaction: the digest first, merged into the
/// first kept user message so roles keep alternating.
pub fn with_digest(digest: &str, mut tail: Vec<Message>) -> Vec<Message> {
    let text = format!("{DIGEST_MARK}\n{digest}");
    match tail.first_mut() {
        Some(m) if m.role == Role::User => {
            m.content = format!("{text}\n\n---\n\n{}", m.content);
            tail
        }
        _ => {
            let mut v = vec![Message::user(text)];
            v.extend(tail);
            v
        }
    }
}

/// Transcript text for the summarizer; long contents keep head and tail.
pub fn render_transcript(msgs: &[Message], per_msg: usize) -> String {
    let mut s = String::new();
    for m in msgs {
        let who = match m.role {
            Role::System => "system",
            Role::User => "user",
            Role::Assistant => "assistant",
            Role::Tool => "tool result",
        };
        s.push_str(&format!("### {who}\n{}\n", head_tail(&m.content, per_msg)));
        for c in &m.tool_calls {
            let a = c.args.to_string();
            s.push_str(&format!("(tool call {} {})\n", c.name, head_tail(&a, 600)));
        }
    }
    s
}

/// A digest built without a model, when the summary call fails.
pub fn fallback_digest(msgs: &[Message]) -> String {
    let asks: Vec<String> = msgs
        .iter()
        .filter(|m| m.role == Role::User && !m.content.starts_with("[tool result") && !m.content.starts_with("[throng"))
        .map(|m| format!("- {}", m.content.lines().next().unwrap_or("").chars().take(200).collect::<String>()))
        .collect();
    let mut files: Vec<String> = Vec::new();
    for m in msgs {
        for c in &m.tool_calls {
            if let Some(p) = c.args.get("path").and_then(|v| v.as_str()) {
                let tag = format!("`{p}` ({})", c.name);
                if !files.contains(&tag) {
                    files.push(tag);
                }
            }
        }
    }
    let checks: Vec<String> = msgs
        .iter()
        .filter(|m| m.role == Role::Tool && (m.content.contains("PASS") || m.content.contains("FAIL")))
        .map(|m| m.content.lines().next().unwrap_or("").chars().take(200).collect())
        .collect();
    let mut s = String::from("## Goal\n");
    s.push_str(&asks.join("\n"));
    s.push_str("\n## Files\n");
    s.push_str(&files.iter().map(|f| format!("- {f}")).collect::<Vec<_>>().join("\n"));
    if let Some(c) = checks.last() {
        s.push_str(&format!("\n## Checks\n- latest: {c}"));
    }
    s
}

/// Facts from session state that must survive compaction verbatim.
pub fn session_facts(todos: &[Todo], pending: &[String]) -> String {
    let mut s = String::new();
    if !todos.is_empty() {
        s.push_str("\n## Todo list (current)\n");
        for t in todos {
            s.push_str(&format!("- [{}] {}\n", t.mark(), t.text));
        }
    }
    if !pending.is_empty() {
        s.push_str(&format!("\n## Unapplied edits in the session workspace\n{}\n", pending.iter().map(|p| format!("- {p}")).collect::<Vec<_>>().join("\n")));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::ToolCall;

    #[test]
    fn head_tail_and_cut_points_keep_pairs() {
        let big: String = (0..2000).map(|i| format!("line {i}\n")).collect();
        let h = head_tail(&big, 1000);
        assert!(h.len() < 1200 && h.contains("line 0") && h.contains("line 1999") && h.contains("lines cut"));
        let msgs = vec![
            Message::user("task"),
            Message::assistant("", vec![ToolCall { id: "1".into(), name: "read_file".into(), args: serde_json::json!({"path": "a.rs"}) }], None),
            Message::tool("1", "x"),
            Message::assistant("", vec![ToolCall { id: "2".into(), name: "check".into(), args: serde_json::json!({}) }], None),
            Message::tool("2", "PASS"),
            Message::assistant("done", vec![], None),
        ];
        // keep 2 would start at the tool result "2": move back to its call.
        assert_eq!(cut_point(&msgs, 2), 3);
        assert_eq!(cut_point(&msgs, 10), 0);
        let out = with_digest("D", msgs[3..].to_vec());
        assert_eq!(out[0].role, Role::User);
        assert!(out[0].content.contains(DIGEST_MARK));
        let fb = fallback_digest(&msgs);
        assert!(fb.contains("`a.rs` (read_file)") && fb.contains("PASS"));
    }
}
