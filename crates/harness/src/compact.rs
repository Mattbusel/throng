//! Context compaction: keeps long agent runs inside the model's window.
//!
//! Two mechanisms work together:
//!
//! * **Clipping.** A tool output over the size limit is stored whole in the
//!   agent's notes and enters the transcript as head + tail with a marker
//!   saying how many lines were cut ([`shrink_tool_output`]).
//! * **Compaction.** When the transcript passes ~80% of the context budget,
//!   the older turns (everything except the system prompt, the original task
//!   and the last [`KEEP_RECENT`] messages) are summarized by the same model
//!   into a structured digest, inserted as one user message that starts with
//!   [`SUMMARY_TAG`] ([`compact`]). If that model call fails, the oldest tool
//!   calls and their results are dropped first, then other old messages; the
//!   system prompt and the task are never dropped.
//!
//! An assistant message that made tool calls and the tool results that answer
//! it are one unit: they are always kept or dropped together, so a provider
//! never sees a tool result without the call it answers.

use crate::events::SwarmEvent;
use crate::llm::sched::{BudgetState, LlmScheduler};
use crate::llm::{ChatRequest, Message, Role};
use std::future::Future;
use std::ops::Range;

/// Largest tool output (in chars) that enters the transcript unclipped.
pub const TOOL_OUTPUT_LIMIT: usize = 12_000;
/// Messages at the end of the transcript that compaction always keeps.
pub const KEEP_RECENT: usize = 6;
/// Compaction starts when the transcript passes this share of the budget.
pub const COMPACT_AT_PERCENT: usize = 80;
/// The fallback (dropping old turns) trims down to this share of the budget,
/// so the next steps have room before compaction is needed again.
pub const TRIM_TO_PERCENT: usize = 60;
/// First words of the user message that holds a compaction digest.
pub const SUMMARY_TAG: &str = "[compaction summary]";
/// First words of the user message left behind when old turns were dropped.
pub const TRIMMED_TAG: &str = "[context trimmed]";

/// The outcome of one compaction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Compaction {
    pub before_chars: usize,
    pub after_chars: usize,
    /// The older turns were replaced by a model-written digest.
    pub summarized: bool,
    /// Messages dropped by the fallback (0 when the digest worked).
    pub dropped: usize,
    /// Why the digest was not used, when it was not.
    pub summary_error: Option<String>,
}

/// Rough size of a transcript: message text plus tool call arguments.
pub fn approx_chars(msgs: &[Message]) -> usize {
    msgs.iter().map(msg_chars).sum()
}

fn msg_chars(m: &Message) -> usize {
    m.content.len() + m.tool_calls.iter().map(|c| c.args.to_string().len() + c.name.len()).sum::<usize>()
}

/// A tool result: a native tool message, or a text-protocol result a user message carries.
pub fn is_tool_result(m: &Message) -> bool {
    m.role == Role::Tool || (m.role == Role::User && m.content.starts_with("[tool result"))
}

/// A digest written by an earlier compaction.
pub fn is_summary(m: &Message) -> bool {
    m.role == Role::User && m.content.starts_with(SUMMARY_TAG)
}

/// The tool output limit for a context budget: an eighth of the budget,
/// between 2,000 and [`TOOL_OUTPUT_LIMIT`] chars.
pub fn tool_output_limit(budget_chars: usize) -> usize {
    (budget_chars / 8).clamp(2_000, TOOL_OUTPUT_LIMIT)
}

/// Has the transcript passed the compaction threshold of `budget_chars`?
pub fn needs_compaction(msgs: &[Message], budget_chars: usize) -> bool {
    approx_chars(msgs).saturating_mul(100) > budget_chars.saturating_mul(COMPACT_AT_PERCENT)
}

/// Head and tail of `content` in about `limit` chars, with a marker between
/// them saying how many lines (and chars) were cut. `note` is the number of
/// the note that holds the whole output, if it was saved. None if `content`
/// already fits.
pub fn clip_output(content: &str, limit: usize, note: Option<usize>) -> Option<String> {
    let total_chars = content.chars().count();
    if total_chars <= limit {
        return None;
    }
    let lines: Vec<&str> = content.lines().collect();
    let side = (limit * 2 / 5).max(1);
    let len = |l: &str| l.chars().count() + 1;

    let mut head_n = 0;
    let mut used = 0;
    for l in &lines {
        if used + len(l) > side {
            break;
        }
        used += len(l);
        head_n += 1;
    }
    let mut head: Vec<String> = lines[..head_n].iter().map(|l| l.to_string()).collect();
    // A first line longer than the whole head budget is kept in part.
    let head_partial = head_n == 0 && !lines.is_empty();
    if head_partial {
        head.push(lines[0].chars().take(side).collect());
    }
    let tail_floor = head_n + head_partial as usize;

    let mut tail_n = 0;
    used = 0;
    for l in lines[tail_floor..].iter().rev() {
        if used + len(l) > side {
            break;
        }
        used += len(l);
        tail_n += 1;
    }
    let mut tail: Vec<String> = lines[lines.len() - tail_n..].iter().map(|l| l.to_string()).collect();
    if tail_n == 0 && lines.len() > tail_floor {
        let last = lines[lines.len() - 1];
        let n = last.chars().count();
        tail.push(last.chars().skip(n.saturating_sub(side)).collect());
    }

    let kept_chars: usize = head.iter().chain(tail.iter()).map(|l| l.chars().count() + 1).sum();
    let cut_lines = lines.len() - head_n - tail_n;
    let cut_chars = total_chars.saturating_sub(kept_chars);
    let saved = match note {
        Some(n) => format!("; the whole output is saved in your notes as note {n}"),
        None => String::new(),
    };
    let marker = format!("[... {cut_lines} lines cut ({cut_chars} chars) to fit the context{saved}. Use a narrower read or search to see the cut part ...]");
    let mut out = head.join("\n");
    out.push('\n');
    out.push_str(&marker);
    if !tail.is_empty() {
        out.push('\n');
        out.push_str(&tail.join("\n"));
    }
    Some(out)
}

/// The text a tool output takes in the transcript. Output within `limit`
/// chars is returned unchanged; larger output is pushed whole onto `notes`
/// (prefixed by `label`) and clipped to head + tail + a marker that names
/// the note.
pub fn shrink_tool_output(label: &str, content: &str, limit: usize, notes: &mut Vec<String>) -> String {
    if content.chars().count() <= limit {
        return content.to_string();
    }
    notes.push(format!("{label}\n{content}"));
    let n = notes.len();
    clip_output(content, limit, Some(n)).unwrap_or_else(|| content.to_string())
}

/// Messages at the start that compaction never touches: the system prompt(s)
/// and the original task (the first user message).
pub fn head_len(msgs: &[Message]) -> usize {
    match msgs.iter().position(|m| m.role == Role::User) {
        // A swarm agent's task is a second leading user message (the first is
        // the shared goal); it is part of the original task too.
        Some(i) => match msgs.get(i + 1) {
            Some(n) if n.role == Role::User && !is_summary(n) && !n.content.starts_with(TRIMMED_TAG) => i + 2,
            _ => i + 1,
        },
        None => msgs.iter().take_while(|m| m.role == Role::System).count(),
    }
}

/// Where the kept recent tail starts: the last `keep` messages, moved back
/// to the assistant message whose tool results it would otherwise split.
pub fn tail_start(msgs: &[Message], head: usize, keep: usize) -> usize {
    let mut s = msgs.len().saturating_sub(keep).max(head);
    while s > head && s < msgs.len() && is_tool_result(&msgs[s]) {
        s -= 1;
    }
    s
}

/// `msgs[from..to]` cut into units: an assistant message with the tool
/// results that follow it is one unit, every other message is its own.
fn units(msgs: &[Message], from: usize, to: usize) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    let mut i = from;
    while i < to {
        let mut j = i + 1;
        if msgs[i].role == Role::Assistant || is_tool_result(&msgs[i]) {
            while j < to && is_tool_result(&msgs[j]) {
                j += 1;
            }
        }
        out.push(i..j);
        i = j;
    }
    out
}

fn unit_has_tools(msgs: &[Message], r: &Range<usize>) -> bool {
    r.clone().any(|k| is_tool_result(&msgs[k]) || !msgs[k].tool_calls.is_empty())
}

/// Every tool result follows the assistant message that made its call (and,
/// for native calls, answers one of that message's call ids), and every
/// native tool call has a result. What a provider needs to accept the transcript.
pub fn tool_pairs_intact(msgs: &[Message]) -> bool {
    let mut i = 0;
    while i < msgs.len() {
        if is_tool_result(&msgs[i]) {
            return false; // a result with no assistant message before it
        }
        let mut j = i + 1;
        if msgs[i].role == Role::Assistant {
            while j < msgs.len() && is_tool_result(&msgs[j]) {
                j += 1;
            }
            let calls = &msgs[i].tool_calls;
            if !calls.is_empty() {
                let answered: Vec<&str> = msgs[i + 1..j].iter().filter_map(|m| m.tool_call_id.as_deref()).collect();
                if msgs[i + 1..j].iter().any(|m| m.role == Role::Tool && !calls.iter().any(|c| Some(c.id.as_str()) == m.tool_call_id.as_deref())) {
                    return false;
                }
                if !calls.iter().all(|c| answered.contains(&c.id.as_str())) {
                    return false;
                }
            }
        }
        i = j;
    }
    true
}

/// The fallback when no digest can be written: drop old turns between the
/// task and the recent tail until the transcript is within `target_chars`.
/// Tool calls with their results go first (oldest first), then other old
/// messages, then earlier digests. The system prompt, the task and the
/// recent tail stay. Returns how many messages were dropped.
pub fn drop_oldest(msgs: &mut Vec<Message>, target_chars: usize) -> usize {
    let head = head_len(msgs);
    // An earlier trim note is replaced by a fresh one below.
    let mut k = head;
    while k < tail_start(msgs, head, KEEP_RECENT) {
        if msgs[k].role == Role::User && msgs[k].content.starts_with(TRIMMED_TAG) {
            msgs.remove(k);
        } else {
            k += 1;
        }
    }
    let tail = tail_start(msgs, head, KEEP_RECENT);
    let all = units(msgs, head, tail);
    let mut total = approx_chars(msgs);
    let mut gone = vec![false; msgs.len()];
    let mut tool_units = 0;
    let mut others = 0;
    let passes: [&dyn Fn(&Range<usize>) -> bool; 3] =
        [&|r| unit_has_tools(msgs, r), &|r| !unit_has_tools(msgs, r) && !r.clone().any(|i| is_summary(&msgs[i])), &|r| r.clone().any(|i| is_summary(&msgs[i]))];
    for (pass, wanted) in passes.iter().enumerate() {
        for r in all.iter().filter(|r| wanted(r)) {
            if total <= target_chars {
                break;
            }
            for i in r.clone() {
                gone[i] = true;
                total -= msg_chars(&msgs[i]);
            }
            if pass == 0 {
                tool_units += 1;
            } else {
                others += r.len();
            }
        }
    }
    let dropped = gone.iter().filter(|d| **d).count();
    if dropped == 0 {
        return 0;
    }
    let mut i = 0;
    msgs.retain(|_| {
        let keep = !gone[i];
        i += 1;
        keep
    });
    let note = format!(
        "{TRIMMED_TAG} Older turns were dropped to fit the context window ({tool_units} tool call(s) with their results, {others} other message(s)). Re-read files or re-run check if you need what they showed."
    );
    msgs.insert(head, Message::user(note));
    dropped
}

/// Last resort when the recent tail alone is too big: clip its largest tool
/// results, oldest first, until the transcript fits `budget_chars`.
fn clip_recent(msgs: &mut [Message], budget_chars: usize) {
    let head = head_len(msgs);
    let limit = (budget_chars / 16).max(500);
    for i in head..msgs.len() {
        if approx_chars(msgs) <= budget_chars {
            return;
        }
        if is_tool_result(&msgs[i]) {
            if let Some(c) = clip_output(&msgs[i].content, limit, None) {
                msgs[i].content = c;
            }
        }
    }
}

const DIGEST_PROMPT: &str = "You compact the working memory of a software engineering agent. The agent's older conversation turns are about to be deleted; your digest replaces them, so the agent must be able to continue its task from the digest alone. Be specific and terse: exact file paths, function and test names, error messages, commands. Use exactly these headings, in this order:
## Goal
## Decisions made
## Files read (one line each: path - what matters in it)
## Files changed (one line each: path - what changed)
## Check results so far
## Open todo items
## Known dead ends (what was tried, why it failed)
Write \"none\" under a heading with nothing to report. If the excerpt contains an earlier digest, fold it in. Reply with the digest only.";

fn clip_str(s: &str, limit: usize) -> String {
    clip_output(s, limit, None).unwrap_or_else(|| s.to_string())
}

/// The request that asks the model for a digest of `old` turns: a system
/// prompt with the digest format, then one user message with the task and
/// the turns rendered as text (no native tool blocks, so it is valid for any
/// provider). Kept within about 60% of `budget_chars`: tool results are
/// clipped harder first, and only then are the oldest turns left out.
pub fn digest_request(head: &[Message], old: &[Message], budget_chars: usize) -> Vec<Message> {
    let task = head.iter().rev().find(|m| m.role == Role::User).map(|m| clip_str(&m.content, 4_000)).unwrap_or_default();
    let cap = (budget_chars * 3 / 5).max(4_000);
    let render = |result_limit: usize| -> Vec<(bool, String)> {
        old.iter()
            .map(|m| {
                let text = match m.role {
                    Role::System => format!("SYSTEM: {}", clip_str(&m.content, 2_000)),
                    Role::User if is_summary(m) => format!(
                        "EARLIER DIGEST:
{}",
                        m.content
                    ),
                    Role::User if is_tool_result(m) => format!("TOOL RESULT: {}", clip_str(&m.content, result_limit)),
                    Role::User => format!("USER: {}", clip_str(&m.content, 2_000)),
                    Role::Assistant => {
                        let mut s = format!("ASSISTANT: {}", clip_str(&m.content, 2_000));
                        for c in &m.tool_calls {
                            let args: String = c.args.to_string().chars().take(300).collect();
                            s.push_str(&format!(
                                "
  -> called {}({})",
                                c.name, args
                            ));
                        }
                        s
                    }
                    Role::Tool => format!("TOOL RESULT ({}): {}", m.tool_call_id.as_deref().unwrap_or("?"), clip_str(&m.content, result_limit)),
                };
                (is_summary(m), text)
            })
            .collect()
    };
    let size = |p: &[(bool, String)]| p.iter().map(|x| x.1.len() + 2).sum::<usize>();
    let mut parts = render(1_500);
    for limit in [600, 250] {
        if size(&parts) <= cap {
            break;
        }
        parts = render(limit);
    }
    // Still over the cap: the oldest turns go first; earlier digests stay.
    let mut total = size(&parts);
    let mut omitted = 0;
    let mut i = 0;
    while total > cap && i < parts.len() {
        if !parts[i].0 {
            total -= parts[i].1.len() + 2;
            parts.remove(i);
            omitted += 1;
        } else {
            i += 1;
        }
    }
    let mut body = format!(
        "The agent's task:
{task}

Conversation turns to summarize, oldest first:

"
    );
    if omitted > 0 {
        body.push_str(&format!(
            "[{omitted} even older turns omitted]

"
        ));
    }
    body.push_str(&parts.into_iter().map(|p| p.1).collect::<Vec<_>>().join(
        "

",
    ));
    vec![Message::system(DIGEST_PROMPT), Message::user(body)]
}

/// The user message that carries a digest.
pub fn summary_message(digest: &str) -> Message {
    Message::user(format!(
        "{SUMMARY_TAG} Older turns of this conversation were compacted to fit the context window. This digest replaces them; the messages after it are the most recent ones.\n\n{}",
        digest.trim()
    ))
}

/// Compact `msgs` if it has passed [`COMPACT_AT_PERCENT`] of `budget_chars`.
/// `summarize` gets the digest request ([`digest_request`]) and returns the
/// digest text or an error. Returns None when nothing needed doing.
pub async fn compact_with<F, Fut>(msgs: &mut Vec<Message>, budget_chars: usize, summarize: F) -> Option<Compaction>
where
    F: FnOnce(Vec<Message>) -> Fut,
    Fut: Future<Output = Result<String, String>>,
{
    if !needs_compaction(msgs, budget_chars) {
        return None;
    }
    let before = approx_chars(msgs);
    let head = head_len(msgs);
    let tail = tail_start(msgs, head, KEEP_RECENT);
    let mut summarized = false;
    let mut dropped = 0;
    let mut summary_error = None;
    if tail > head {
        let old_chars = approx_chars(&msgs[head..tail]);
        let request = digest_request(&msgs[..head], &msgs[head..tail], budget_chars);
        match summarize(request).await {
            Ok(d) if d.trim().is_empty() => summary_error = Some("the model returned an empty digest".into()),
            Ok(d) => {
                let m = summary_message(&d);
                if msg_chars(&m) < old_chars {
                    msgs.splice(head..tail, [m]);
                    summarized = true;
                } else {
                    summary_error = Some("the digest was longer than the turns it replaces".into());
                }
            }
            Err(e) => summary_error = Some(e),
        }
        if !summarized {
            dropped = drop_oldest(msgs, budget_chars * TRIM_TO_PERCENT / 100);
        }
    }
    if approx_chars(msgs) > budget_chars {
        clip_recent(msgs, budget_chars);
    }
    let after = approx_chars(msgs);
    if !summarized && dropped == 0 && after == before {
        return None;
    }
    Some(Compaction { before_chars: before, after_chars: after, summarized, dropped, summary_error })
}

/// The model that writes digests: the agent's own lane and model, through
/// the global scheduler (so budgets and rate limits apply).
pub struct SummaryLlm<'a> {
    pub sched: &'a LlmScheduler,
    pub lane: &'a str,
    pub model: &'a str,
    pub agent: &'a str,
    pub budget: &'a BudgetState,
    pub max_tokens: u32,
    pub num_ctx: Option<u32>,
    pub temperature: Option<f32>,
}

/// [`compact_with`] using the agent's model for the digest.
pub async fn compact(msgs: &mut Vec<Message>, budget_chars: usize, llm: &SummaryLlm<'_>) -> Option<Compaction> {
    compact_with(msgs, budget_chars, |messages| async move {
        let req =
            ChatRequest { model: llm.model.to_string(), messages, tools: vec![], native_tools: false, temperature: llm.temperature, seed: None, max_tokens: llm.max_tokens, num_ctx: llm.num_ctx };
        llm.sched.chat(llm.lane, &req, llm.agent, llm.budget, &|_: &str| {}).await.map(|r| r.text).map_err(|e| e.to_string())
    })
    .await
}

/// [`compact`], then report it: a [`SwarmEvent::Compacted`] event, and a
/// warning when the digest failed and old turns were dropped instead.
pub async fn compact_and_report(msgs: &mut Vec<Message>, budget_chars: usize, llm: &SummaryLlm<'_>, emit: &crate::tools::Emit) -> Option<Compaction> {
    let c = compact(msgs, budget_chars, llm).await?;
    if let Some(e) = &c.summary_error {
        emit(SwarmEvent::Log {
            level: "warn".into(),
            text: format!("{}: context compaction could not summarize ({}); dropped {} older message(s) instead", llm.agent, e.chars().take(200).collect::<String>(), c.dropped),
        });
    }
    emit(SwarmEvent::Compacted { agent: llm.agent.to_string(), before_chars: c.before_chars, after_chars: c.after_chars });
    Some(c)
}
