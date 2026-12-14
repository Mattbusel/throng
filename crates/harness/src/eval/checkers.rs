//! Answer extraction and scoring.

use super::python;
use super::suite::{Checker, Suite, Task};
use anyhow::{bail, Context, Result};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::Path;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Verdict {
    pub pass: bool,
    pub score: f64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub detail: String,
}

impl Verdict {
    fn of(pass: bool, detail: impl Into<String>) -> Verdict {
        Verdict { pass, score: if pass { 1.0 } else { 0.0 }, detail: detail.into() }
    }
}

static ANSWER_LINE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?im)^[ \t>*_#]*(?:final[ \t]+)?answer[ \t*_]*:[ \t*_]*(.*?)[ \t*_]*\r?$").unwrap());

/// The last `\boxed{..}` or `ANSWER: ..` line, whichever comes later.
pub fn final_answer(text: &str) -> Option<String> {
    let boxed = text.rfind("\\boxed{").and_then(|at| {
        let body = &text[at + "\\boxed{".len()..];
        let mut depth = 1;
        for (i, c) in body.char_indices() {
            match c {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some((at, body[..i].to_string()));
                    }
                }
                _ => {}
            }
        }
        None
    });
    let line = ANSWER_LINE.captures_iter(text).last().map(|c| (c.get(0).map_or(0, |m| m.start()), c[1].to_string()));
    match (boxed, line) {
        // A boxed value on the ANSWER line itself wins over the whole line.
        (Some(b), Some(l)) if l.1.contains("\\boxed{") || b.0 > l.0 => Some(b.1),
        (_, Some(l)) => Some(l.1),
        (b, None) => b.map(|b| b.1),
    }
}

/// A canonical integer: no separators, `$`, leading zeros or `+`.
pub fn parse_int(s: &str) -> Option<String> {
    let mut t = s.trim().to_string();
    for junk in ["{,}", "\\,", "\\!", "\\$", "$", ",", "_", " "] {
        t = t.replace(junk, "");
    }
    let t = t.trim_end_matches('.');
    let (neg, digits) = match t.strip_prefix('-') {
        Some(d) => (true, d),
        None => (false, t.strip_prefix('+').unwrap_or(t)),
    };
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let d = digits.trim_start_matches('0');
    Some(match (d.is_empty(), neg) {
        (true, _) => "0".into(),
        (false, true) => format!("-{d}"),
        (false, false) => d.into(),
    })
}

pub fn extract_int(text: &str) -> Option<String> {
    final_answer(text).and_then(|a| parse_int(&a))
}

pub fn normalize_str(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

pub fn extract_choice(text: &str) -> Option<String> {
    static BARE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(?:\\(?:text|mathrm|textbf)\{)?[\(\[\*]*([A-Ja-j])[\)\]\*\.\}]*$").unwrap());
    static SAID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i:answer\s+is)\s*:?\s*[\(\[\*]*([A-J])\b").unwrap());
    let letter = |s: &str| BARE.captures(s.trim()).map(|c| c[1].to_ascii_uppercase());
    match final_answer(text) {
        Some(a) => letter(&a),
        None => letter(text).or_else(|| SAID.captures_iter(text).last().map(|c| c[1].to_string())),
    }
}

/// The last ```python (or unlabelled) block.
pub fn extract_code(text: &str) -> Option<String> {
    let mut last = None;
    let mut open: Option<(bool, String)> = None;
    for line in text.lines() {
        let t = line.trim_start();
        match &mut open {
            None => {
                if let Some(lang) = t.strip_prefix("```") {
                    let lang = lang.trim().to_ascii_lowercase();
                    open = Some((matches!(lang.as_str(), "" | "python" | "py" | "python3"), String::new()));
                }
            }
            Some((python, body)) => {
                if t.trim_end() == "```" {
                    if *python {
                        last = Some(std::mem::take(body));
                    }
                    open = None;
                } else {
                    body.push_str(line);
                    body.push('\n');
                }
            }
        }
    }
    last
}

/// What an answer amounts to, for voting. `None` when nothing can be extracted.
pub fn normalize(checker: Checker, text: &str) -> Option<String> {
    let nonempty = |s: String| (!s.is_empty()).then_some(s);
    match checker {
        Checker::ExactInt => extract_int(text),
        Checker::ExactStr => nonempty(normalize_str(&final_answer(text).unwrap_or_else(|| text.to_string()))),
        Checker::Choice => extract_choice(text),
        Checker::PythonIo | Checker::PythonFunc => extract_code(text).and_then(|c| nonempty(c.trim().to_string())),
        Checker::Command => nonempty(normalize_str(text)),
    }
}

/// Score a stored output file against the task's hidden answer or tests.
pub async fn check(suite: &Suite, task: &Task, output_file: &Path) -> Result<Verdict> {
    let raw = std::fs::read_to_string(output_file).with_context(|| format!("output {}", output_file.display()))?;
    let v: Value = serde_json::from_str(&raw).context("output file is not JSON")?;
    if v.get("failure").is_some_and(|f| f.is_object()) {
        // A terminal failure has no answer; the checker is not called.
        return Ok(Verdict { pass: false, score: 0.0, detail: "terminal failure".into() });
    }
    let text = v.get("answer_text").and_then(Value::as_str).context("output file has no answer_text")?;
    let timeout = Duration::from_secs(suite.meta.timeout_s.max(1));
    let expected = || task.answer_text().with_context(|| format!("task {} has no answer", task.id));
    Ok(match suite.meta.checker {
        Checker::ExactInt => {
            let want = parse_int(&expected()?).with_context(|| format!("task {}: answer is not an integer", task.id))?;
            let got = extract_int(text);
            Verdict::of(got.as_ref() == Some(&want), got.map_or_else(|| "no integer answer".to_string(), |g| format!("got {g}")))
        }
        Checker::ExactStr => {
            let want = normalize_str(&expected()?);
            Verdict::of(normalize(Checker::ExactStr, text).as_ref() == Some(&want), "")
        }
        Checker::Choice => {
            let want = expected()?.trim().to_ascii_uppercase();
            let got = extract_choice(text);
            Verdict::of(got.as_ref() == Some(&want), got.map_or_else(|| "no choice".to_string(), |g| format!("got {g}")))
        }
        Checker::PythonIo | Checker::PythonFunc => {
            let tests = task.tests.as_ref().with_context(|| format!("task {} has no tests", task.id))?;
            run_tests(suite.meta.checker, task, tests, text, timeout).await?
        }
        Checker::Command => command(suite, task, output_file, timeout).await?,
    })
}

/// Run the python checkers' `tests` (hidden or public) on the answer's code.
pub async fn run_tests(checker: Checker, task: &Task, tests: &Value, text: &str, timeout: Duration) -> Result<Verdict> {
    let Some(code) = extract_code(text) else { return Ok(Verdict::of(false, "no python block")) };
    if checker == Checker::PythonFunc {
        return func(task, tests, &code, timeout).await;
    }
    let cases = tests.as_array().filter(|a| !a.is_empty()).with_context(|| format!("task {}: python-io tests must be a non-empty list", task.id))?;
    let field = |c: &Value, names: &[&str]| names.iter().find_map(|n| c.get(*n).and_then(Value::as_str).map(str::to_string));
    let (mut passed, mut detail) = (0usize, String::new());
    for (i, c) in cases.iter().enumerate() {
        let input = field(c, &["stdin", "input"]).unwrap_or_default();
        let want = field(c, &["stdout", "output", "expected"]).with_context(|| format!("task {}: test {i} has no expected stdout", task.id))?;
        let r = python::run(&code, &input, None, timeout).await?;
        if !r.timed_out && r.exit_code == 0 && r.stdout.split_whitespace().eq(want.split_whitespace()) {
            passed += 1;
        } else if detail.is_empty() {
            detail = if r.timed_out {
                format!("test {i} timed out after {} s; input: {}", timeout.as_secs(), snippet(&input))
            } else {
                format!("test {i} failed (exit {}); input: {}; expected: {}; got: {}", r.exit_code, snippet(&input), snippet(&want), snippet(&r.stdout))
            };
        }
        if r.timed_out {
            break;
        }
    }
    Ok(Verdict { pass: passed == cases.len(), score: passed as f64 / cases.len() as f64, detail })
}

/// The first 300 characters of `s`, for failure details.
fn snippet(s: &str) -> String {
    let t = s.trim();
    if t.chars().count() <= 300 {
        return format!("{t:?}");
    }
    format!("{:?} (+{} chars)", t.chars().take(300).collect::<String>(), t.chars().count() - 300)
}

async fn func(task: &Task, tests: &Value, code: &str, timeout: Duration) -> Result<Verdict> {
    let tests = match tests {
        Value::String(s) => s.clone(),
        Value::Array(a) => a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join("\n"),
        _ => bail!("task {}: python-func tests must be code", task.id),
    };
    if tests.trim().is_empty() {
        bail!("task {}: python-func tests are empty", task.id);
    }
    // A marker written after the tests: code that exits early does not pass.
    let marker = format!("done-{:016x}", fastrand::u64(..));
    let mut program = format!("{code}\n\n{tests}\n");
    if let Some(f) = &task.entry_point {
        if tests.contains("def check(") && !tests.contains(&format!("check({f})")) {
            program.push_str(&format!("check({f})\n"));
        }
    }
    program.push_str(&format!("open({marker:?}, 'w').close()\n"));
    let r = python::run(&program, "", Some(&marker), timeout).await?;
    let pass = !r.timed_out && r.exit_code == 0 && r.marked;
    let detail = match (pass, r.timed_out) {
        (true, _) => String::new(),
        (false, true) => "timed out".to_string(),
        (false, false) => format!("tests failed (exit {})", r.exit_code),
    };
    Ok(Verdict::of(pass, detail))
}

/// Split a command line on spaces, keeping quoted parts together.
fn words(s: &str) -> Vec<String> {
    static W: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#""([^"]*)"|'([^']*)'|(\S+)"#).unwrap());
    W.captures_iter(s).filter_map(|c| c.get(1).or(c.get(2)).or(c.get(3))).map(|m| m.as_str().to_string()).collect()
}

async fn command(suite: &Suite, task: &Task, output_file: &Path, timeout: Duration) -> Result<Verdict> {
    use throng_engine::proc::{run_in_job, tokio_util_cancel::Token, JobObject, Spawn};
    let mut args = words(suite.meta.command.as_deref().unwrap_or_default());
    if args.is_empty() {
        bail!("empty checker command");
    }
    let program = args.remove(0);
    args.push(std::path::absolute(output_file)?.to_string_lossy().into_owned());
    let env = vec![("THRONG_TASK_ID".to_string(), task.id.clone())];
    let job = Arc::new(JobObject::new(0, true)?);
    let c = run_in_job(&job, Spawn { program: &program, args: &args, cwd: &suite.dir, env: &env, timeout }, &Token::default()).await?;
    job.terminate();
    if c.timed_out {
        return Ok(Verdict::of(false, "checker timed out"));
    }
    let found = c.output.lines().rev().find_map(|l| {
        let v: Value = serde_json::from_str(l.trim()).ok()?;
        let pass = v.get("pass")?.as_bool()?;
        Some((pass, v.get("score").and_then(Value::as_f64).unwrap_or(if pass { 1.0 } else { 0.0 })))
    });
    let (pass, score) = found.with_context(|| format!("checker command printed no {{\"score\", \"pass\"}} line (exit {})", c.exit_code))?;
    Ok(Verdict { pass, score, detail: String::new() })
}
