//! `ladder[:<max_turns>]`: a verified cost ladder. The rungs are `--models` in
//! order, cheapest first (`claude-code/haiku,claude-code/sonnet`; a model may
//! appear twice). Each rung is one agent session (the `agent` arm's session).
//! throng, not the session, decides whether the answer is done: it runs the
//! answer on the task's public tests. A pass is returned at once; a failure
//! moves to the next rung, whose prompt carries the failed program and the
//! first failing test. When no rung passes, the arm answers nothing instead of
//! handing back code it knows fails: it never reports an unverified "done".
//!
//! `ladder-stress[:<max_turns>]` adds a stress check on stdin/stdout tasks: an
//! answer that passes the public tests must also agree with a brute-force
//! reference on random small inputs. The reference and the input generator
//! come from one call to the cheapest model and are only trusted when the
//! brute force itself reproduces every public test; otherwise the check is
//! skipped and the transcript says so. A disagreement is a failed check with a
//! counterexample, and the ladder moves on as for a public-test failure.
//!
//! Tasks without public tests cannot be verified: the first rung's answer is
//! returned as is and the transcript says so.

use super::agent::{session, DEFAULT_MAX_TURNS};
use super::arms::{Arm, ArmCtx, ArmOutput, CallError};
use super::checkers;
use super::python;
use super::suite::{Checker, Task};
use crate::llm::Message;
use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;

/// Random inputs per stress check.
pub const STRESS_CASES: u64 = 30;
/// Wall-clock cap of building the stress cases (generator and brute force).
const STRESS_BUILD_TIMEOUT: Duration = Duration::from_secs(90);
/// After this many seconds of case building, stop at the cases made so far
/// (when there are at least [`STRESS_MIN_CASES`]) instead of running out the
/// cap and losing the kit: a slow brute force still yields a check.
pub const STRESS_CASE_BUDGET_S: u64 = 40;
pub const STRESS_MIN_CASES: u64 = 5;

pub struct Ladder {
    pub max_turns: u32,
    pub stress: bool,
}

/// The prompt of the rung after a failed one.
pub fn retry_prompt(task_prompt: &str, failed_code: Option<&str>, detail: &str) -> String {
    match failed_code {
        Some(code) => format!(
            "{task_prompt}\n\nAn earlier attempt failed a check that was run on it ({detail}). Its program:\n\n<earlier-program>\n{code}</earlier-program>\n\nFind what is wrong (or start over) and give a program that passes."
        ),
        None => format!("{task_prompt}\n\nAn earlier attempt gave no program ({detail})."),
    }
}

/// The request for a stress kit: a brute force and a small-input generator.
pub const STRESS_PROMPT: &str = "Write a stress-testing kit for the programming task below: one ```python block that defines exactly two functions and nothing runs at import time.\n\n\
def gen(rng):  # rng is a random.Random; return ONE valid input for the task as the exact stdin text, kept SMALL (tiny sizes and values) so a brute force finishes instantly; vary the shape, include edge cases\n\
def brute(inp):  # inp is the stdin text; return the exact expected stdout text, computed by the simplest obviously-correct method (exhaustive search is fine; speed does not matter)\n\n\
Do not solve the task efficiently; correctness of brute is all that matters. Reply with the code block only.\n\nTask:\n";

/// Runs `kit` (from [`STRESS_PROMPT`]) on the public tests and `n` seeds.
/// Prints `@@STRESS@@ {"valid": bool, "why": .., "cases": [{stdin, stdout}]}`.
pub fn stress_harness(kit: &str, public: &Value, n: u64) -> String {
    stress_harness_with(kit, public, n, STRESS_CASE_BUDGET_S, STRESS_MIN_CASES)
}

/// [`stress_harness`] with the case-building budget and minimum spelled out.
pub fn stress_harness_with(kit: &str, public: &Value, n: u64, budget_s: u64, min_cases: u64) -> String {
    format!(
        r#"import contextlib, io, json, random, sys
{kit}

def _quiet(f, *a):
    with contextlib.redirect_stdout(io.StringIO()):
        return f(*a)

def _norm(s):
    return str(s).split()

_public = json.loads({public})
_res = {{"valid": True, "why": "", "cases": []}}
for _t in _public:
    _i = _t.get("stdin", _t.get("input", ""))
    _o = _t.get("stdout", _t.get("output", ""))
    try:
        _got = _quiet(brute, _i)
    except Exception as e:
        _got = "error: %r" % (e,)
    if _norm(_got) != _norm(_o):
        _res["valid"] = False
        _res["why"] = "the brute force does not reproduce a public test (got %r, expected %r)" % (str(_got)[:200], _o[:200])
        break
import time as _time
_t0 = _time.monotonic()
if _res["valid"]:
    for _s in range({n}):
        # A slow brute force keeps the cases it finished in time.
        if _time.monotonic() - _t0 > {budget} and len(_res["cases"]) >= {min_cases}:
            break
        try:
            _i = str(_quiet(gen, random.Random(_s)))
            if not _i.endswith("\n"):
                _i += "\n"
            _res["cases"].append({{"stdin": _i, "stdout": str(_quiet(brute, _i))}})
        except Exception as e:
            _res["valid"] = False
            _res["why"] = "the kit failed on seed %d: %r" % (_s, e)
            break
sys.stdout.write("@@STRESS@@ " + json.dumps(_res) + "\n")
"#,
        budget = budget_s,
        min_cases = min_cases,
        // A JSON string literal is also a valid Python string literal.
        public = serde_json::to_string(&public.to_string()).unwrap_or_else(|_| "\"[]\"".into())
    )
}

/// The stress cases for `task`, or why there are none.
async fn stress_cases(ctx: &ArmCtx, task: &Task) -> std::result::Result<Value, String> {
    let public = task.public_tests.clone().filter(|p| p.as_array().is_some_and(|a| !a.is_empty())).ok_or("no public tests to validate a brute force on")?;
    let cheapest = ctx.models.first().ok_or("no model")?.clone();
    let prompt = format!("{STRESS_PROMPT}{}", task.prompt);
    let text = match ctx.call_model(&cheapest, vec![Message::user(prompt)], 1000).await {
        Ok(t) => t,
        Err(CallError::Budget(b)) => return Err(format!("budget: {b}")),
        Err(e) => return Err(format!("the kit call failed: {e}")),
    };
    let kit = checkers::extract_code(&text).ok_or("the kit reply has no python block")?;
    let run = python::run(&stress_harness(&kit, &public, STRESS_CASES), "", None, STRESS_BUILD_TIMEOUT).await.map_err(|e| format!("the kit could not run: {e:#}"))?;
    if run.timed_out {
        return Err(format!("the kit ran past {} s", STRESS_BUILD_TIMEOUT.as_secs()));
    }
    let line = run.stdout.lines().rev().find_map(|l| l.strip_prefix("@@STRESS@@ ")).ok_or_else(|| format!("the kit printed no result (exit {})", run.exit_code))?;
    let v: Value = serde_json::from_str(line).map_err(|e| format!("the kit result is not JSON: {e}"))?;
    if v["valid"] != true {
        return Err(v["why"].as_str().unwrap_or("invalid kit").to_string());
    }
    let cases = v["cases"].clone();
    if cases.as_array().map_or(true, |a| a.is_empty()) {
        return Err("the kit made no cases".into());
    }
    Ok(cases)
}

#[async_trait::async_trait]
impl Arm for Ladder {
    fn name(&self) -> String {
        let base = if self.stress { "ladder-stress" } else { "ladder" };
        if self.max_turns == DEFAULT_MAX_TURNS {
            base.into()
        } else {
            format!("{base}:{}", self.max_turns)
        }
    }

    async fn solve(&self, task: &Task, ctx: &ArmCtx) -> Result<ArmOutput> {
        let base = ctx.prompt(task);
        let mut prompt = base.clone();
        let mut failure: Option<anyhow::Error> = None;
        // Built once per task, on the first answer that passes the public tests.
        let mut stress: Option<std::result::Result<Value, String>> = None;
        let stress_on = self.stress && ctx.suite.meta.checker == Checker::PythonIo;
        let timeout = Duration::from_secs(ctx.suite.meta.timeout_s.max(1));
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
            let code = checkers::extract_code(&answer);
            if !v.pass {
                ctx.note(json!({"rung": rung, "model": m.label, "verified": false, "check": "public", "detail": v.detail}));
                prompt = retry_prompt(&base, code.as_deref(), if v.detail.is_empty() { "no program" } else { &v.detail });
                continue;
            }
            if stress_on {
                if stress.is_none() {
                    let built = stress_cases(ctx, task).await;
                    ctx.note(match &built {
                        Ok(c) => json!({"stress_kit": "trusted", "cases": c.as_array().map_or(0, |a| a.len())}),
                        Err(why) => json!({"stress_kit": "skipped", "why": why}),
                    });
                    stress = Some(built);
                }
                if let Some(Ok(cases)) = &stress {
                    let s = checkers::run_tests(Checker::PythonIo, task, cases, &answer, timeout).await.context("stress check")?;
                    if !s.pass {
                        ctx.note(json!({"rung": rung, "model": m.label, "verified": false, "check": "stress", "detail": s.detail}));
                        let detail = format!("it passes the public samples but disagrees with a brute force on a small random input: {}", s.detail);
                        prompt = retry_prompt(&base, code.as_deref(), &detail);
                        continue;
                    }
                }
            }
            ctx.note(json!({"rung": rung, "model": m.label, "verified": true, "detail": v.detail}));
            return Ok(ctx.output(answer));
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
        ctx.note(json!({"verified": false, "why": "no rung passed the checks; no answer is handed back"}));
        Ok(ctx.output(String::new()))
    }
}

fn turns(p: &str, name: &str) -> Result<u32> {
    if p.is_empty() {
        return Ok(DEFAULT_MAX_TURNS);
    }
    p.parse::<u32>().ok().filter(|n| (1..=1000).contains(n)).with_context(|| format!("expected a turn count, as in {name}:30 (got '{p}')"))
}

pub(super) fn ladder_arm(p: &str) -> Result<Arc<dyn Arm>> {
    Ok(Arc::new(Ladder { max_turns: turns(p, "ladder")?, stress: false }))
}

pub(super) fn ladder_stress_arm(p: &str) -> Result<Arc<dyn Arm>> {
    Ok(Arc::new(Ladder { max_turns: turns(p, "ladder-stress")?, stress: true }))
}
