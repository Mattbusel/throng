//! Tool-call markup in model text, kept out of what people read.
//!
//! A lane that takes its tools through the text protocol (the claude-code
//! lane, local models) writes its tool calls into the reply text: throng's own
//! `<tool name="...">{...}</tool>` blocks, and often Claude's native shapes
//! (`<function_calls>`, `<invoke name="...">`, `<parameter name="...">`) or
//! the `<function=...>` shape some open models use. The session runs those
//! calls; the words around them are the message. A model writing calls as
//! text sometimes also writes the results it expects (`<tool_result>`,
//! `<function_results>`) before throng has run anything: those made-up
//! results are removed as well. [`MarkupFilter`] removes the
//! calls from streamed text and [`strip`] from a whole message, so no front
//! end (the terminal, `-p --json`, the `serve` bridge, ACP, the editors) shows
//! call markup.
//!
//! Only real call markup is removed. Each opening must look like a call
//! (`<invoke name=`, `<function=check>`, `<parameter name=`), so placeholders
//! such as `pytest -k <function_name>`, `<toolchain>` or a bare `<parameter>`
//! stay in the text.

/// Openings of call markup and the closing tags that end each one.
const BLOCKS: &[(&str, &[&str])] = &[
    ("<tool_result", &["</tool_result>"]),
    ("<function_results>", &["</function_results>"]),
    ("<tool_call", &["</tool_call>"]),
    ("<tool_use", &["</tool_use>"]),
    ("<tool ", &["</tool>", "</tool_call>"]),
    ("<tool>", &["</tool>", "</tool_call>"]),
    ("<tool\n", &["</tool>", "</tool_call>"]),
    ("<tool\r", &["</tool>", "</tool_call>"]),
    ("<tool\t", &["</tool>", "</tool_call>"]),
    ("<function_calls>", &["</function_calls>"]),
    ("<invoke ", &["</invoke>"]),
    ("<invoke>", &["</invoke>"]),
    ("<invoke\n", &["</invoke>"]),
    ("<invoke\r", &["</invoke>"]),
    ("<function=", &["</function>"]),
    ("<parameter name=", &["</parameter>"]),
    ("<parameter=", &["</parameter>"]),
];

/// Closing tags left over from a call (a model that closes one shape and then
/// another, e.g. `</invoke>\n</tool>`): dropped where they stand.
const STRAY: &[&str] = &["</tool_result>", "</function_results>", "</tool_call>", "</tool_use>", "</tool>", "</function_calls>", "</invoke>", "</function>", "</parameter>"];

/// The longest opening or stray tag, less one: how much of a chunk's end to
/// hold back because it may be the start of one (`</function_results>`).
const HOLD: usize = 19;

/// Streamed text with tool-call markup held back and dropped.
#[derive(Default)]
pub struct MarkupFilter {
    /// Inside a call: the closing tags that end it.
    hide: Option<&'static [&'static str]>,
    buf: String,
}

impl MarkupFilter {
    /// Feed a chunk; returns the text that is safe to show now.
    pub fn push(&mut self, s: &str) -> String {
        self.buf.push_str(s);
        let mut out = String::new();
        loop {
            if let Some(close) = self.hide {
                match close.iter().filter_map(|t| self.buf.find(t).map(|i| i + t.len())).min() {
                    Some(end) => {
                        self.buf.drain(..end);
                        self.hide = None;
                    }
                    None => {
                        // Keep only what could still be the start of a closing tag.
                        let keep = self.buf.len().saturating_sub(HOLD);
                        let cut = (0..=keep).rev().find(|i| self.buf.is_char_boundary(*i)).unwrap_or(0);
                        self.buf.drain(..cut);
                        return out;
                    }
                }
                continue;
            }
            match first_tag(&self.buf) {
                Some((i, tag, close)) => {
                    out.push_str(&self.buf[..i]);
                    self.buf.drain(..i + tag.len());
                    self.hide = close;
                }
                None => {
                    // Hold back a tail that may be the start of a tag.
                    let hold = (1..=HOLD)
                        .rev()
                        .find(|k| {
                            self.buf.len() >= *k && self.buf.is_char_boundary(self.buf.len() - k) && {
                                let tail = &self.buf[self.buf.len() - k..];
                                BLOCKS.iter().map(|b| b.0).chain(STRAY.iter().copied()).any(|t| t.starts_with(tail))
                            }
                        })
                        .unwrap_or(0);
                    let n = self.buf.len() - hold;
                    out.push_str(&self.buf[..n]);
                    self.buf.drain(..n);
                    return out;
                }
            }
        }
    }

    /// The end of a message: what was held back and is not markup.
    pub fn flush(self) -> String {
        if self.hide.is_some() {
            String::new()
        } else {
            self.buf
        }
    }
}

/// The earliest opening or stray closing tag in `s`: (position, tag, the
/// closing tags of the block it opens, or None for a stray closing tag).
fn first_tag(s: &str) -> Option<(usize, &'static str, Option<&'static [&'static str]>)> {
    let mut best: Option<(usize, &'static str, Option<&'static [&'static str]>)> = None;
    let opens = BLOCKS.iter().map(|(o, c)| (*o, Some(*c)));
    let strays = STRAY.iter().map(|t| (*t, None));
    for (tag, close) in opens.chain(strays) {
        if let Some(i) = s.find(tag) {
            if best.is_none_or(|(j, t, _)| i < j || (i == j && tag.len() > t.len())) {
                best = Some((i, tag, close));
            }
        }
    }
    best
}

/// A whole message without tool-call markup, with the blank lines the calls
/// left collapsed and the ends trimmed.
pub fn strip(text: &str) -> String {
    let mut f = MarkupFilter::default();
    let mut s = f.push(text);
    s.push_str(&f.flush());
    let s = s.replace("\r\n", "\n");
    let mut out = String::with_capacity(s.len());
    let mut newlines = 0;
    for c in s.chars() {
        if c == '\n' {
            newlines += 1;
            if newlines > 2 {
                continue;
            }
        } else if !(c.is_whitespace() && newlines > 0) {
            newlines = 0;
        }
        out.push(c);
    }
    out.trim().to_string()
}

/// Does `text` hold call markup that [`strip`] would remove?
pub fn has_markup(text: &str) -> bool {
    first_tag(text).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calls_are_removed_and_placeholders_stay() {
        let t = "Run `pytest -k <function_name>` to check it.\nThe <invoked> flag, <toolchain>, a bare <parameter> and <functional> tag stay.\nDone.";
        assert_eq!(strip(t), t);
        assert!(!has_markup(t));
        let t = "Reading.\n<invoke name=\"read_file\">\n<parameter name=\"path\">a.py</parameter>\n</invoke>\n</tool>\nDone.";
        assert_eq!(strip(t), "Reading.\n\nDone.");
        // Results the model made up before anything ran (seen from Sonnet on the claude-code lane).
        let t = "<tool name=\"read_file\">{\"path\": \"a.py\"}</tool>\n<tool_result>1: import re\n</tool_result>\n<function_results>x</function_results>\nThe test has a bug.";
        assert_eq!(strip(t), "The test has a bug.");
        assert!(HOLD + 1 >= BLOCKS.iter().map(|b| b.0.len()).chain(STRAY.iter().map(|s| s.len())).max().unwrap());
    }

    #[test]
    fn streamed_markup_is_hidden_at_any_chunk_size() {
        let t = "I'll read the test first.\n\n<tool_call>\n<name>read_file</name>\n<arguments>{\"path\": \"t.py\"}</arguments>\n</tool_call>\n<invoke name=\"read_file\">\n<parameter name=\"path\">t.py</parameter>\n</invoke>\n<function_calls><invoke name=\"check\"></invoke></function_calls>\nThe test expects 5. a < b here.\n<function=check></function>\n<tool name=\"check\">{}</tool>\nDone.";
        for n in 1..=t.len() {
            let mut f = MarkupFilter::default();
            let mut out = String::new();
            let mut i = 0;
            while i < t.len() {
                let mut j = (i + n).min(t.len());
                while !t.is_char_boundary(j) {
                    j += 1;
                }
                out.push_str(&f.push(&t[i..j]));
                i = j;
            }
            out.push_str(&f.flush());
            for bad in ["<tool", "</tool", "<invoke", "</invoke", "<function", "</function", "<parameter", "</parameter", "<name>", "read_file"] {
                assert!(!out.contains(bad), "chunk {n}: {bad} in {out:?}");
            }
            assert!(out.contains("I'll read the test first.") && out.contains("The test expects 5. a < b here.") && out.contains("Done."), "chunk {n}: {out:?}");
        }
    }
}
