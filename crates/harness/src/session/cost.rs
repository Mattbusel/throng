//! Cost accounting for a session: every model call priced with llm-prices
//! (through `llm::pricing`), totals per session, per agent and per model.
//!
//! Plan lanes (a vendor CLI on the user's own subscription, such as Claude
//! Code on a Claude plan) are priced too: the cost the CLI reports for the
//! call, else the API list price of the model behind the lane's alias. The
//! plan pays for those calls; the number is their list-price equivalent, and
//! [`billed_to`] says who is billed.

use crate::llm::Usage;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Tally {
    pub calls: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub usd: f64,
}

impl Tally {
    fn add(&mut self, t: &Tally) {
        self.calls += t.calls;
        self.input_tokens += t.input_tokens;
        self.output_tokens += t.output_tokens;
        self.cache_read_tokens += t.cache_read_tokens;
        self.cache_write_tokens += t.cache_write_tokens;
        self.usd += t.usd;
    }
    pub fn tokens(&self) -> u64 {
        self.input_tokens + self.output_tokens + self.cache_read_tokens + self.cache_write_tokens
    }
    /// What was added since `earlier` (a snapshot of the same tally).
    pub fn since(&self, earlier: &Tally) -> Tally {
        Tally {
            calls: self.calls.saturating_sub(earlier.calls),
            input_tokens: self.input_tokens.saturating_sub(earlier.input_tokens),
            output_tokens: self.output_tokens.saturating_sub(earlier.output_tokens),
            cache_read_tokens: self.cache_read_tokens.saturating_sub(earlier.cache_read_tokens),
            cache_write_tokens: self.cache_write_tokens.saturating_sub(earlier.cache_write_tokens),
            usd: (self.usd - earlier.usd).max(0.0),
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Ledger {
    pub total: Tally,
    pub by_model: BTreeMap<String, Tally>,
    pub by_agent: BTreeMap<String, Tally>,
    /// Calls whose model had no known price (counted at $0).
    pub unpriced: BTreeMap<String, u64>,
}

/// (input, output, cache read, cache write) tokens of a response. Input
/// excludes cached tokens.
pub fn usage_parts(u: &Usage) -> (u64, u64, u64, u64) {
    (u.input_tokens, u.output_tokens, u.cache_read_tokens, u.cache_write_tokens)
}

/// Price of one call in USD, or None when the model has no known price.
pub fn price_call(kind: &str, model: &str, u: &Usage, override_io: Option<(f64, f64)>) -> Option<f64> {
    price_call_reported(kind, model, u, override_io, None)
}

/// Like [`price_call`], with the cost the lane itself reported for the call
/// (`total_cost_usd` from `claude -p`). On a plan lane the reported cost wins;
/// without one the call is priced at the API list price of the model behind
/// the lane's alias, with cache writes at the 1-hour rate (the rate Claude
/// Code's own reported costs reconcile with). A user's price override always wins.
pub fn price_call_reported(kind: &str, model: &str, u: &Usage, override_io: Option<(f64, f64)>, reported: Option<f64>) -> Option<f64> {
    let (i, o, cr, cw) = usage_parts(u);
    if let Some((pi, po)) = override_io {
        return Some((i + cr + cw) as f64 * pi / 1e6 + o as f64 * po / 1e6);
    }
    if is_free(kind) {
        return Some(0.0);
    }
    if let Some((provider, id)) = plan_lane_model(kind, model) {
        if let Some(c) = reported.filter(|c| c.is_finite() && *c >= 0.0) {
            return Some(c);
        }
        // Claude Code's reported costs reconcile with 1-hour cache writes.
        let p = crate::llm::pricing::price_for_ttl(provider, &id, crate::llm::claude_lane::PLAN_CACHE_TTL)?;
        return Some(crate::llm::pricing::cost_usd(&p, i, o, cr, cw));
    }
    let p = crate::llm::pricing::price_for(kind, model)?;
    Some(crate::llm::pricing::cost_usd(&p, i, o, cr, cw))
}

/// A plan lane's model as (API provider kind, canonical model id), for list
/// pricing: `claude-code/haiku` is Anthropic's `claude-haiku-5-5`, and
/// `codex/gpt-6.2-astra@high` is OpenAI's `gpt-6.2-astra` (`codex/default` is
/// whatever Codex reports as its default model). None for kinds that are not
/// plan lanes.
pub fn plan_lane_model(kind: &str, model: &str) -> Option<(&'static str, String)> {
    match kind {
        "claude-code" => Some(("anthropic", crate::llm::claude_lane::canonical_model(model))),
        "codex" => Some(("openai", crate::llm::codex_lane::canonical_model(model))),
        _ => None,
    }
}

/// Credentials that make Claude Code bill a metered account instead of the
/// Claude plan. Claude Code picks them ahead of a plan sign-in or
/// `CLAUDE_CODE_OAUTH_TOKEN` (a cloud provider, a bearer token, an API key,
/// which `claude -p` always uses when present, a named Anthropic profile), and
/// the claude-code lane's processes inherit throng's environment.
const CLAUDE_CODE_METERED_ENV: &[&str] = &["CLAUDE_CODE_USE_BEDROCK", "CLAUDE_CODE_USE_VERTEX", "CLAUDE_CODE_USE_FOUNDRY", "ANTHROPIC_AUTH_TOKEN", "ANTHROPIC_API_KEY", "ANTHROPIC_PROFILE"];

/// Who pays for calls of a provider kind: `claude-plan` (Claude Code on the
/// user's Claude login), `chatgpt-plan` (a ChatGPT-plan lane), `local` (a
/// model on the user's own hardware) or `api` (a metered key). Claude Code
/// with an API key, a bearer token, a cloud provider or a named profile in
/// the environment bills that account: `api`.
pub fn billed_to(kind: &str) -> &'static str {
    // Codex signed in with an API key bills that key. Only a login status
    // this process already read counts here: pricing never starts a process.
    if kind == "codex" && crate::llm::codex_lane::cached_login() == Some(crate::llm::codex_lane::Login::ApiKey) {
        return "api";
    }
    billed_to_in(kind, &|k| std::env::var(k).ok())
}

/// [`billed_to`] with the environment given as a lookup.
pub fn billed_to_in(kind: &str, env: &dyn Fn(&str) -> Option<String>) -> &'static str {
    let set = |k: &str| env(k).is_some_and(|v| !matches!(v.trim().to_ascii_lowercase().as_str(), "" | "0" | "false"));
    match kind {
        "claude-code" if CLAUDE_CODE_METERED_ENV.iter().any(|k| set(k)) => "api",
        "claude-code" => "claude-plan",
        // `codex exec` uses CODEX_API_KEY ahead of a ChatGPT sign-in.
        "codex" | "codex-cli" if set("CODEX_API_KEY") => "api",
        "codex" | "codex-cli" => "chatgpt-plan",
        k if is_free(k) => "local",
        _ => "api",
    }
}

/// What a plan-billed cost is: "list-price equivalent, billed to your Claude plan".
pub fn plan_note(billed_to: &str) -> Option<&'static str> {
    match billed_to {
        "claude-plan" => Some("list-price equivalent, billed to your Claude plan"),
        "chatgpt-plan" => Some("list-price equivalent, billed to your ChatGPT plan"),
        _ => None,
    }
}

/// How a cost is labelled for people: plan-billed costs are list-price
/// equivalents, e.g. "$0.0012 list-price equivalent, billed to your Claude plan".
pub fn usd_label(usd: f64, billed_to: &str) -> String {
    match plan_note(billed_to) {
        Some(n) => format!("${usd:.4} {n}"),
        None if billed_to == "local" => format!("${usd:.4} (local model)"),
        None => format!("${usd:.4}"),
    }
}

/// 6951 -> "6,951".
pub fn thousands(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// Local endpoints cost nothing per token.
pub fn is_free(kind: &str) -> bool {
    matches!(kind, "ollama" | "lmstudio" | "vllm") || kind.starts_with("mock")
}

impl Ledger {
    pub fn record(&mut self, agent: &str, kind: &str, model: &str, u: &Usage, override_io: Option<(f64, f64)>) -> f64 {
        self.record_reported(agent, kind, model, u, override_io, None)
    }

    /// Record a call with the cost its lane reported, if any (see [`price_call_reported`]).
    pub fn record_reported(&mut self, agent: &str, kind: &str, model: &str, u: &Usage, override_io: Option<(f64, f64)>, reported: Option<f64>) -> f64 {
        let (i, o, cr, cw) = usage_parts(u);
        let usd = match price_call_reported(kind, model, u, override_io, reported) {
            Some(c) => c,
            None => {
                *self.unpriced.entry(format!("{kind}/{model}")).or_default() += 1;
                0.0
            }
        };
        let t = Tally { calls: 1, input_tokens: i, output_tokens: o, cache_read_tokens: cr, cache_write_tokens: cw, usd };
        self.add(agent, &format!("{kind}/{model}"), &t);
        usd
    }

    /// Usage a swarm reported as a whole.
    pub fn record_external(&mut self, agent: &str, model: &str, tokens: u64, usd: f64) {
        let t = Tally { calls: 1, input_tokens: tokens, usd, ..Default::default() };
        self.add(agent, model, &t);
    }

    fn add(&mut self, agent: &str, model: &str, t: &Tally) {
        self.total.add(t);
        self.by_model.entry(model.to_string()).or_default().add(t);
        self.by_agent.entry(agent.to_string()).or_default().add(t);
    }

    pub fn usd(&self) -> f64 {
        self.total.usd
    }

    /// Who pays for most of this ledger's tokens (see [`billed_to`]); `api`
    /// when nothing was recorded.
    pub fn billed_to(&self) -> &'static str {
        let mut by: BTreeMap<&'static str, u64> = BTreeMap::new();
        for (m, t) in &self.by_model {
            *by.entry(billed_to(m.split('/').next().unwrap_or(""))).or_default() += t.tokens().max(t.calls);
        }
        by.into_iter().max_by_key(|(_, n)| *n).map(|(b, _)| b).unwrap_or("api")
    }

    pub fn report(&self, budget: Option<f64>) -> String {
        let mut s = format!(
            "session  ${:.4}  {} calls  {} in / {} out / {} cache read / {} cache write tokens",
            self.total.usd, self.total.calls, self.total.input_tokens, self.total.output_tokens, self.total.cache_read_tokens, self.total.cache_write_tokens
        );
        if let Some(b) = budget {
            s.push_str(&format!("\nbudget   ${:.2} ({:.0}% used)", b, if b > 0.0 { self.total.usd / b * 100.0 } else { 0.0 }));
        }
        for (m, t) in &self.by_model {
            let note = plan_note(billed_to(m.split('/').next().unwrap_or(""))).map(|n| format!("  ({n})")).unwrap_or_default();
            s.push_str(&format!("\nmodel    {m:<40} ${:.4}  {} calls  {} tokens{note}", t.usd, t.calls, t.tokens()));
        }
        for (a, t) in &self.by_agent {
            s.push_str(&format!("\nagent    {a:<40} ${:.4}  {} calls  {} tokens", t.usd, t.calls, t.tokens()));
        }
        for (m, n) in &self.unpriced {
            s.push_str(&format!("\nunpriced {m} ({n} calls counted at $0: add price_in/price_out under [providers.<name>])"));
        }
        s
    }
}

/// Context window in tokens for a model.
pub fn context_window(kind: &str, model: &str, num_ctx: Option<u32>) -> u64 {
    if kind == "ollama" || kind == "lmstudio" || kind == "vllm" {
        return num_ctx.unwrap_or(8192) as u64;
    }
    // Claude Code's aliases (sonnet, haiku, opus, fable) stand for Claude models.
    let m = if kind == "claude-code" { crate::llm::claude_lane::canonical_model(model) } else { model.to_string() }.to_ascii_lowercase();
    let m = m.rsplit('/').next().unwrap_or(&m);
    if m.contains("gemini") || m.starts_with("gpt-4.1") || m.contains("llama-4") {
        1_000_000
    } else if m.starts_with("gpt-5") || m.contains("codex") {
        400_000
    } else if m.contains("claude") || m.starts_with("o3") || m.starts_with("o4") {
        200_000
    } else if m.contains("qwen3-coder") || m.contains("grok-4") || m.contains("kimi") {
        256_000
    } else if m.contains("deepseek") || m.starts_with("gpt-4o") || m.contains("devstral") || m.contains("mistral") || m.contains("gpt-oss") {
        128_000
    } else if kind.starts_with("mock") {
        num_ctx.unwrap_or(32_000) as u64
    } else {
        128_000
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ledger_prices_and_tallies() {
        let mut l = Ledger::default();
        let u = Usage { input_tokens: 1_000_000, output_tokens: 0, ..Default::default() };
        let c = l.record("lead", "ollama", "qwen3.5:9b", &u, None);
        assert_eq!(c, 0.0);
        let c = l.record("lead", "openai", "my-endpoint-model", &u, Some((2.0, 8.0)));
        assert!((c - 2.0).abs() < 1e-9);
        let c = l.record("w-0", "anthropic", "claude-sonnet-4-6", &u, None);
        assert!(c > 0.0, "known model is priced");
        l.record("lead", "openai", "no-such-model-xyz", &u, None);
        assert_eq!(l.unpriced.len(), 1);
        assert_eq!(l.total.calls, 4);
        assert_eq!(l.by_agent["lead"].calls, 3);
        assert!(l.report(Some(10.0)).contains("budget"));
    }

    #[test]
    fn plan_lanes_are_priced_and_billed_to_the_plan() {
        let u = Usage { input_tokens: 6, output_tokens: 998, cache_read_tokens: 1944, cache_write_tokens: 4003 };
        let list = price_call("claude-code", "haiku", &u, None).expect("claude-code is priced");
        assert!(list > 0.0);
        assert_eq!(price_call_reported("claude-code", "haiku", &u, None, Some(0.0013)), Some(0.0013));
        let none = |_: &str| -> Option<String> { None };
        assert_eq!(billed_to_in("claude-code", &none), "claude-plan");
        assert_eq!(billed_to_in("ollama", &none), "local");
        assert_eq!(billed_to_in("anthropic", &none), "api");
        // Claude Code bills these ahead of the plan: the plan does not pay.
        for k in ["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "CLAUDE_CODE_USE_BEDROCK", "CLAUDE_CODE_USE_VERTEX", "CLAUDE_CODE_USE_FOUNDRY", "ANTHROPIC_PROFILE"] {
            let env = move |q: &str| (q == k).then(|| "1".to_string());
            assert_eq!(billed_to_in("claude-code", &env), "api", "{k}");
        }
        // The plan's own token, and switched-off flags, leave it on the plan.
        let env = |q: &str| match q {
            "CLAUDE_CODE_OAUTH_TOKEN" => Some("t".to_string()),
            "CLAUDE_CODE_USE_BEDROCK" => Some("0".to_string()),
            "ANTHROPIC_API_KEY" => Some(" ".to_string()),
            _ => None,
        };
        assert_eq!(billed_to_in("claude-code", &env), "claude-plan");
        let mut l = Ledger::default();
        l.record("lead", "claude-code", "haiku@high", &u, None);
        assert!(l.unpriced.is_empty(), "{:?}", l.unpriced);
        assert_eq!(l.billed_to(), billed_to("claude-code"));
        if billed_to("claude-code") == "claude-plan" {
            assert!(l.report(None).contains("billed to your Claude plan"));
        }
        assert_eq!(usd_label(0.00102, "claude-plan"), "$0.0010 list-price equivalent, billed to your Claude plan");
        assert_eq!(thousands(124_758), "124,758");
    }

    #[test]
    fn windows() {
        assert_eq!(context_window("ollama", "qwen3.5:9b", Some(16384)), 16384);
        assert_eq!(context_window("anthropic", "claude-opus-5", None), 200_000);
        assert_eq!(context_window("openrouter", "google/gemini-2.5-pro", None), 1_000_000);
    }
}
