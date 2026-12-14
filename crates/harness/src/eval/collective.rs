//! The candidate collective arms: `refute:<k>`, `claims:<k>` and
//! `collective:<k>`, built on the `agent` sessions of [`super::agent`] and the
//! answer clusters of [`super::cluster`]. See docs/eval.md.

use super::agent::{sessions, Job, DEFAULT_MAX_TURNS};
use super::arms::{Arm, ArmCtx, ArmOutput};
use super::checkers::{extract_choice, final_answer};
use super::cluster::{cluster, Cluster};
use super::evidence::{self, clip, Evidence};
use super::python;
use super::suite::{Checker, Task};
use crate::llm::Usage;
use crate::models::router::{append_outcome, Outcome};
use crate::models::{self, OutcomeTable};
use anyhow::{bail, Result};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;

/// Candidates that get a refuter.
const TOP: usize = 3;
const MAX_CLAIMS: usize = 6;
const NEAREST: &str = "NEAREST TRUE STATEMENT:";
const CLAIMS_FORMAT: &str = "Give your final answer, then a CLAIMS block: a line `CLAIMS`, then 2-6 claims that support the answer, each a sentence followed by a self-contained ```python block that exits 0 if and only if the claim holds (check a formula numerically on cases, brute-force a count for small parameters, check a symbolic identity with sympy, ask z3).";

/// Where reliability is read from and recorded to.
struct Reliability {
    home: PathBuf,
    data_dir: PathBuf,
}

/// `refute:<k>`, or `collective:<k>` when it weighs votes by reliability.
struct Adversarial {
    k: u64,
    reliability: Option<Reliability>,
}

pub(super) fn refute_arm(k: u64) -> Arc<dyn Arm> {
    Arc::new(Adversarial { k, reliability: None })
}

/// `collective:<k>` with its outcome table under `home` (and the project
/// ladders under `data_dir`).
pub fn collective_arm(k: u64, home: PathBuf, data_dir: PathBuf) -> Arc<dyn Arm> {
    Arc::new(Adversarial { k, reliability: Some(Reliability { home, data_dir }) })
}

pub(super) fn claims_arm(k: u64) -> Arc<dyn Arm> {
    Arc::new(Claims { k })
}

fn need_python() -> Result<()> {
    if python::find().is_none() {
        bail!("this arm executes model scripts, and python was not found on PATH");
    }
    Ok(())
}

/// One session that replied.
struct Reply {
    number: u64,
    /// Index into the arm's models.
    model: usize,
    text: String,
}

/// Run the sessions. Returns (job index, final answer) of those that gave one,
/// and the last error.
async fn launch(ctx: &ArmCtx, role: &str, jobs: &[Job]) -> (Vec<(usize, String)>, Option<anyhow::Error>) {
    for j in jobs {
        ctx.note(json!({"session": j.number, "role": role, "model": j.model.label}));
    }
    let mut replies = Vec::new();
    let mut failure = None;
    for (i, r) in sessions(ctx, jobs, DEFAULT_MAX_TURNS).await.into_iter().enumerate() {
        match r {
            Ok(Some(text)) if !text.trim().is_empty() => replies.push((i, text)),
            Ok(_) => {}
            Err(e) => {
                ctx.note(json!({"session": jobs[i].number, "session_failed": format!("{e:#}")}));
                failure = Some(e);
            }
        }
    }
    (replies, failure)
}

/// Solver sessions `first..first + n`, round-robin over the models.
async fn solvers(ctx: &ArmCtx, first: u64, n: u64, prompt: &str) -> (Vec<Reply>, Option<anyhow::Error>) {
    let jobs: Vec<Job> = (first..first + n).map(|i| Job::round_robin(ctx, i, prompt)).collect();
    let (replies, mut failure) = launch(ctx, "solver", &jobs).await;
    if replies.is_empty() && failure.is_none() {
        // Every solver was refused: the task is refused.
        if let (n, Some(msg)) = ctx.refusals() {
            if n > 0 {
                failure = Some(anyhow::anyhow!("{msg}"));
            }
        }
    }
    let replies = replies.into_iter().map(|(i, text)| Reply { number: jobs[i].number, model: jobs[i].number as usize % ctx.models.len(), text }).collect();
    (replies, failure)
}

/// Keep answer extraction reading the response when an appendix follows it: a
/// one-line response without a marked answer gets one.
fn mark_answer(checker: Checker, mut response: String) -> String {
    if final_answer(&response).is_none() {
        let bare = match checker {
            Checker::Choice => extract_choice(&response),
            Checker::ExactStr | Checker::ExactInt => Some(response.trim().to_string()).filter(|s| !s.is_empty() && !s.contains('\n')),
            _ => None,
        };
        if let Some(a) = bare {
            response.push_str(&format!("\n\nANSWER: {a}"));
        }
    }
    response
}

/// The appendix of a final response. It holds no code fence and no boxed
/// value, so answer extraction still reads the response above it.
fn section(title: &str, lines: &[String], none: &str) -> String {
    let body = if lines.is_empty() { format!("- {none}") } else { lines.join("\n") };
    format!("\n\n## {title}\n{}", body.replace("\\boxed", "boxed").replace("```", "'''"))
}

/// A statement to prove, which may be false.
fn is_proof(task: &Task) -> bool {
    task.prompt.trim_start().to_ascii_lowercase().starts_with("try to prove")
}

/// Whether the last `VERDICT:` line of a response says the statement is false.
fn disproved(response: &str) -> bool {
    response.lines().rev().map(str::to_ascii_uppercase).find(|l| l.contains("VERDICT:")).is_some_and(|l| l.contains("DISPROVED"))
}

fn solver_prompt(task: &Task, ctx: &ArmCtx) -> String {
    let mut p = ctx.prompt(task);
    if is_proof(task) {
        p.push_str(&format!(
            "\n\nThe statement may be false. End with a line `VERDICT: PROVED` or `VERDICT: DISPROVED`. If it is false, also give the nearest true statement on a line starting `{NEAREST}`."
        ));
    }
    p
}

fn refuter_prompt(task: &Task, ctx: &ArmCtx, answer: Option<&str>, argument: &str) -> String {
    let aim = if is_proof(task) {
        "Attack the statement itself: look for a counterexample to the statement as written. Print REFUTED only when your computation exhibits one."
    } else {
        "Find a concrete counterexample, a failing small case, or a wrong step."
    };
    format!(
        "You are the refuter. Try to falsify the candidate solution below. {aim}\n\nPROBLEM:\n{}\n\nCANDIDATE FINAL ANSWER: {}\n\nCANDIDATE ARGUMENT:\n{}\n\nIf you can falsify it, end your reply with one ```python block holding a self-contained script that prints `REFUTED: <reason>` and exits 0 only when its computation demonstrates the failure. throng runs the script itself; your description of its output counts for nothing. Otherwise reply NO REFUTATION FOUND.",
        ctx.prompt(task),
        answer.unwrap_or("(none stated)"),
        clip(argument, 20_000)
    )
}

/// A model other than the solver's, when there is one.
fn other_model(ctx: &ArmCtx, solver: usize) -> usize {
    let n = ctx.models.len();
    (1..n).map(|i| (solver + i) % n).find(|i| ctx.models[*i].label != ctx.models[solver].label).unwrap_or(solver)
}

/// The statement given after [`NEAREST`], up to the next blank or verdict line.
fn nearest_true(text: &str) -> Option<String> {
    let at = text.rfind(NEAREST)? + NEAREST.len();
    let said: Vec<&str> = text[at..].lines().enumerate().take_while(|(i, l)| *i == 0 || (!l.trim().is_empty() && !l.contains("VERDICT"))).map(|(_, l)| l.trim()).collect();
    let said = said.join(" ").trim_matches(|c: char| c == '*' || c.is_whitespace()).to_string();
    (!said.is_empty()).then_some(said)
}

/// The solver replies of one task and what refutation made of them.
struct Trial {
    replies: Vec<Reply>,
    clusters: Vec<Cluster>,
    /// Replies whose answer a refuter examined, and those whose answer fell.
    examined: HashSet<usize>,
    fallen: HashSet<usize>,
}

impl Trial {
    fn refuted(&self, c: &Cluster) -> bool {
        c.members.iter().any(|m| self.fallen.contains(m))
    }

    fn weight(&self, c: &Cluster, weights: &[f64]) -> f64 {
        c.members.iter().map(|&m| weights[self.replies[m].model]).sum()
    }

    /// Cluster indices, best first: unrefuted, weight, size, earliest.
    fn ranked(&self, weights: &[f64]) -> Vec<usize> {
        let mut order: Vec<usize> = (0..self.clusters.len()).collect();
        order.sort_by(|&a, &b| {
            let (a, b) = (&self.clusters[a], &self.clusters[b]);
            self.refuted(a)
                .cmp(&self.refuted(b))
                .then_with(|| self.weight(b, weights).total_cmp(&self.weight(a, weights)))
                .then(b.members.len().cmp(&a.members.len()))
                .then(a.representative.cmp(&b.representative))
        });
        order
    }

    /// Cluster all replies. A new reply that joins a refuted answer falls with it.
    async fn recluster(&mut self, task: &Task, ctx: &ArmCtx) {
        let texts: Vec<String> = self.replies.iter().map(|r| r.text.clone()).collect();
        self.clusters = cluster(task, &texts, ctx).await;
        for c in &self.clusters {
            if c.members.iter().any(|m| self.fallen.contains(m)) {
                self.fallen.extend(&c.members);
            }
            if c.members.iter().any(|m| self.examined.contains(m)) {
                self.examined.extend(&c.members);
            }
        }
    }

    /// A verified counterexample to a statement sinks every claimed proof of it.
    fn sink_proofs(&mut self) {
        for (i, r) in self.replies.iter().enumerate() {
            if !disproved(&r.text) {
                self.examined.insert(i);
                self.fallen.insert(i);
            }
        }
    }
}

/// Tokens, dollars and milliseconds of one session, from the transcript.
fn session_spend(transcript: &[(u64, Value)], number: u64) -> (u64, f64, u64) {
    transcript.iter().map(|t| &t.1).filter(|r| r["session"] == number).fold((0, 0.0, 0), |(tokens, usd, ms), r| {
        let used = serde_json::from_value::<Usage>(r["usage"].clone()).map_or(0, |u| u.total_tokens());
        (tokens + used, usd + r["cost_usd"].as_f64().unwrap_or(0.0), ms + r["total_ms"].as_u64().unwrap_or(0))
    })
}

impl Adversarial {
    /// The vote weight of each model (its verified pass rate on this kind of
    /// task; the prior, equal for all, without a record) and its table id.
    fn weights(&self, ctx: &ArmCtx, kind: &str) -> (Vec<f64>, Vec<String>) {
        let Some(r) = &self.reliability else { return (vec![1.0; ctx.models.len()], vec![]) };
        let registry = models::Registry::load(&r.home);
        let table = OutcomeTable::load(&r.home, &r.data_dir, &registry);
        let ids: Vec<String> = ctx.models.iter().map(|m| registry.resolve_label(&m.label).map_or_else(|| m.label.clone(), |e| e.id.clone())).collect();
        let weights = ids.iter().map(|id| table.get(kind, id).cloned().unwrap_or_default().pass_rate()).collect();
        (weights, ids)
    }

    /// Record, per solver whose answer was examined, whether it survived.
    fn record(&self, task: &Task, ctx: &ArmCtx, kind: &str, ids: &[String], t: &Trial) {
        let Some(r) = &self.reliability else { return };
        let ts_ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
        let transcript = ctx.spent().transcript;
        for (i, reply) in t.replies.iter().enumerate().filter(|(i, _)| t.examined.contains(i)) {
            let (tokens, cost_usd, latency_ms) = session_spend(&transcript, reply.number);
            let o = Outcome {
                ts_ms,
                model: ids[reply.model].clone(),
                route: ctx.models[reply.model].label.clone(),
                kind: kind.to_string(),
                task: task.id.clone(),
                suite: 0,
                passed: !t.fallen.contains(&i),
                tokens,
                cost_usd,
                latency_ms,
                source: "eval".to_string(),
            };
            let written = append_outcome(&r.home, &o);
            ctx.note(json!({"outcome": {"model": o.model, "kind": kind, "passed": o.passed, "error": written.err().map(|e| e.to_string())}}));
        }
    }

    /// One refuter per candidate cluster; only a script that throng ran and
    /// that demonstrated the failure refutes.
    async fn attack(&self, task: &Task, ctx: &ArmCtx, t: &mut Trial, candidates: &[usize], found: &mut Vec<Evidence>) -> Result<()> {
        let mut jobs = Vec::new();
        let mut claims = Vec::new();
        for (i, &c) in candidates.iter().enumerate() {
            let rep = &t.replies[t.clusters[c].representative];
            let answer = final_answer(&rep.text).unwrap_or_else(|| t.clusters[c].key.clone());
            claims.push(if is_proof(task) { "the statement is false".to_string() } else { format!("candidate of session {} (answer {}) is wrong", rep.number, clip(&answer, 80)) });
            let model = ctx.models[other_model(ctx, rep.model)].clone();
            jobs.push(Job { number: self.k + i as u64, model, prompt: refuter_prompt(task, ctx, Some(&answer), &rep.text) });
        }
        let (replies, _) = launch(ctx, "refuter", &jobs).await;
        for (i, text) in replies {
            let c = &t.clusters[candidates[i]];
            // A claimed disproof agrees with a counterexample to the statement.
            let agrees = is_proof(task) && disproved(&t.replies[c.representative].text);
            let script = evidence::blocks(&text).into_iter().rev().find(|b| evidence::is_python(&b.lang));
            let mut verified = false;
            if let Some(b) = script {
                let e = evidence::refutation(&claims[i], &b.body).await?;
                ctx.note(json!({"session": jobs[i].number, "evidence": e}));
                verified = e.passed;
                found.push(e);
            }
            t.examined.extend(&c.members);
            if verified && !agrees {
                t.fallen.extend(&c.members);
            }
            ctx.note(json!({"refuter": jobs[i].number, "answer": c.key, "verified_script": verified, "refuted": verified && !agrees}));
        }
        Ok(())
    }
}

#[async_trait::async_trait]
impl Arm for Adversarial {
    fn name(&self) -> String {
        format!("{}:{}", if self.reliability.is_some() { "collective" } else { "refute" }, self.k)
    }

    async fn solve(&self, task: &Task, ctx: &ArmCtx) -> Result<ArmOutput> {
        need_python()?;
        let proof = is_proof(task);
        let checker = ctx.suite.meta.checker;
        let kind = if proof {
            "eval-proof"
        } else if checker.is_code() {
            "eval-code"
        } else {
            "eval-answer"
        };
        let (weights, ids) = self.weights(ctx, kind);
        if self.reliability.is_some() {
            let named: serde_json::Map<String, Value> = ctx.models.iter().zip(&weights).map(|(m, w)| (m.label.clone(), json!(w))).collect();
            ctx.note(json!({"kind": kind, "weights": named}));
        }

        let prompt = solver_prompt(task, ctx);
        let (replies, failure) = solvers(ctx, 0, self.k, &prompt).await;
        if replies.is_empty() {
            return match failure {
                Some(e) => Err(e),
                None => Ok(ctx.output(String::new())),
            };
        }
        let mut t = Trial { replies, clusters: vec![], examined: HashSet::new(), fallen: HashSet::new() };
        t.recluster(task, ctx).await;

        let mut found: Vec<Evidence> = Vec::new();
        let candidates: Vec<usize> = t.ranked(&weights).into_iter().take(TOP).collect();
        self.attack(task, ctx, &mut t, &candidates, &mut found).await?;
        let is_false = proof && found.iter().any(|e| e.passed);
        if is_false {
            t.sink_proofs();
        }

        if !candidates.is_empty() && candidates.iter().all(|&c| t.refuted(&t.clusters[c])) {
            if let Err(why) = ctx.budget_open() {
                ctx.note(json!({"repair": "skipped", "why": why.to_string()}));
            } else {
                let proofs: Vec<String> = found.iter().filter(|e| e.passed).map(|e| format!("{}\n```python\n{}```\nOutput:\n{}", e.claim, e.script, clip(&e.stdout, 2000))).collect();
                let repair = format!(
                    "{prompt}\n\nEarlier candidate answers were refuted. These counterexamples were executed and verified:\n\n{}\n\nAnswer again, taking them into account.",
                    proofs.join("\n\n")
                );
                let n = (self.k / 2).max(1);
                ctx.note(json!({"repair": "all candidates refuted", "sessions": n}));
                let (more, _) = solvers(ctx, self.k + TOP as u64, n, &repair).await;
                t.replies.extend(more);
                t.recluster(task, ctx).await;
                if is_false {
                    t.sink_proofs();
                }
            }
        }

        // No answer to cluster (a code task without code): the first reply.
        let order = t.ranked(&weights);
        let best = order.first().map(|&c| &t.clusters[c]);
        // A repair solver has seen the counterexamples, so it speaks for its cluster.
        let rep = best.map_or(0, |c| c.members.iter().copied().find(|&m| t.replies[m].number >= self.k).unwrap_or(c.representative));
        let refuted = best.map_or_else(|| t.fallen.contains(&rep), |c| t.refuted(c));
        let response = t.replies[rep].text.clone();
        ctx.note(json!({"picked_session": t.replies[rep].number, "answer": best.map(|c| &c.key), "size": best.map(|c| c.members.len()), "weight": best.map(|c| t.weight(c, &weights)), "refuted": refuted, "statement_false": is_false}));
        self.record(task, ctx, kind, &ids, &t);

        let mut text = if is_false {
            let mut s = String::from("The statement as written is false.\n");
            for e in found.iter().filter(|e| e.passed) {
                s.push_str(&format!("\nVerified counterexample: {}\nScript:\n```python\n{}```\nOutput:\n{}\n", e.claim, e.script, e.stdout));
            }
            if let Some(n) = t.replies.iter().rev().find_map(|r| nearest_true(&r.text)) {
                s.push_str(&format!("\nNearest true statement proposed: {n}\n"));
            }
            if !refuted {
                s.push_str(&format!("\n{response}"));
            }
            s
        } else if refuted {
            format!("{}\n\nNote: this answer was refuted (see Evidence); no unrefuted answer was found.", mark_answer(checker, response))
        } else {
            mark_answer(checker, response)
        };
        text.push_str(&section("Evidence", &found.iter().map(Evidence::line).collect::<Vec<_>>(), "no script was executed"));
        Ok(ctx.output(text))
    }
}

struct Claims {
    k: u64,
}

/// (the response without its CLAIMS block, the claims with their checks).
pub fn parse_claims(text: &str) -> (String, Vec<(String, String)>) {
    let heading = |l: &str| l.trim_start_matches(|c: char| "#*_ \t".contains(c)).starts_with("CLAIMS");
    let mut at = None;
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        if heading(line) {
            at = Some(offset);
        }
        offset += line.len();
    }
    let Some(at) = at else { return (text.to_string(), vec![]) };
    let (body, rest) = text.split_at(at);
    let mut claims = Vec::new();
    for (i, b) in evidence::blocks(rest).into_iter().filter(|b| evidence::is_python(&b.lang)).take(MAX_CLAIMS).enumerate() {
        let said: Vec<&str> = b.before.lines().map(str::trim).filter(|l| !l.is_empty() && !heading(l)).collect();
        let said = said.join(" ");
        claims.push((if said.is_empty() { format!("claim {}", i + 1) } else { said }, b.body));
    }
    let mut body = body.trim_end().to_string();
    // An answer written after the block still counts.
    if final_answer(&body).is_none() {
        if let Some(a) = final_answer(rest.rsplit("```").next().unwrap_or("")) {
            body.push_str(&format!("\nANSWER: {a}"));
        }
    }
    (body, claims)
}

/// One solver's answer and how its checks went.
struct Claimant {
    number: u64,
    body: String,
    checks: Vec<(Evidence, String)>,
}

impl Claimant {
    fn ratio(&self) -> f64 {
        if self.checks.is_empty() {
            0.0
        } else {
            self.checks.iter().filter(|c| c.0.passed).count() as f64 / self.checks.len() as f64
        }
    }
}

async fn run_checks(ctx: &ArmCtx, session: u64, claims: &[(String, String)]) -> Result<Vec<(Evidence, String)>> {
    let mut out = Vec::new();
    for (claim, script) in claims {
        let (e, stderr) = evidence::check(claim, script).await?;
        ctx.note(json!({"session": session, "evidence": e, "stderr": clip(&stderr, 2000)}));
        out.push((e, stderr));
    }
    Ok(out)
}

#[async_trait::async_trait]
impl Arm for Claims {
    fn name(&self) -> String {
        format!("claims:{}", self.k)
    }

    async fn solve(&self, task: &Task, ctx: &ArmCtx) -> Result<ArmOutput> {
        need_python()?;
        let prompt = format!("{}\n\n{CLAIMS_FORMAT}", ctx.prompt(task));
        let (replies, failure) = solvers(ctx, 0, self.k, &prompt).await;
        if replies.is_empty() {
            return match failure {
                Some(e) => Err(e),
                None => Ok(ctx.output(String::new())),
            };
        }
        let mut all = Vec::new();
        // Revision sessions, and whose answer each revises.
        let (mut jobs, mut revises) = (Vec::new(), Vec::new());
        for r in &replies {
            let (body, claims) = parse_claims(&r.text);
            let checks = run_checks(ctx, r.number, &claims).await?;
            let failed: Vec<String> =
                checks.iter().filter(|c| !c.0.passed).map(|(e, err)| format!("Claim: {}\nexit {}\nstdout:\n{}\nstderr:\n{}", e.claim, e.exit_code, clip(&e.stdout, 2000), clip(err, 2000))).collect();
            if !failed.is_empty() {
                let ask = format!(
                    "{prompt}\n\nYou answered this before. Your previous reply:\n{}\n\nthrong ran your checks. These failed or crashed:\n\n{}\n\nRevise once: fix the answer or the checks, and reply with the full final answer and CLAIMS block again.",
                    clip(&r.text, 20_000),
                    failed.join("\n\n")
                );
                jobs.push(Job { number: self.k + r.number, model: ctx.models[r.model].clone(), prompt: ask });
                revises.push(all.len());
            }
            all.push(Claimant { number: r.number, body, checks });
        }
        let (revised, _) = launch(ctx, "revision", &jobs).await;
        for (i, text) in revised {
            let (body, claims) = parse_claims(&text);
            if claims.is_empty() {
                ctx.note(json!({"session": jobs[i].number, "revision": "no claims; the first answer stands"}));
                continue;
            }
            let checks = run_checks(ctx, jobs[i].number, &claims).await?;
            all[revises[i]] = Claimant { number: jobs[i].number, body, checks };
        }

        let bodies: Vec<String> = all.iter().map(|c| c.body.clone()).collect();
        let mut clusters = cluster(task, &bodies, ctx).await;
        // In millionths, so equal sums of different fractions tie. The sort is
        // stable: ties keep the order by size, then sample.
        let weight = |c: &Cluster| (c.members.iter().map(|&m| all[m].ratio()).sum::<f64>() * 1e6).round() as u64;
        clusters.sort_by_key(|c| std::cmp::Reverse(weight(c)));
        let best = clusters.first();
        let rep = best.map_or(0, |c| c.members.iter().copied().fold(c.representative, |a, b| if all[b].ratio() > all[a].ratio() { b } else { a }));
        let table: Vec<Value> = clusters.iter().map(|c| json!({"answer": c.key, "size": c.members.len(), "weight": weight(c) as f64 / 1e6})).collect();
        ctx.note(json!({"picked_session": all[rep].number, "clusters": table}));
        let verified: Vec<String> = all[rep].checks.iter().filter(|c| c.0.passed).map(|c| c.0.line()).collect();
        let text = mark_answer(ctx.suite.meta.checker, all[rep].body.clone());
        Ok(ctx.output(format!("{text}{}", section("Verified claims", &verified, "none of this answer's claims passed its check"))))
    }
}
