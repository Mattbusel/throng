use throng_harness::llm::{build_provider, preset, presets, ProviderConfig};

fn cfg(kind: &str) -> ProviderConfig {
    ProviderConfig { kind: kind.into(), base_url: None, api_key: Some("k".into()), model: String::new(), concurrency: None, rpm: None, price_in: None, price_out: None }
}

#[test]
fn every_preset_resolves_without_network() {
    for p in presets() {
        let prov = build_provider(&cfg(p.name)).unwrap();
        assert_eq!(prov.kind(), p.name);
    }
}

#[test]
fn removed_preset_is_unknown() {
    assert!(preset("github-models").is_none());
    assert!(build_provider(&cfg("github-models")).is_err());
}

#[test]
fn new_presets_resolve() {
    let cases = [
        ("moonshot", "https://api.moonshot.ai/v1", "MOONSHOT_API_KEY", "kimi-k2-0905-preview"),
        ("zai", "https://api.z.ai/api/paas/v4", "ZAI_API_KEY", "glm-4.6"),
        ("qwen", "https://dashscope-intl.aliyuncs.com/compatible-mode/v1", "DASHSCOPE_API_KEY", "qwen3-coder-plus"),
    ];
    for (name, base, key, model) in cases {
        let p = preset(name).unwrap();
        assert_eq!(p.base_url, base);
        assert_eq!(p.key_env, Some(key));
        assert_eq!(p.default_model, model);
        assert_eq!(p.resolve_base(&cfg(name)), base);
        assert_eq!(build_provider(&cfg(name)).unwrap().kind(), name);
    }
}
