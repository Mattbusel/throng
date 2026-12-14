//! `ladder[:<max_turns>]`: a verified cost ladder. The rungs are `--models` in
//! order, cheapest first (`claude-code/haiku,claude-code/sonnet`; a model may
//! appear twice). Each rung is one agent session (the `agent` arm's session).
//! throng, not the session, decides whether the answer is done: it runs the
//! answer on the task's public tests. A pass is returned at once; a failure
//! moves to the next rung, whose prompt carries the failed program and the
//! first failing test. When no rung passes, the arm answers nothing instead of
//! handing back code it knows fails: it never reports an unverified "done".
//!
//! Tasks without public tests cannot be verified: the first rung's answer is
//! returned as is and the transcript says so.

use super::agent::{session, DEFAULT_MAX_TURNS};
use super::arms::{Arm, ArmCtx, ArmOutput};
use super::checkers;
use super::suite::Task;
use anyhow::{Context, Result};
use serde_json::json;
use std::sync::Arc;

pub struct Ladder {
    pub max_turns: u32,
}

/// The prompt of the rung after a failed one.
pub fn retry_prompt(task_prompt: &str, failed_code: Option<&str>, detail: &str) -> String {
    match failed_code {
        Some(code) => format!(
            "{task_prompt}\n\nAn earlier attempt failed the public sample tests when they were run on it ({detail}). Its program:\n\n<earlier-program>\n{code}</earlier-program>\n\nFind what is wrong (or start over) and give a program that passes."
        ),
        None => format!("{task_prompt}\n\nAn earlier attempt gave no program ({detail})."),
    }
}

#[async_trait::async_trait]
impl Arm for Ladder {
    fn name(&self) -> String {
        if self.max_turns == DEFAULT_MAX_TURNS {
            "ladder".into()
        } else {
            format!("ladder:{}", self.max_turns)
        }
    }

    async fn solve(&self, task: &Task, ctx: &ArmCtx) -> Result<ArmOutput> {
        let base = ctx.prompt(task);
        let mut prompt = base.clone();
        let mut failure: Option<anyhow::Error> = None;
        for (rung, m) in ctx.models.iter().enumerate() {
            let answer = match session(ctx, m, &prompt, self.max_turns, rung as u64).await {
                Ok(Some(a)) => a,
                // The budget allows no new session.
                Ok(None) => break,
                Err(e) if super::failure::is_refusal(&format!("{e:#}")) => {
                    let msg = format!("{e:#}");
                    ctx.note(json!({"rung": rung, "model": m.label, "refused": msg}));
                    ctx.record_refusal(&msg);
                    continue;
                }
                Err(e) => {
                    ctx.note(json!({"rung": rung, "model": m.label, "session_failed": format!("{e:#}")}));
                    failure = Some(e);
                    continue;
                }
            };
            let Some(v) = ctx.public_verdict(task, &answer).await else {
                ctx.note(json!({"rung": rung, "model": m.label, "verified": null, "why": "no public tests: the answer cannot be verified"}));
                return Ok(ctx.output(answer));
            };
            ctx.note(json!({"rung": rung, "model": m.label, "verified": v.pass, "detail": v.detail}));
            if v.pass {
                return Ok(ctx.output(answer));
            }
            let code = checkers::extract_code(&answer);
            prompt = retry_prompt(&base, code.as_deref(), if v.detail.is_empty() { "no program" } else { &v.detail });
        }
        if let (n, Some(msg)) = ctx.refusals() {
            if n as usize == ctx.models.len() {
                return Err(anyhow::anyhow!("{msg}"));
            }
        }
        if let Some(e) = failure {
            if ctx.spent().calls == 0 {
                return Err(e);
            }
        }
        ctx.note(json!({"verified": false, "why": "no rung passed the public tests; no answer is handed back"}));
        Ok(ctx.output(String::new()))
    }
}

pub(super) fn ladder_arm(p: &str) -> Result<Arc<dyn Arm>> {
    let max_turns =
        if p.is_empty() { DEFAULT_MAX_TURNS } else { p.parse::<u32>().ok().filter(|n| (1..=1000).contains(n)).with_context(|| format!("expected a turn count, as in ladder:30 (got '{p}')"))? };
    Ok(Arc::new(Ladder { max_turns }))
}
