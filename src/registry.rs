//! Package registry lookups (npm, PyPI, crates.io) behind a [`Registry`]
//! trait so tests can use [`MockRegistry`] and never touch the network.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Ecosystem {
    Npm,
    PyPI,
    Crates,
}

impl Ecosystem {
    pub fn label(self) -> &'static str {
        match self {
            Ecosystem::Npm => "npm",
            Ecosystem::PyPI => "PyPI",
            Ecosystem::Crates => "crates.io",
        }
    }
}

/// Result of looking a package up.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PackageStatus {
    /// The package exists; `created_days` is its first publication date as
    /// days since the Unix epoch, when known.
    Exists { created_days: Option<i64> },
    /// The registry answered "not found".
    NotFound,
    /// Lookup failed (network error, rate limit, unexpected response).
    Unknown(String),
}

pub trait Registry: Send + Sync {
    fn lookup(&self, eco: Ecosystem, name: &str) -> PackageStatus;
}

/// Wraps a registry with a per-run cache.
pub struct CachedRegistry<R: Registry> {
    inner: R,
    cache: Mutex<HashMap<(Ecosystem, String), PackageStatus>>,
}

impl<R: Registry> CachedRegistry<R> {
    pub fn new(inner: R) -> Self {
        CachedRegistry {
            inner,
            cache: Mutex::new(HashMap::new()),
        }
    }
}

impl<R: Registry> Registry for CachedRegistry<R> {
    fn lookup(&self, eco: Ecosystem, name: &str) -> PackageStatus {
        let key = (eco, name.to_string());
        if let Some(v) = self.cache.lock().unwrap().get(&key) {
            return v.clone();
        }
        let v = self.inner.lookup(eco, name);
        self.cache.lock().unwrap().insert(key, v.clone());
        v
    }
}

/// In-memory registry for tests. Unknown packages are reported as
/// `NotFound`.
#[derive(Default)]
pub struct MockRegistry {
    pub packages: HashMap<(Ecosystem, String), Option<i64>>,
    pub calls: Mutex<Vec<(Ecosystem, String)>>,
}

impl MockRegistry {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn with(mut self, eco: Ecosystem, name: &str, created_days: Option<i64>) -> Self {
        self.packages.insert((eco, name.to_string()), created_days);
        self
    }
}

impl Registry for MockRegistry {
    fn lookup(&self, eco: Ecosystem, name: &str) -> PackageStatus {
        self.calls.lock().unwrap().push((eco, name.to_string()));
        match self.packages.get(&(eco, name.to_string())) {
            Some(c) => PackageStatus::Exists { created_days: *c },
            None => PackageStatus::NotFound,
        }
    }
}

/// Live HTTP registry client.
pub struct HttpRegistry {
    agent: ureq::Agent,
}

impl Default for HttpRegistry {
    fn default() -> Self {
        Self::new()
    }
}

/// Maximum response body we are willing to read (npm packuments of very
/// popular packages are large).
const MAX_BODY: u64 = 64 * 1024 * 1024;

impl HttpRegistry {
    pub fn new() -> Self {
        let tls = ureq::tls::TlsConfig::builder()
            .root_certs(ureq::tls::RootCerts::PlatformVerifier)
            .build();
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .user_agent(format!("agentguard/{}", crate::VERSION))
            .timeout_global(Some(Duration::from_secs(30)))
            .timeout_connect(Some(Duration::from_secs(10)))
            .http_status_as_error(false)
            .tls_config(tls)
            .build()
            .into();
        HttpRegistry { agent }
    }

    fn url(eco: Ecosystem, name: &str) -> String {
        match eco {
            Ecosystem::Npm => format!("https://registry.npmjs.org/{}", name.replace('/', "%2f")),
            Ecosystem::PyPI => format!("https://pypi.org/pypi/{name}/json"),
            Ecosystem::Crates => format!("https://crates.io/api/v1/crates/{name}"),
        }
    }

    fn fetch(&self, eco: Ecosystem, name: &str) -> PackageStatus {
        let url = Self::url(eco, name);
        let mut resp = match self
            .agent
            .get(&url)
            .header("Accept", "application/json")
            .call()
        {
            Ok(r) => r,
            Err(e) => return PackageStatus::Unknown(format!("{url}: {e}")),
        };
        let status = resp.status().as_u16();
        if status == 404 {
            return PackageStatus::NotFound;
        }
        if status != 200 {
            return PackageStatus::Unknown(format!("{url}: HTTP {status}"));
        }
        let body = match resp
            .body_mut()
            .with_config()
            .limit(MAX_BODY)
            .read_to_string()
        {
            Ok(b) => b,
            // Oversized documents belong to long-established packages.
            Err(_) => return PackageStatus::Exists { created_days: None },
        };
        let json: serde_json::Value = match serde_json::from_str(&body) {
            Ok(j) => j,
            Err(e) => return PackageStatus::Unknown(format!("{url}: bad JSON: {e}")),
        };
        PackageStatus::Exists {
            created_days: created_from_json(eco, &json),
        }
    }
}

impl Registry for HttpRegistry {
    fn lookup(&self, eco: Ecosystem, name: &str) -> PackageStatus {
        self.fetch(eco, name)
    }
}

/// Extract the first-publication date from a registry JSON document.
pub fn created_from_json(eco: Ecosystem, json: &serde_json::Value) -> Option<i64> {
    match eco {
        Ecosystem::Npm => json["time"]["created"].as_str().and_then(parse_date_days),
        Ecosystem::Crates => json["crate"]["created_at"]
            .as_str()
            .and_then(parse_date_days),
        Ecosystem::PyPI => json["releases"]
            .as_object()?
            .values()
            .filter_map(|files| files.as_array())
            .flatten()
            .filter_map(|f| {
                f["upload_time_iso_8601"]
                    .as_str()
                    .or_else(|| f["upload_time"].as_str())
                    .and_then(parse_date_days)
            })
            .min(),
    }
}

/// Parse the date part of an ISO-8601/RFC-3339 timestamp into days since
/// the Unix epoch.
pub fn parse_date_days(s: &str) -> Option<i64> {
    let d = s.get(0..10)?;
    let mut it = d.split('-');
    let y: i64 = it.next()?.parse().ok()?;
    let m: i64 = it.next()?.parse().ok()?;
    let day: i64 = it.next()?.parse().ok()?;
    if !(1..=12).contains(&m) || !(1..=31).contains(&day) {
        return None;
    }
    Some(days_from_civil(y, m, day))
}

/// Howard Hinnant's days-from-civil algorithm.
pub fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Today as days since the Unix epoch.
pub fn today_days() -> i64 {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    (secs / 86_400) as i64
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn dates() {
        assert_eq!(parse_date_days("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_date_days("2000-03-01"), Some(11_017));
        assert_eq!(parse_date_days("garbage"), None);
    }

    #[test]
    fn created_dates() {
        let npm = json!({"time": {"created": "2020-01-02T03:04:05.000Z"}});
        assert_eq!(
            created_from_json(Ecosystem::Npm, &npm),
            parse_date_days("2020-01-02")
        );
        let crates = json!({"crate": {"created_at": "2021-05-06T00:00:00+00:00"}});
        assert_eq!(
            created_from_json(Ecosystem::Crates, &crates),
            parse_date_days("2021-05-06")
        );
        let pypi = json!({"releases": {
            "1.0": [{"upload_time_iso_8601": "2022-02-02T00:00:00Z"}],
            "0.1": [{"upload_time": "2019-09-09T00:00:00"}],
            "0.0": []
        }});
        assert_eq!(
            created_from_json(Ecosystem::PyPI, &pypi),
            parse_date_days("2019-09-09")
        );
    }

    #[test]
    fn cache_dedupes() {
        let m = MockRegistry::new().with(Ecosystem::Npm, "left-pad", Some(1));
        let c = CachedRegistry::new(m);
        c.lookup(Ecosystem::Npm, "left-pad");
        c.lookup(Ecosystem::Npm, "left-pad");
        assert_eq!(c.inner.calls.lock().unwrap().len(), 1);
    }
}
