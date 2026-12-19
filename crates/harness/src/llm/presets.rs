//! Named presets for OpenAI-compatible providers.

use super::ProviderConfig;

#[derive(Debug)]
pub struct Preset {
    pub name: &'static str,
    pub base_url: &'static str,
    pub key_env: Option<&'static str>,
    pub default_model: &'static str,
    pub headers: &'static [(&'static str, &'static str)],
}

const OPENROUTER_HEADERS: &[(&str, &str)] = &[("HTTP-Referer", "https://github.com/Mattbusel/throng"), ("X-Title", "throng")];

/// Default model ids are current, listed rows of the llm-prices registry
/// (llm-prices 1.8.1, checked 2026-12-07; the same rows are in 1.10.0), so
/// every default is priced. cerebras, moonshot, zai and qwen (DashScope) have
/// no rows there; their ids stay as they were.
static PRESETS: &[Preset] = &[
    Preset { name: "openrouter", base_url: "https://openrouter.ai/api/v1", key_env: Some("OPENROUTER_API_KEY"), default_model: "anthropic/claude-sonnet-5.5", headers: OPENROUTER_HEADERS },
    Preset { name: "groq", base_url: "https://api.groq.com/openai/v1", key_env: Some("GROQ_API_KEY"), default_model: "openai/gpt-oss-120b", headers: &[] },
    Preset { name: "deepseek", base_url: "https://api.deepseek.com/v1", key_env: Some("DEEPSEEK_API_KEY"), default_model: "deepseek-flash", headers: &[] },
    Preset { name: "xai", base_url: "https://api.x.ai/v1", key_env: Some("XAI_API_KEY"), default_model: "grok-4.7", headers: &[] },
    Preset { name: "mistral", base_url: "https://api.mistral.ai/v1", key_env: Some("MISTRAL_API_KEY"), default_model: "mistral-large-4", headers: &[] },
    Preset { name: "together", base_url: "https://api.together.xyz/v1", key_env: Some("TOGETHER_API_KEY"), default_model: "Qwen/Qwen3.7-Max", headers: &[] },
    Preset { name: "fireworks", base_url: "https://api.fireworks.ai/inference/v1", key_env: Some("FIREWORKS_API_KEY"), default_model: "accounts/fireworks/models/qwen3p8-max", headers: &[] },
    Preset { name: "cerebras", base_url: "https://api.cerebras.ai/v1", key_env: Some("CEREBRAS_API_KEY"), default_model: "qwen-3-coder-480b", headers: &[] },
    Preset { name: "moonshot", base_url: "https://api.moonshot.ai/v1", key_env: Some("MOONSHOT_API_KEY"), default_model: "kimi-k2-0905-preview", headers: &[] },
    Preset { name: "zai", base_url: "https://api.z.ai/api/paas/v4", key_env: Some("ZAI_API_KEY"), default_model: "glm-4.6", headers: &[] },
    Preset { name: "qwen", base_url: "https://dashscope-intl.aliyuncs.com/compatible-mode/v1", key_env: Some("DASHSCOPE_API_KEY"), default_model: "qwen3-coder-plus", headers: &[] },
    Preset { name: "lmstudio", base_url: "http://localhost:1234/v1", key_env: None, default_model: "", headers: &[] },
    Preset { name: "vllm", base_url: "http://localhost:8000/v1", key_env: None, default_model: "", headers: &[] },
];

pub fn presets() -> &'static [Preset] {
    PRESETS
}

pub fn preset(name: &str) -> Option<&'static Preset> {
    PRESETS.iter().find(|p| p.name == name)
}

impl Preset {
    /// Key from the config (if non-empty), else the preset's env var via `env`.
    pub fn resolve_key(&self, cfg_key: Option<&str>, env: &dyn Fn(&str) -> Option<String>) -> Option<String> {
        cfg_key.filter(|k| !k.is_empty()).map(String::from).or_else(|| self.key_env.and_then(|e| env(e)).filter(|k| !k.is_empty()))
    }

    pub fn resolve_base(&self, cfg: &ProviderConfig) -> String {
        cfg.base_url.clone().filter(|b| !b.is_empty()).unwrap_or_else(|| self.base_url.to_string())
    }
}

/// Names of providers whose key env var is set according to `env`.
pub fn detect_with(env: &dyn Fn(&str) -> Option<String>) -> Vec<&'static str> {
    let set = |v: &str| env(v).map(|s| !s.is_empty()).unwrap_or(false);
    let mut out = Vec::new();
    for p in PRESETS {
        if let Some(k) = p.key_env {
            if set(k) {
                out.push(p.name);
            }
        }
    }
    if set("ANTHROPIC_API_KEY") {
        out.push("anthropic");
    }
    if set("OPENAI_API_KEY") {
        out.push("openai");
    }
    if set("GEMINI_API_KEY") || set("GOOGLE_API_KEY") {
        out.push("gemini");
    }
    out
}

pub fn detect_from_env() -> Vec<&'static str> {
    detect_with(&|k| std::env::var(k).ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::build_provider;

    fn cfg(kind: &str) -> ProviderConfig {
        ProviderConfig { kind: kind.into(), base_url: None, api_key: Some("k".into()), model: String::new(), concurrency: None, rpm: None, price_in: None, price_out: None }
    }

    #[test]
    fn every_preset_resolves() {
        assert_eq!(presets().len(), 13);
        for p in presets() {
            assert!(preset(p.name).is_some());
            let prov = build_provider(&cfg(p.name)).unwrap();
            assert_eq!(prov.kind(), p.name);
            assert_eq!(prov.id(), p.name);
        }
    }

    #[test]
    fn base_override_wins() {
        let p = preset("groq").unwrap();
        let mut c = cfg("groq");
        assert_eq!(p.resolve_base(&c), "https://api.groq.com/openai/v1");
        c.base_url = Some("http://x/v1".into());
        assert_eq!(p.resolve_base(&c), "http://x/v1");
    }

    #[test]
    fn key_falls_back_to_env() {
        let p = preset("groq").unwrap();
        let env = |k: &str| (k == "GROQ_API_KEY").then(|| "from-env".to_string());
        assert_eq!(p.resolve_key(None, &env).as_deref(), Some("from-env"));
        assert_eq!(p.resolve_key(Some(""), &env).as_deref(), Some("from-env"));
        assert_eq!(p.resolve_key(Some("cfg"), &env).as_deref(), Some("cfg"));
        assert_eq!(preset("vllm").unwrap().resolve_key(None, &env), None);
    }

    #[test]
    fn openrouter_headers() {
        let h = preset("openrouter").unwrap().headers;
        assert!(h.contains(&("HTTP-Referer", "https://github.com/Mattbusel/throng")));
        assert!(h.contains(&("X-Title", "throng")));
        assert!(preset("groq").unwrap().headers.is_empty());
    }

    #[test]
    fn unknown_kind_errors() {
        assert!(build_provider(&cfg("nope")).is_err());
    }

    #[test]
    fn detect_with_fake_env() {
        let env = |k: &str| match k {
            "GROQ_API_KEY" | "ANTHROPIC_API_KEY" => Some("x".to_string()),
            "XAI_API_KEY" => Some(String::new()),
            _ => None,
        };
        assert_eq!(detect_with(&env), vec!["groq", "anthropic"]);
    }
}
