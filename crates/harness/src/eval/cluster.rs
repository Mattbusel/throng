//! Grouping final answers by mathematical equivalence: first by the normalized
//! boxed (or `ANSWER:`) string, then one cheap model call per pair of the
//! groups that are left.

use super::arms::{ArmCtx, CallError, ModelRef};
use super::checkers::{extract_choice, extract_code, final_answer, parse_int};
use super::suite::{Checker, Task};
use crate::llm::Message;
use serde::Serialize;
use serde_json::json;

pub const EQUIVALENCE_PROMPT: &str = "Are these two final answers to the same question mathematically equivalent? Reply EQUIVALENT or DIFFERENT.";

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Cluster {
    /// Indices into the answers, ascending.
    pub members: Vec<usize>,
    /// The earliest member.
    pub representative: usize,
    /// Its normalized final answer.
    pub key: String,
}

/// The final answer of a response in a form that ignores spelling differences.
/// `None` for an empty response, which joins no cluster.
pub fn key(checker: Checker, text: &str) -> Option<String> {
    let raw = match checker {
        Checker::PythonIo | Checker::PythonFunc => return extract_code(text).map(|c| c.trim().to_string()).filter(|c| !c.is_empty()),
        Checker::Choice => extract_choice(text),
        _ => final_answer(text),
    };
    // Without a marked answer, the last line stands for it.
    let raw = raw.or_else(|| text.lines().rev().map(str::trim).find(|l| !l.is_empty()).map(str::to_string))?;
    let mut s = raw.replace("\\dfrac", "\\frac").replace("\\tfrac", "\\frac");
    for noise in ["\\left", "\\right", "\\,", "\\!", "\\;", "$"] {
        s = s.replace(noise, "");
    }
    let words = s.split_whitespace().collect::<Vec<_>>().join(" ");
    // Spaces matter only between two letters or digits.
    let chars: Vec<char> = words.trim_end_matches('.').chars().collect();
    let kept: String = chars
        .iter()
        .enumerate()
        .filter(|(i, c)| **c != ' ' || (*i > 0 && chars[i - 1].is_alphanumeric() && chars.get(i + 1).is_some_and(|n| n.is_alphanumeric())))
        .map(|(_, c)| *c)
        .collect();
    (!kept.is_empty()).then_some(kept)
}

/// Whether the judge's reply says the answers are the same: its last verdict
/// word decides.
pub fn says_equivalent(reply: &str) -> bool {
    let r = reply.to_ascii_uppercase();
    let Some(at) = r.rfind("EQUIVALENT") else { return false };
    let before = r[..at].trim_end_matches([' ', '*', '_', '-']);
    !before.ends_with("NOT") && !before.ends_with("IN") && !before.ends_with("NON") && r.rfind("DIFFERENT").map_or(true, |d| d < at)
}

/// The given cluster model, or the one of the arm's models with the lowest
/// list price (local models are free, other unpriced ones come last).
pub fn judge(ctx: &ArmCtx) -> ModelRef {
    if let Some(m) = &ctx.cluster_model {
        return m.clone();
    }
    let price = |m: &ModelRef| {
        let Some(lane) = ctx.meter.sched().lane(&m.lane) else { return f64::INFINITY };
        if lane.provider.kind() == "ollama" {
            return 0.0;
        }
        lane.provider.price(&m.model).map_or(f64::INFINITY, |p| p.0 + p.1)
    };
    ctx.models.iter().min_by(|a, b| price(a).total_cmp(&price(b))).expect("at least one model").clone()
}

/// Whether two different keys are known to differ without asking a model:
/// letters, programs and unequal integers.
fn surely_different(checker: Checker, a: &str, b: &str) -> bool {
    matches!(checker, Checker::Choice | Checker::PythonIo | Checker::PythonFunc) || matches!((parse_int(a), parse_int(b)), (Some(x), Some(y)) if x != y)
}

/// Group `answers` to `task`; the largest cluster comes first, ties go to the
/// earliest sample. Every judge call counts against the arm's budget; once it
/// is used up, or when a call fails, the pair stays apart.
pub async fn cluster(task: &Task, answers: &[String], ctx: &ArmCtx) -> Vec<Cluster> {
    let checker = ctx.suite.meta.checker;
    let mut exact: Vec<Cluster> = Vec::new();
    for (i, a) in answers.iter().enumerate() {
        let Some(k) = key(checker, a) else { continue };
        match exact.iter_mut().find(|c| c.key == k) {
            Some(c) => c.members.push(i),
            None => exact.push(Cluster { members: vec![i], representative: i, key: k }),
        }
    }
    let model = judge(ctx);
    let mut out: Vec<Cluster> = Vec::new();
    let (mut asked, mut stopped) = (0u64, false);
    for group in exact {
        let mut same = None;
        for (j, c) in out.iter().enumerate() {
            if stopped || surely_different(checker, &c.key, &group.key) {
                continue;
            }
            let question = format!("{EQUIVALENCE_PROMPT}\n\nQuestion:\n{}\n\nAnswer 1:\n{}\n\nAnswer 2:\n{}", ctx.prompt(task), c.key, group.key);
            asked += 1;
            match ctx.call_model(&model, vec![Message::user(question)], 1000 + asked).await {
                Ok(reply) if says_equivalent(&reply) => {
                    same = Some(j);
                    break;
                }
                Ok(_) => {}
                Err(CallError::Budget(why)) => {
                    ctx.note(json!({"clustering": "stopped", "why": why}));
                    stopped = true;
                }
                Err(e) => ctx.note(json!({"clustering": "call failed", "why": e.to_string()})),
            }
        }
        match same {
            Some(j) => {
                out[j].members.extend(group.members);
                out[j].members.sort_unstable();
            }
            None => out.push(group),
        }
    }
    out.sort_by(|a, b| b.members.len().cmp(&a.members.len()).then(a.representative.cmp(&b.representative)));
    ctx.note(json!({"clusters": out}));
    out
}
