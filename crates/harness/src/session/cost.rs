//! Cost accounting for a session: every model call priced with llm-prices
//! (through `llm::pricing`), totals per session, per agent and per model.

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
    let (i, o, cr, cw) = usage_parts(u);
    if let Some((pi, po)) = override_io {
        return Some((i + cr + cw) as f64 * pi / 1e6 + o as f64 * po / 1e6);
    }
    if is_free(kind) {
        return Some(0.0);
    }
    let p = crate::llm::pricing::price_for(kind, model)?;
    Some(crate::llm::pricing::cost_usd(&p, i, o, cr, cw))
}

/// Local endpoints cost nothing per token.
pub fn is_free(kind: &str) -> bool {
    matches!(kind, "ollama" | "lmstudio" | "vllm") || kind.starts_with("mock")
}

impl Ledger {
    pub fn record(&mut self, agent: &str, kind: &str, model: &str, u: &Usage, override_io: Option<(f64, f64)>) -> f64 {
        let (i, o, cr, cw) = usage_parts(u);
        let usd = match price_call(kind, model, u, override_io) {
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

    pub fn report(&self, budget: Option<f64>) -> String {
        let mut s = format!(
            "session  ${:.4}  {} calls  {} in / {} out / {} cache read / {} cache write tokens",
            self.total.usd, self.total.calls, self.total.input_tokens, self.total.output_tokens, self.total.cache_read_tokens, self.total.cache_write_tokens
        );
        if let Some(b) = budget {
            s.push_str(&format!("\nbudget   ${:.2} ({:.0}% used)", b, if b > 0.0 { self.total.usd / b * 100.0 } else { 0.0 }));
        }
        for (m, t) in &self.by_model {
            s.push_str(&format!("\nmodel    {m:<40} ${:.4}  {} calls  {} tokens", t.usd, t.calls, t.tokens()));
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
    // A self-hosted model behind an API-compatible server (a router worker's
    // llama.cpp slot): its real window, so the session compacts in time.
    if let Some(n) = std::env::var("THRONG_MODEL_CONTEXT").ok().and_then(|v| v.trim().parse::<u64>().ok()).filter(|n| *n > 0) {
        return n;
    }
    if kind == "ollama" || kind == "lmstudio" || kind == "vllm" {
        return num_ctx.unwrap_or(8192) as u64;
    }
    let m = model.to_ascii_lowercase();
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
    fn windows() {
        assert_eq!(context_window("ollama", "qwen3.5:9b", Some(16384)), 16384);
        assert_eq!(context_window("anthropic", "claude-opus-5", None), 200_000);
        assert_eq!(context_window("openrouter", "google/gemini-2.5-pro", None), 1_000_000);
    }
}
