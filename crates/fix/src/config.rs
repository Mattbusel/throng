//! Service configuration. Read from a TOML file; every secret is named by
//! the environment variable or file that holds it, never stored inline.

use anyhow::{anyhow, Context, Result};
use serde::Deserialize;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Address the webhook server binds to.
    #[serde(default = "default_bind")]
    pub bind: String,
    /// Where clones, engine caches, run logs and the usage ledger live.
    #[serde(default = "default_data_dir")]
    pub data_dir: PathBuf,
    /// Log what would be pushed or commented instead of doing it. On by
    /// default so a fresh deployment cannot write to anyone's repository.
    #[serde(default = "yes")]
    pub dry_run: bool,
    pub github: GitHubConfig,
    #[serde(default)]
    pub fix: FixConfig,
    #[serde(default)]
    pub model: ModelConfig,
    #[serde(default)]
    pub billing: BillingConfig,
    /// Environment variable holding a bearer token for GET /usage. Unset:
    /// the endpoint answers 404.
    #[serde(default)]
    pub admin_token_env: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitHubConfig {
    pub app_id: u64,
    /// Path to the App's PEM private key (mounted secret).
    pub private_key_path: PathBuf,
    /// Environment variable holding the webhook secret.
    #[serde(default = "default_webhook_env")]
    pub webhook_secret_env: String,
    #[serde(default = "default_api")]
    pub api_url: String,
    /// Name and email on fix commits.
    #[serde(default = "default_bot_name")]
    pub commit_name: String,
    #[serde(default = "default_bot_email")]
    pub commit_email: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FixConfig {
    /// Parallel Throng attempts per failure.
    #[serde(default = "three")]
    pub attempts: usize,
    /// Agent steps per attempt.
    #[serde(default = "default_steps")]
    pub max_steps: usize,
    /// Wall-clock limit for the whole swarm, in seconds.
    #[serde(default = "default_swarm_secs")]
    pub time_limit_secs: u64,
    /// Limit for one full test-suite run, in seconds.
    #[serde(default = "default_test_secs")]
    pub test_timeout_secs: u64,
    /// Fix attempts per pull request before the service stops trying.
    #[serde(default = "three")]
    pub max_attempts_per_pr: u32,
    /// Jobs worked at the same time.
    #[serde(default = "one")]
    pub max_concurrent_jobs: usize,
    /// Fallback test command when the repo names none and none is detected.
    #[serde(default)]
    pub default_test_command: Option<String>,
    /// What attempts may do to existing tests: add-only, locked or allow.
    #[serde(default = "default_test_edits")]
    pub test_edits: String,
    /// Bytes of failing-job log kept for the prompt and diagnosis.
    #[serde(default = "default_log_bytes")]
    pub log_excerpt_bytes: usize,
}

impl Default for FixConfig {
    fn default() -> Self {
        toml::from_str("").expect("defaults")
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelConfig {
    /// Provider kind as throng-harness knows it: anthropic, openai, ollama.
    #[serde(default = "default_kind")]
    pub kind: String,
    #[serde(default = "default_model")]
    pub model: String,
    #[serde(default)]
    pub base_url: Option<String>,
    /// Environment variable holding the provider key. Unset: the provider's
    /// standard variable (e.g. ANTHROPIC_API_KEY) is used.
    #[serde(default)]
    pub api_key_env: Option<String>,
    #[serde(default)]
    pub concurrency: Option<usize>,
}

impl Default for ModelConfig {
    fn default() -> Self {
        toml::from_str("").expect("defaults")
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum BillingMode {
    /// Count fixes, report nothing.
    #[default]
    Off,
    /// Count fixes and log the meter event that would be sent.
    Log,
    /// Stripe meter events. A stub: the request is built, never sent.
    Stripe,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BillingConfig {
    #[serde(default)]
    pub mode: BillingMode,
    /// Environment variable holding the Stripe secret key.
    #[serde(default)]
    pub stripe_key_env: Option<String>,
    /// Stripe billing meter event name.
    #[serde(default)]
    pub meter_event_name: Option<String>,
    /// Installation id -> Stripe customer id.
    #[serde(default)]
    pub customers: std::collections::BTreeMap<String, String>,
}

fn default_bind() -> String {
    "127.0.0.1:8787".into()
}
fn default_data_dir() -> PathBuf {
    PathBuf::from("./throng-fix-data")
}
fn default_webhook_env() -> String {
    "THRONG_FIX_WEBHOOK_SECRET".into()
}
fn default_api() -> String {
    "https://api.github.com".into()
}
fn default_bot_name() -> String {
    "throng-fix[bot]".into()
}
fn default_bot_email() -> String {
    "throng-fix[bot]@users.noreply.github.com".into()
}
fn default_kind() -> String {
    "anthropic".into()
}
fn default_model() -> String {
    "claude-sonnet-5-5".into()
}
fn default_test_edits() -> String {
    "add-only".into()
}
fn yes() -> bool {
    true
}
fn one() -> usize {
    1
}
fn three<T: From<u8>>() -> T {
    T::from(3)
}
fn default_steps() -> usize {
    30
}
fn default_swarm_secs() -> u64 {
    20 * 60
}
fn default_test_secs() -> u64 {
    15 * 60
}
fn default_log_bytes() -> usize {
    12_000
}

impl Config {
    pub fn load(path: &Path) -> Result<Config> {
        let txt = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        Config::parse(&txt)
    }

    pub fn parse(txt: &str) -> Result<Config> {
        let c: Config = toml::from_str(txt)?;
        c.validate()?;
        Ok(c)
    }

    fn validate(&self) -> Result<()> {
        if self.fix.attempts == 0 || self.fix.attempts > 16 {
            return Err(anyhow!("fix.attempts must be 1..=16"));
        }
        if !["add-only", "locked", "allow"].contains(&self.fix.test_edits.as_str()) {
            return Err(anyhow!("fix.test_edits must be add-only, locked or allow"));
        }
        if self.billing.mode == BillingMode::Stripe && (self.billing.stripe_key_env.is_none() || self.billing.meter_event_name.is_none()) {
            return Err(anyhow!("billing.mode = \"stripe\" needs stripe_key_env and meter_event_name"));
        }
        Ok(())
    }

    /// The webhook secret, from its environment variable.
    pub fn webhook_secret(&self) -> Result<String> {
        env_secret(&self.github.webhook_secret_env)
    }

    pub fn admin_token(&self) -> Option<String> {
        self.admin_token_env.as_deref().and_then(|v| std::env::var(v).ok()).filter(|s| !s.is_empty())
    }

    pub fn provider(&self) -> throng_harness::llm::ProviderConfig {
        throng_harness::llm::ProviderConfig {
            kind: self.model.kind.clone(),
            base_url: self.model.base_url.clone(),
            api_key: self.model.api_key_env.as_deref().and_then(|v| std::env::var(v).ok()),
            model: self.model.model.clone(),
            concurrency: self.model.concurrency,
            rpm: None,
            price_in: None,
            price_out: None,
        }
    }
}

pub fn env_secret(var: &str) -> Result<String> {
    match std::env::var(var) {
        Ok(v) if !v.is_empty() => Ok(v),
        _ => Err(anyhow!("environment variable {var} is not set")),
    }
}

/// Per-repository settings from `.github/throng-fix.toml` in the PR head.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct RepoConfig {
    /// The command that runs the full test suite.
    #[serde(default)]
    pub test: Option<String>,
    /// Set false to turn the App off for this repository.
    #[serde(default = "yes")]
    pub enabled: bool,
    /// Path prefixes fixes may change; empty means anywhere.
    #[serde(default)]
    pub writable: Vec<String>,
}

impl RepoConfig {
    pub fn read(root: &Path) -> Result<RepoConfig> {
        let p = root.join(".github/throng-fix.toml");
        match std::fs::read_to_string(&p) {
            Ok(t) => toml::from_str(&t).with_context(|| format!("parsing {}", p.display())),
            Err(_) => Ok(RepoConfig { enabled: true, ..Default::default() }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIN: &str = "[github]\napp_id = 1\nprivate_key_path = \"/run/secrets/key.pem\"\n";

    #[test]
    fn defaults_are_safe() {
        let c = Config::parse(MIN).unwrap();
        assert!(c.dry_run, "dry run must default on");
        assert_eq!(c.fix.attempts, 3);
        assert_eq!(c.billing.mode, BillingMode::Off);
        assert_eq!(c.bind, "127.0.0.1:8787");
        assert!(c.admin_token_env.is_none());
    }

    #[test]
    fn stripe_mode_needs_names() {
        let t = format!("{MIN}[billing]\nmode = \"stripe\"\n");
        assert!(Config::parse(&t).is_err());
        let t = format!("{MIN}[billing]\nmode = \"stripe\"\nstripe_key_env = \"STRIPE_KEY\"\nmeter_event_name = \"throng_fix\"\n");
        assert!(Config::parse(&t).is_ok());
    }

    #[test]
    fn unknown_keys_are_rejected() {
        // Catches a key pasted inline where an env var name belongs.
        assert!(Config::parse(&format!("{MIN}webhook_secret = \"abc\"\n")).is_err());
    }

    #[test]
    fn repo_config_reads() {
        let d = tempfile::tempdir().unwrap();
        assert!(RepoConfig::read(d.path()).unwrap().enabled);
        std::fs::create_dir_all(d.path().join(".github")).unwrap();
        std::fs::write(d.path().join(".github/throng-fix.toml"), "test = \"make check\"\nenabled = false\n").unwrap();
        let r = RepoConfig::read(d.path()).unwrap();
        assert_eq!(r.test.as_deref(), Some("make check"));
        assert!(!r.enabled);
    }
}
