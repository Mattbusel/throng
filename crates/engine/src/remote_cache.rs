//! Optional shared (remote) level behind the local content-addressed cache.
//!
//! The local [`crate::cache::Cache`] stays the first level. On a local miss
//! the engine asks the remote; after a unit runs locally its result is
//! uploaded. A team can therefore share verification results across machines,
//! like a Bazel remote cache.
//!
//! # Protocol
//!
//! * `GET {base}/v1/results/{key}` returns the `UnitResult` JSON (200) or 404.
//! * `PUT {base}/v1/results/{key}` stores the `UnitResult` JSON body (2xx).
//! * Every request carries `Authorization: Bearer {token}` when a token is set.
//!   A server answers 401 for a missing or wrong token (never a hit).
//! * `{key}` is the engine's blake3 content hash (64 hex chars) of everything
//!   the result depends on, so a result only matches identical inputs.
//!
//! Only deterministic results are uploaded: a pass, or a failure caused by the
//! code (non-negative exit code). Environment failures, timeouts and spawn
//! failures are never uploaded, and a downloaded result whose `key` differs
//! from the requested one, or that is not of that kind, is ignored.
//!
//! # Configuration
//!
//! Environment: `THRONG_REMOTE_CACHE_URL`, `THRONG_REMOTE_CACHE_TOKEN`.
//! Or `[cache]` in `.throng/config.toml` / the user config:
//! `remote_url = "https://cache.example.com"` and `remote_token_env = "VAR"`
//! (the name of the variable holding the token). Environment beats the repo
//! file, which beats the user file.
//!
//! # Failure handling
//!
//! Network errors never fail a check: the first one is logged (once), the
//! remote is then skipped for a short cool-down, and the local level carries on.

use crate::cache::UnitResult;
use crate::tree::{hex, Hash};
use parking_lot::Mutex;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

pub const ENV_URL: &str = "THRONG_REMOTE_CACHE_URL";
pub const ENV_TOKEN: &str = "THRONG_REMOTE_CACHE_TOKEN";
const COOLDOWN: Duration = Duration::from_secs(30);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteConfig {
    pub url: String,
    pub token: Option<String>,
}

fn nonempty_env(k: &str) -> Option<String> {
    std::env::var(k).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

pub(crate) fn user_config_path() -> PathBuf {
    if let Some(p) = std::env::var_os("THRONG_CONFIG") {
        return PathBuf::from(p);
    }
    #[cfg(windows)]
    {
        if let Some(a) = std::env::var_os("APPDATA") {
            return PathBuf::from(a).join("throng").join("config.toml");
        }
    }
    let base = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config"))).unwrap_or_else(|| PathBuf::from("."));
    base.join("throng").join("config.toml")
}

/// `[cache] remote_url` and `remote_token_env` from one config file.
fn read_section(p: &Path) -> (Option<String>, Option<String>) {
    let Ok(txt) = std::fs::read_to_string(p) else { return (None, None) };
    let Ok(v) = txt.parse::<toml::Value>() else { return (None, None) };
    let get = |k: &str| v.get("cache").and_then(|c| c.get(k)).and_then(|x| x.as_str()).map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    (get("remote_url"), get("remote_token_env"))
}

impl RemoteConfig {
    /// Resolve from the environment, then the repo's `.throng/config.toml`,
    /// then the user config. `None` when no URL is configured.
    pub fn resolve(repo: Option<&Path>) -> Option<RemoteConfig> {
        let files: Vec<(Option<String>, Option<String>)> =
            repo.map(|r| read_section(&r.join(".throng").join("config.toml"))).into_iter().chain(std::iter::once(read_section(&user_config_path()))).collect();
        let url = nonempty_env(ENV_URL).or_else(|| files.iter().find_map(|f| f.0.clone()))?;
        let token = nonempty_env(ENV_TOKEN).or_else(|| files.iter().find_map(|f| f.1.as_deref().and_then(nonempty_env)));
        Some(RemoteConfig { url, token })
    }
}

/// True for results worth sharing: deterministic passes and code failures.
pub fn shareable(r: &UnitResult) -> bool {
    r.exit_code >= 0 && !r.output.contains("[throng: timed out]") && !r.output.starts_with("engine:")
}

pub struct RemoteCache {
    base: String,
    token: Option<String>,
    client: reqwest::Client,
    warned: AtomicBool,
    down_until: Mutex<Option<Instant>>,
}

impl RemoteCache {
    pub fn new(cfg: &RemoteConfig) -> Option<RemoteCache> {
        let client = reqwest::Client::builder().connect_timeout(Duration::from_secs(3)).timeout(Duration::from_secs(30)).build().ok()?;
        Some(RemoteCache { base: cfg.url.trim_end_matches('/').to_string(), token: cfg.token.clone(), client, warned: AtomicBool::new(false), down_until: Mutex::new(None) })
    }

    fn url(&self, k: &Hash) -> String {
        format!("{}/v1/results/{}", self.base, hex(k))
    }

    fn auth(&self, rb: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match &self.token {
            Some(t) => rb.bearer_auth(t),
            None => rb,
        }
    }

    fn is_down(&self) -> bool {
        let mut d = self.down_until.lock();
        match *d {
            Some(t) if Instant::now() < t => true,
            Some(_) => {
                *d = None;
                false
            }
            None => false,
        }
    }

    fn fail(&self, what: &str) {
        if !self.warned.swap(true, Ordering::Relaxed) {
            tracing::warn!("remote cache {}: {what}; continuing with the local cache only", self.base);
        }
        *self.down_until.lock() = Some(Instant::now() + COOLDOWN);
    }

    /// Fetch a result. Any failure (network, auth, bad body) is a miss.
    pub async fn get(&self, k: &Hash) -> Option<UnitResult> {
        if self.is_down() {
            return None;
        }
        let resp = match self.auth(self.client.get(self.url(k))).send().await {
            Ok(r) => r,
            Err(e) => {
                self.fail(&e.to_string());
                return None;
            }
        };
        let st = resp.status();
        if st == reqwest::StatusCode::NOT_FOUND {
            return None;
        }
        if !st.is_success() {
            self.fail(&format!("GET answered {st}"));
            return None;
        }
        let r: UnitResult = match resp.bytes().await.map_err(|e| e.to_string()).and_then(|b| serde_json::from_slice(&b).map_err(|e| e.to_string())) {
            Ok(r) => r,
            Err(e) => {
                self.fail(&format!("bad result body: {e}"));
                return None;
            }
        };
        (r.key == hex(k) && shareable(&r)).then_some(r)
    }

    /// Upload a result (best effort). Unshareable results are not sent.
    pub async fn put(&self, k: &Hash, r: &UnitResult) {
        if !shareable(r) || self.is_down() {
            return;
        }
        match self.auth(self.client.put(self.url(k))).header("content-type", "application/json").body(serde_json::to_vec(r).unwrap_or_default()).send().await {
            Ok(resp) if resp.status().is_success() => {}
            Ok(resp) => self.fail(&format!("PUT answered {}", resp.status())),
            Err(e) => self.fail(&e.to_string()),
        }
    }
}

impl RemoteCache {
    pub fn matches(&self, c: &RemoteConfig) -> bool {
        self.base == c.url.trim_end_matches('/') && self.token == c.token
    }
}
