//! The reasoning core: an interchangeable language model that constructs and
//! revises the Converger's representations. It never edits the world and
//! never declares success; it returns JSON proposals that the runtime
//! validates, executes and scores.

use super::ledger::State;
use super::reality::*;
use crate::llm::{ChatRequest, Message, Provider};
use anyhow::{anyhow, Result};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::sync::Arc;

/// One model answer and what it cost.
pub struct Thought {
    pub text: String,
    pub tokens: u64,
    pub usd: f64,
}

#[async_trait::async_trait]
pub trait Reasoner: Send + Sync {
    async fn think(&self, system: &str, user: &str) -> Result<Thought>;
    fn name(&self) -> String;
}

/// A reasoner over any throng provider (claude-code/haiku by default).
pub struct ProviderReasoner {
    pub provider: Arc<dyn Provider>,
    pub model: String,
}

#[async_trait::async_trait]
impl Reasoner for ProviderReasoner {
    async fn think(&self, system: &str, user: &str) -> Result<Thought> {
        let req = ChatRequest { model: self.model.clone(), messages: vec![Message::system(system), Message::user(user)], tools: vec![], native_tools: false, temperature: Some(0.3), seed: None, max_tokens: 12000, num_ctx: None };
        let r = self.provider.chat(&req, &|_| {}).await.map_err(|e| anyhow!("{e}"))?;
        let price = self.provider.model_price(&self.model).or_else(|| self.provider.model_price(&crate::llm::claude_lane::canonical_model(&self.model)));
        let usd = price.map(|p| r.usage.cost_usd(&p)).unwrap_or(0.0);
        Ok(Thought { text: r.text, tokens: r.usage.total_tokens(), usd })
    }
    fn name(&self) -> String {
        format!("{}/{}", self.provider.kind(), self.model)
    }
}

pub const SYSTEM: &str = "You are the reasoning core of a Converger, a computational entity that sits above coding agents.\n\
You do not edit files and you do not execute anything. You construct COUNTERFACTUAL REALITIES: concrete hypothetical versions of this repository in which the terminal objective has ALREADY been achieved. For each one you name the CAUSAL VARIABLES (conditions on the code's behavior) that make it true there, and give every variable an executable PROBE. You then commission bounded EXPERIMENTS that agents execute in the real repository, each with falsifiable PREDICTIONS about which probes will hold afterwards.\n\
The runtime runs your probes and the agents, compares every prediction with what actually happened, and shows you the evidence. Wrong predictions mean your causal model is wrong somewhere: find where, refute it, and build better counterfactuals. Never repeat a refuted hypothesis.\n\
Rules for probes:\n\
- A probe is a short standalone Python 3 program run with the repository root as the working directory (the repository is importable). Exit status 0 means the condition HOLDS. Use plain assert statements for the condition so a failure raises AssertionError.\n\
- Probes must observe behavior (call functions, check results) rather than grep source text whenever possible. They must not write, delete or modify any file, must not use the network, and must finish in a few seconds.\n\
- Each probe tests one specific condition that is narrower than the whole objective, so that probes tell you WHERE the world differs from the counterfactual.\n\
- The repository exactly as it was before any change is at the path in the environment variable CONVERGE_ORIGIN. When a requirement says behavior must be preserved (same results as today), compare against the ORIGINAL code loaded from there (importlib.util.spec_from_file_location under a different module name, or a subprocess with cwd=CONVERGE_ORIGIN) on many generated inputs, instead of writing your own reference implementation.\n\
- Probes run with a time limit of about 30 seconds; a probe that times out or crashes counts as NOT holding. For speed requirements, run the workload in a subprocess with its own timeout inside the probe, and keep the whole probe well under the limit.\n\
Rules for experiments:\n\
- An experiment is one bounded instruction for a coding agent (who sees only the instruction and the repository). Say exactly what to change and what must stay true; name files and functions. Do not ask it to edit or create test files unless the objective requires new tests.\n\
- Predict, for each variable you name in `predict`, whether its probe will hold after the experiment, and the terminal effect: \"improve\", \"same\" or \"satisfy\".\n\
Reply with ONE JSON object and nothing else.";

pub fn construct_prompt(terminal: &TerminalReality, obs: &ObservedReality, repo: &str, k_cf: usize, k_exp: usize) -> String {
    format!(
        "TERMINAL OBJECTIVE (immutable):\n{obj}\n\nTerminal probe: `{probe}`\nObserved now: {p} passed, {f} failed. Failing: {failing}\nProbe output tail:\n{tail}\n\nREPOSITORY:\n{repo}\n\n\
ACCEPTANCE (the terminal reality, written once and then sealed and immutable): split the objective into its requirement clauses and give EACH clause an acceptance probe. `clause` must be a VERBATIM quote from the objective text (the runtime rejects anything else). Cover every requirement the objective states, including ones the visible tests do not check; make each probe exercise the behavior with several concrete inputs the clause implies (edge cases included). The run succeeds only when the terminal probe passes AND every acceptance probe holds, so a wrong probe makes success impossible: assert only what the clause truly requires.\nConstruct {k_cf} competing counterfactual realities in which the objective is already achieved, differing in WHY it holds (the causes they assume). Then commission up to {k_exp} experiments, targeting the counterfactual you believe most, and if possible one that would discriminate between counterfactuals.\n\
For every variable also give `holds_now`: your prediction of whether its probe holds in the CURRENT repository. The runtime checks these immediately.\n\
JSON schema:\n{{\"acceptance\":[{{\"id\":\"a1\",\"clause\":\"<verbatim quote>\",\"probe\":{{\"lang\":\"python\",\"code\":\"...\"}}}}],\n\"counterfactuals\":[{{\"id\":\"cf1\",\"story\":\"In this reality the objective holds because ...\",\"credence\":0.6,\"variables\":[\"v1\",\"v2\"]}}],\n\"variables\":[{{\"id\":\"v1\",\"statement\":\"...\",\"holds_now\":false,\"probe\":{{\"lang\":\"python\",\"code\":\"...\"}}}}],\n\"dependencies\":[{{\"from\":\"v1\",\"to\":\"terminal\",\"why\":\"...\"}}],\n\"experiments\":[{{\"id\":\"e1\",\"counterfactual\":\"cf1\",\"targets\":[\"v1\"],\"instruction\":\"...\",\"predict\":{{\"v1\":true}},\"predict_terminal\":\"improve\"}}]}}",
        obj = terminal.objective,
        probe = terminal.probe,
        p = obs.terminal.passed,
        f = obs.terminal.failed,
        failing = obs.terminal.failing.join(", "),
        tail = cap(&obs.terminal.tail, 2500),
    )
}

pub fn revise_prompt(s: &State, repo: &str, last: &[(Evidence, String)], drift: Option<&str>, k_exp: usize, mutation: bool) -> String {
    let t = s.terminal.as_ref().unwrap();
    let mut b = format!("TERMINAL OBJECTIVE (immutable):\n{}\n\nIteration {}. Distance to terminal reality: {:.3} (0 = achieved).\nTerminal probe: {} passed, {} failed. Failing: {}\nProbe output tail:\n{}\n", t.objective, s.iteration, s.distance(), s.observed.terminal.passed, s.observed.terminal.failed, s.observed.terminal.failing.join(", "), cap(&s.observed.terminal.tail, 2000));
    if let Some(d) = drift {
        b.push_str(&format!("\nWORLD CHANGED WITHOUT ANY EXPERIMENT (environment drift): {d}\nRe-examine your assumptions against the current repository.\n"));
    }
    if !t.acceptance.is_empty() {
        b.push_str("\nACCEPTANCE CLAUSES (sealed terminal reality; all must hold):\n");
        for a in &t.acceptance {
            let r = s.observed.acceptance.get(&a.id);
            let o = match r.and_then(|r| r.holds) {
                Some(true) => "HOLDS",
                Some(false) => "does not hold",
                None => "probe broken",
            };
            b.push_str(&format!("- {} {}{}: \"{}\"\n", a.id, o, if a.repaired { " (probe repaired once)" } else { "" }, a.clause));
            if r.and_then(|r| r.holds) != Some(true) {
                if let Some(r) = r {
                    b.push_str(&format!("    probe output: {}\n", cap(&r.tail, 400)));
                }
            }
        }
    }
    b.push_str("\nCOUNTERFACTUALS:\n");
    for c in s.counterfactuals.values() {
        b.push_str(&format!("- {} [{:?}, credence {:.2}, gen {}]: {}\n  variables: {}\n", c.id, c.status, c.credence, c.generation, c.story, c.variables.join(", ")));
    }
    b.push_str("\nCAUSAL VARIABLES (observed now):\n");
    for v in s.variables.values() {
        let r = s.observed.variables.get(&v.id);
        let o = match r.and_then(|r| r.holds) {
            Some(true) => "HOLDS",
            Some(false) => "does not hold",
            None => "probe broken",
        };
        b.push_str(&format!("- {} [{:?}] {}: {}\n", v.id, v.status, o, v.statement));
        if r.and_then(|r| r.holds) != Some(true) {
            if let Some(r) = r {
                b.push_str(&format!("    probe output: {}\n", cap(&r.tail, 300)));
            }
        }
    }
    if !s.dependencies.is_empty() {
        b.push_str("\nDEPENDENCIES (strength from evidence):\n");
        for d in &s.dependencies {
            b.push_str(&format!("- {} -> {} ({:.2})\n", d.from, d.to, d.strength));
        }
    }
    if !last.is_empty() {
        b.push_str("\nEVIDENCE FROM THE LAST EXPERIMENTS:\n");
        for (e, diff) in last {
            b.push_str(&format!("- {} adopted={} agent_ok={} terminal {:?} -> {:?}: predicted {}, observed {}\n  agent said: {}\n", e.experiment, e.adopted, e.agent_ok, e.before_terminal, e.after_terminal, e.terminal_predicted, e.terminal_observed, cap(&e.agent_summary, 400)));
            for (v, (p, o)) in &e.checks {
                let o = o.map(|x| x.to_string()).unwrap_or("broken".into());
                let mark = if Some(*p).map(|x| x.to_string()) == Some(o.clone()) { "ok" } else { "WRONG" };
                b.push_str(&format!("    {v}: predicted {p}, observed {o} [{mark}]\n"));
            }
            if !diff.is_empty() {
                b.push_str(&format!("  change made:\n{}\n", cap(diff, 1800)));
            }
        }
    }
    let older: Vec<&Evidence> = s.evidence.iter().rev().skip(last.len()).take(8).collect();
    if !older.is_empty() {
        b.push_str("\nEARLIER EVIDENCE:\n");
        for e in older {
            let (r, n) = e.accuracy();
            b.push_str(&format!("- it{} {}: {} ({} -> {}), predictions {r}/{n} right, adopted={}\n", e.iteration, e.experiment, e.terminal_observed, fmt2(e.distance_before), fmt2(e.distance_after), e.adopted));
        }
    }
    if !s.refuted.is_empty() {
        b.push_str(&format!("\nREFUTED (never propose again): {}\n", s.refuted.join(" | ")));
    }
    b.push_str(&format!("\nREPOSITORY NOW:\n{repo}\n\n"));
    if mutation {
        b.push_str(&format!("Revise the causal model with this evidence: refute variables or counterfactuals the evidence contradicts (cite why), adjust credences, add new variables (with probes) and new counterfactuals where the evidence points, then commission up to {k_exp} next experiments. If the terminal probe passes but some lead variables do not hold, decide whether those variables are truly necessary (refute them if not) or commission the work. Work on every acceptance clause that does not hold. An acceptance probe may be repaired at most once, and only if its output shows the probe itself is broken or asserts something its clause does not require (`repair_acceptance`); the clause never changes.\nJSON schema:\n{{\"assessment\":\"what the evidence shows\",\"repair_acceptance\":[],\"refute\":[{{\"id\":\"v2\",\"why\":\"...\"}}],\"credence\":{{\"cf1\":0.3}},\"new_variables\":[...same as variables...],\"new_counterfactuals\":[...],\"dependencies\":[...],\"experiments\":[...]}}"));
    } else {
        b.push_str(&format!("Commission up to {k_exp} next experiments for the existing counterfactuals and variables (the causal model is fixed in this configuration).\nJSON schema:\n{{\"assessment\":\"...\",\"experiments\":[...]}}"));
    }
    b
}

/// Prompt for the ablation without counterfactual construction: the same
/// loop and evidence, but the model plans tasks directly from the objective.
pub fn direct_prompt(terminal: &TerminalReality, obs: &ObservedReality, repo: &str, history: &str, k_exp: usize) -> String {
    let mut acc = String::new();
    if !terminal.sealed {
        acc.push_str("\nAlso split the objective into its requirement clauses and give EACH one an acceptance probe (a short Python program run in the repository root; exit 0 iff the clause holds; use assert; read-only). `clause` must be a verbatim quote of the objective. Add them as \"acceptance\":[{\"id\":\"a1\",\"clause\":\"...\",\"probe\":{\"lang\":\"python\",\"code\":\"...\"}}] in the same JSON object.\n");
    } else {
        for a in &terminal.acceptance {
            let o = match obs.acceptance.get(&a.id).and_then(|r| r.holds) {
                Some(true) => "holds",
                Some(false) => "does NOT hold",
                None => "probe broken",
            };
            acc.push_str(&format!("- requirement {}: \"{}\" {}\n", a.id, a.clause, o));
        }
        if !acc.is_empty() {
            acc = format!("\nREQUIREMENTS:\n{acc}");
        }
    }
    let base = format!(
        "OBJECTIVE:\n{}\n\nTest command `{}`: {} passed, {} failed. Failing: {}\nOutput tail:\n{}\n\nHISTORY:\n{}\n\nREPOSITORY:\n{}\n\nPlan up to {} tasks for coding agents that move the repository toward the objective.\nJSON schema:\n{{\"experiments\":[{{\"id\":\"e1\",\"targets\":[],\"instruction\":\"...\",\"predict\":{{}},\"predict_terminal\":\"improve\"}}]}}",
        terminal.objective,
        terminal.probe,
        obs.terminal.passed,
        obs.terminal.failed,
        obs.terminal.failing.join(", "),
        cap(&obs.terminal.tail, 2000),
        if history.is_empty() { "(none)" } else { history },
        repo,
        k_exp
    );
    format!("{base}{acc}")
}

fn fmt2(x: f64) -> String {
    format!("{x:.2}")
}

pub fn cap(s: &str, n: usize) -> String {
    if s.len() <= n {
        return s.to_string();
    }
    let mut i = n;
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    format!("{}...", &s[..i])
}

#[derive(Debug, Default, Deserialize)]
pub struct VarIn {
    pub id: String,
    #[serde(default)]
    pub statement: String,
    #[serde(default, deserialize_with = "lenient_bool")]
    pub holds_now: Option<bool>,
    #[serde(default, deserialize_with = "lenient_probe")]
    pub probe: Option<Probe>,
}

/// A probe as an object, or as bare Python code.
fn lenient_probe<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Option<Probe>, D::Error> {
    let v: serde_json::Value = serde_json::Value::deserialize(d)?;
    Ok(match v {
        serde_json::Value::String(code) => Some(Probe { lang: "python".into(), code }),
        serde_json::Value::Object(o) => {
            let code = o.get("code").or_else(|| o.get("python")).and_then(|c| c.as_str()).unwrap_or_default().to_string();
            let lang = o.get("lang").and_then(|c| c.as_str()).unwrap_or("python").to_string();
            Some(Probe { lang, code })
        }
        _ => None,
    })
}

fn lenient_bool<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Option<bool>, D::Error> {
    let v: serde_json::Value = serde_json::Value::deserialize(d)?;
    Ok(to_bool(&v))
}

#[derive(Debug, Default, Deserialize)]
pub struct AccIn {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub clause: String,
    #[serde(default, deserialize_with = "lenient_probe")]
    pub probe: Option<Probe>,
}

#[derive(Debug, Default, Deserialize)]
pub struct RepairIn {
    pub id: String,
    #[serde(default)]
    pub why: String,
    #[serde(default, deserialize_with = "lenient_probe")]
    pub probe: Option<Probe>,
}

#[derive(Debug, Default, Deserialize)]
pub struct CfIn {
    pub id: String,
    #[serde(default)]
    pub story: String,
    #[serde(default)]
    pub credence: Option<f64>,
    #[serde(default)]
    pub variables: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
pub struct RefuteIn {
    pub id: String,
    #[serde(default)]
    pub why: String,
}

#[derive(Debug, Default, Deserialize)]
pub struct DepIn {
    pub from: String,
    pub to: String,
    #[serde(default)]
    pub why: String,
}

#[derive(Debug, Default, Deserialize)]
pub struct ExpIn {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub counterfactual: String,
    #[serde(default)]
    pub targets: Vec<String>,
    #[serde(default)]
    pub instruction: String,
    #[serde(default)]
    pub predict: BTreeMap<String, serde_json::Value>,
    #[serde(default)]
    pub predict_terminal: Option<String>,
}

/// The union of construct and revise answers.
#[derive(Debug, Default, Deserialize)]
pub struct Proposal {
    #[serde(default)]
    pub assessment: String,
    #[serde(default)]
    pub counterfactuals: Vec<CfIn>,
    #[serde(default)]
    pub new_counterfactuals: Vec<CfIn>,
    #[serde(default)]
    pub variables: Vec<VarIn>,
    #[serde(default)]
    pub new_variables: Vec<VarIn>,
    #[serde(default)]
    pub dependencies: Vec<DepIn>,
    #[serde(default, deserialize_with = "refutes")]
    pub refute: Vec<RefuteIn>,
    #[serde(default)]
    pub credence: BTreeMap<String, f64>,
    #[serde(default)]
    pub experiments: Vec<ExpIn>,
    #[serde(default)]
    pub acceptance: Vec<AccIn>,
    #[serde(default)]
    pub repair_acceptance: Vec<RepairIn>,
}

/// `refute` as objects or bare ids.
fn refutes<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Vec<RefuteIn>, D::Error> {
    let v: Vec<serde_json::Value> = Vec::deserialize(d)?;
    Ok(v.into_iter()
        .filter_map(|x| match x {
            serde_json::Value::String(id) => Some(RefuteIn { id, why: String::new() }),
            o @ serde_json::Value::Object(_) => serde_json::from_value(o).ok(),
            _ => None,
        })
        .collect())
}

/// Parse a model answer into a proposal (fences, prose and small JSON slips tolerated).
pub fn parse(text: &str) -> Result<Proposal> {
    let a = text.find('{').ok_or_else(|| anyhow!("no JSON object in answer"))?;
    let b = text.rfind('}').ok_or_else(|| anyhow!("no JSON object in answer"))?;
    let raw = &text[a..=b];
    serde_json::from_str(raw).or_else(|_| serde_json::from_str(&crate::agent::repair_json(raw))).map_err(|e| anyhow!("unparsable proposal: {e}"))
}

pub fn to_bool(v: &serde_json::Value) -> Option<bool> {
    match v {
        serde_json::Value::Bool(b) => Some(*b),
        serde_json::Value::String(s) => match s.to_lowercase().as_str() {
            "true" | "holds" | "yes" => Some(true),
            "false" | "no" | "does not hold" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_fenced_proposal_with_bare_refutes() {
        let t = "Here:\n```json\n{\"assessment\":\"x\",\"refute\":[\"v1\",{\"id\":\"v2\",\"why\":\"y\"}],\"experiments\":[{\"id\":\"e1\",\"instruction\":\"do\",\"predict\":{\"v3\":\"true\"}}]}\n```";
        let p = parse(t).unwrap();
        assert_eq!(p.refute.len(), 2);
        let v = parse(r#"{"variables":[{"id":"v","statement":"s","holds_now":"false","probe":"assert 1"}]}"#).unwrap();
        assert_eq!(v.variables[0].probe.as_ref().unwrap().code, "assert 1");
        assert_eq!(v.variables[0].holds_now, Some(false));
        assert_eq!(p.experiments[0].predict.get("v3").and_then(to_bool), Some(true));
    }
}
