//! Model pricing backed by the `llm-prices` crate (USD per million tokens),
//! with a short, dated fallback list ([`FALLBACK`]) for models the bundled
//! table does not list yet.

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ModelPrice {
    pub input: f64,
    pub output: f64,
    pub cache_read: Option<f64>,
    pub cache_write: Option<f64>,
}

fn provider_id(kind: &str) -> Option<&'static str> {
    Some(match kind.trim().to_ascii_lowercase().as_str() {
        "anthropic" | "claude" => "anthropic",
        "openai" => "openai",
        "gemini" | "google" => "google",
        "deepseek" => "deepseek",
        "groq" => "groq",
        "together" | "togetherai" => "together",
        "fireworks" => "fireworks",
        "mistral" => "mistral",
        "xai" | "grok" => "xai",
        "openrouter" => "openrouter",
        _ => return None,
    })
}

fn convert(p: &llm_prices::Price) -> Option<ModelPrice> {
    convert_ttl(p, "5m")
}

/// A price row with cache writes at the rate for `ttl` ("5m", "1h"), or the
/// first cache-write rate listed when that lifetime is not.
fn convert_ttl(p: &llm_prices::Price, ttl: &str) -> Option<ModelPrice> {
    Some(ModelPrice { input: p.input?, output: p.output?, cache_read: p.cache_read, cache_write: p.cache_write(ttl).or_else(|| p.cache_write.first().map(|(_, v)| *v)) })
}

/// A price the bundled `llm-prices` table does not have yet: (provider id,
/// model id, price, the day it was checked and where).
pub struct Fallback {
    pub provider: &'static str,
    pub model: &'static str,
    pub price: ModelPrice,
    pub checked: &'static str,
    pub source: &'static str,
}

/// Prices used only when the bundled table has no row for the model. A
/// table row always wins, so a newer llm-prices replaces these on its own.
/// The llm-prices crate's live data (its `pro` feature) needs a paid key and
/// network access, so throng does not use it to price calls.
///
/// `gpt-6.3-astra`: Codex's default model (as of Codex CLI 0.179), missing
/// from llm-prices 1.8.1 and 1.10.0. Cache writes at the 30-minute rate, the
/// shortest lifetime the row lists (it also lists $20 for 12 hours).
pub const FALLBACK: &[Fallback] = &[Fallback {
    provider: "openai",
    model: "gpt-6.3-astra",
    price: ModelPrice { input: 8.0, output: 40.0, cache_read: Some(0.40), cache_write: Some(10.0) },
    checked: "2026-12-15",
    source: "llm-prices live feed, openai/gpt-6.3-astra",
}];

fn fallback(provider_kind: &str, model: &str) -> Option<ModelPrice> {
    let id = provider_id(provider_kind);
    FALLBACK.iter().find(|f| f.model == model && id.is_none_or(|id| id == f.provider)).map(|f| f.price)
}

/// Price for a model on a provider kind; tries the provider-specific row, then a plain lookup.
pub fn price_for(provider_kind: &str, model: &str) -> Option<ModelPrice> {
    price_for_ttl(provider_kind, model, "5m")
}

/// [`price_for`] with cache writes priced for a cache lifetime ("5m", "1h").
/// Claude Code's own cost reports reconcile with 1-hour cache writes.
pub fn price_for_ttl(provider_kind: &str, model: &str, ttl: &str) -> Option<ModelPrice> {
    let convert = |p: &llm_prices::Price| convert_ttl(p, ttl);
    let model = model.trim().trim_start_matches("models/");
    if let Some(id) = provider_id(provider_kind) {
        let mut ids = vec![id];
        if id == "google" {
            ids.push("gemini");
        }
        for id in ids {
            if let Some(m) = llm_prices::lookup_provider(id, model).and_then(convert) {
                return Some(m);
            }
        }
    }
    llm_prices::lookup(model).and_then(convert).or_else(|| fallback(provider_kind, model))
}

/// Batch API price (half price where the price table lists it). `None` when the
/// model has no batch price listed.
pub fn batch_price_for(provider_kind: &str, model: &str) -> Option<ModelPrice> {
    let model = model.trim().trim_start_matches("models/");
    let row = provider_id(provider_kind).and_then(|id| llm_prices::lookup_provider(id, model)).or_else(|| llm_prices::lookup(model))?;
    let base = convert(row)?;
    Some(ModelPrice { input: row.batch_input?, output: row.batch_output?, cache_read: base.cache_read.map(|c| c / 2.0), cache_write: base.cache_write.map(|c| c / 2.0) })
}

/// Cost in USD. `input_tokens` excludes cached tokens; cache tokens are billed at their own rates
/// (falling back to the input rate when a cache rate is unlisted).
pub fn cost_usd(price: &ModelPrice, input_tokens: u64, output_tokens: u64, cache_read_tokens: u64, cache_write_tokens: u64) -> f64 {
    let m = 1_000_000.0;
    input_tokens as f64 * price.input / m
        + output_tokens as f64 * price.output / m
        + cache_read_tokens as f64 * price.cache_read.unwrap_or(price.input) / m
        + cache_write_tokens as f64 * price.cache_write.unwrap_or(price.input) / m
}

/// Price pair for the `Provider::price` trait method.
pub fn io_price(provider_kind: &str, model: &str) -> Option<(f64, f64)> {
    price_for(provider_kind, model).map(|p| (p.input, p.output))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_models_nonzero() {
        for (k, m) in [("anthropic", "claude-sonnet-4-6"), ("openai", "gpt-4o"), ("gemini", "gemini-2.5-pro")] {
            let p = price_for(k, m).unwrap_or_else(|| panic!("{k} {m}"));
            assert!(p.input > 0.0 && p.output > 0.0);
        }
    }

    #[test]
    fn prefixes_resolve() {
        assert!(price_for("openrouter", "anthropic/claude-sonnet-4-6").is_some() || price_for("anthropic", "anthropic/claude-sonnet-4-6").is_some());
        assert!(price_for("unknown-kind", "claude-sonnet-4-6").is_some());
    }

    /// The fallback list fills only gaps in the bundled table, each entry is
    /// dated, and it never prices a model on another provider.
    #[test]
    fn fallback_prices_fill_gaps_only() {
        for f in FALLBACK {
            assert!(f.checked.len() == 10 && f.checked.starts_with("20"), "{}: undated", f.model);
            assert!(!f.source.is_empty());
            assert!(llm_prices::lookup_provider(f.provider, f.model).is_none(), "{} is in the bundled table now: remove its fallback", f.model);
            assert_eq!(price_for(f.provider, f.model), Some(f.price));
        }
        let astra = price_for("openai", "gpt-6.3-astra").unwrap();
        assert_eq!((astra.input, astra.output, astra.cache_read), (8.0, 40.0, Some(0.40)));
        assert!(price_for("anthropic", "gpt-6.3-astra").is_none(), "an OpenAI price is not used for another provider");
    }

    #[test]
    fn unknown_is_none() {
        assert!(price_for("anthropic", "definitely-not-a-model").is_none());
        assert!(price_for("zzz", "nope").is_none());
    }

    #[test]
    fn cost_math() {
        let p = ModelPrice { input: 3.0, output: 15.0, cache_read: Some(0.3), cache_write: Some(3.75) };
        let c = cost_usd(&p, 1_000_000, 1_000_000, 1_000_000, 1_000_000);
        assert!((c - 22.05).abs() < 1e-9);
        let q = ModelPrice { cache_read: None, cache_write: None, ..p };
        assert!((cost_usd(&q, 0, 0, 1_000_000, 1_000_000) - 6.0).abs() < 1e-9);
    }

    #[test]
    fn user_override_wins() {
        use crate::llm::{openai::OpenAi, Provider};
        let o = OpenAi::new(None, Some("k".into()), Some((1.0, 2.0))).unwrap();
        assert_eq!(o.price("gpt-4o"), Some((1.0, 2.0)));
    }
}
