//! Reproducible API discovery. Every fact recorded here comes from a response
//! whose hash is kept in the entry's provenance.

use super::{update, upsert, Entry, Kind, Merged, Origin, Provenance};
use anyhow::{anyhow, bail, Context, Result};
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

/// The queries `throng scout discover` runs without `--queries`.
pub const DEFAULT_QUERIES: &str = include_str!("queries.toml");

pub const USER_AGENT: &str = "throng-scout (https://github.com/Mattbusel/throng)";

#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    Github,
    Crates,
    Huggingface,
    Pypi,
}

fn default_limit() -> usize {
    10
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Query {
    pub source: Source,
    /// Search text; for pypi, the package name.
    pub query: String,
    pub domain: String,
    #[serde(default = "default_limit")]
    pub limit: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct QueryFile {
    query: Vec<Query>,
}

/// Parse a queries file (`[[query]]` tables).
pub fn parse_queries(text: &str) -> Result<Vec<Query>> {
    Ok(toml::from_str::<QueryFile>(text).context("queries file")?.query)
}

#[derive(Clone, Debug, Default)]
pub struct Response {
    pub status: u16,
    /// Names in lower case.
    pub headers: BTreeMap<String, String>,
    pub body: Vec<u8>,
}

#[async_trait]
pub trait Fetcher: Send + Sync {
    async fn get(&self, url: &str, headers: &[(String, String)]) -> Result<Response>;
    async fn sleep(&self, d: Duration) {
        tokio::time::sleep(d).await
    }
    /// Unix seconds.
    fn now(&self) -> u64 {
        crate::decide::now_ms() / 1000
    }
}

pub struct HttpFetcher(reqwest::Client);

impl HttpFetcher {
    pub fn new() -> Result<HttpFetcher> {
        Ok(HttpFetcher(reqwest::Client::builder().user_agent(USER_AGENT).connect_timeout(Duration::from_secs(10)).timeout(Duration::from_secs(60)).build()?))
    }
}

#[async_trait]
impl Fetcher for HttpFetcher {
    async fn get(&self, url: &str, headers: &[(String, String)]) -> Result<Response> {
        let mut req = self.0.get(url);
        for (k, v) in headers {
            req = req.header(k.as_str(), v.as_str());
        }
        let res = req.send().await?;
        let status = res.status().as_u16();
        let headers = res.headers().iter().filter_map(|(k, v)| Some((k.as_str().to_ascii_lowercase(), v.to_str().ok()?.to_string()))).collect();
        Ok(Response { status, headers, body: res.bytes().await?.to_vec() })
    }
}

/// How long to wait before asking again, if this is a rate limit.
fn backoff(r: &Response, now: u64) -> Option<Duration> {
    if r.status != 403 && r.status != 429 {
        return None;
    }
    let num = |h: &str| r.headers.get(h).and_then(|v| v.trim().parse::<u64>().ok());
    let secs = if let Some(s) = num("retry-after") {
        s
    } else if let Some(reset) = num("x-ratelimit-reset").filter(|_| r.status == 429 || num("x-ratelimit-remaining") == Some(0)) {
        reset.saturating_sub(now) + 1
    } else if r.status == 429 {
        60
    } else {
        return None;
    };
    Some(Duration::from_secs(secs.clamp(1, 3600)))
}

struct Fetched {
    json: Value,
    provenance: Provenance,
}

async fn fetch(f: &dyn Fetcher, q: &Query, url: &str, token: Option<&str>) -> Result<Fetched> {
    let mut headers = vec![("User-Agent".to_string(), USER_AGENT.to_string()), ("Accept".to_string(), "application/json".to_string())];
    if let Some(t) = token.filter(|_| url.starts_with("https://api.github.com/")) {
        headers.push(("Authorization".into(), format!("Bearer {t}")));
    }
    let mut attempt = 0;
    loop {
        // crates.io asks for at most one request a second.
        if url.starts_with("https://crates.io/") {
            f.sleep(Duration::from_secs(1)).await;
        }
        let r = f.get(url, &headers).await.with_context(|| format!("GET {url}"))?;
        if let Some(wait) = backoff(&r, f.now()).filter(|_| attempt < 3) {
            f.sleep(wait).await;
            attempt += 1;
            continue;
        }
        if r.status != 200 {
            bail!("GET {url}: HTTP {}", r.status);
        }
        let json = serde_json::from_slice(&r.body).with_context(|| format!("GET {url}: not JSON"))?;
        let provenance = Provenance { query: q.query.clone(), url: url.into(), fetched_at: f.now(), response_blake3: blake3::hash(&r.body).to_hex().to_string() };
        return Ok(Fetched { json, provenance });
    }
}

fn encode(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

fn text(v: &Value) -> Option<String> {
    v.as_str().map(str::trim).filter(|s| !s.is_empty()).map(|s| s.chars().take(600).collect())
}

fn slug(prefix: &str, name: &str) -> String {
    let body: String = name.chars().map(|c| if c.is_ascii_alphanumeric() || "-_.".contains(c) { c.to_ascii_lowercase() } else { '-' }).collect();
    let mut s = format!("{prefix}-{body}");
    s.truncate(90);
    s
}

fn entry(q: &Query, prefix: &str, name: &str, url: &str, kind: Kind, source: &str, p: &Provenance) -> Entry {
    let mut e = Entry::new(&slug(prefix, name), name, url, kind, Origin::Api);
    e.domain = Some(q.domain.clone());
    e.facts_sources = vec![source.into()];
    e.provenance = vec![p.clone()];
    e
}

fn github(q: &Query, r: &Fetched) -> Result<Vec<Entry>> {
    let items = r.json["items"].as_array().ok_or_else(|| anyhow!("github: no items"))?;
    Ok(items
        .iter()
        .take(q.limit)
        .filter_map(|i| {
            let (name, url) = (i["full_name"].as_str()?, i["html_url"].as_str()?);
            let language = text(&i["language"]);
            let kind = if language.as_deref() == Some("Lean") { Kind::LeanLib } else { Kind::Other };
            let mut e = entry(q, "gh", name, url, kind, "github", &r.provenance);
            e.license = text(&i["license"]["spdx_id"]);
            e.license_source = e.license.as_ref().map(|_| "github license.spdx_id".into());
            e.language = language;
            e.stars = i["stargazers_count"].as_u64();
            e.last_activity = text(&i["pushed_at"]);
            e.capability = text(&i["description"]);
            Some(e)
        })
        .collect())
}

fn huggingface(q: &Query, r: &Fetched) -> Result<Vec<Entry>> {
    let items = r.json.as_array().ok_or_else(|| anyhow!("huggingface: not a list"))?;
    Ok(items
        .iter()
        .take(q.limit)
        .filter_map(|i| {
            let name = i["id"].as_str().or_else(|| i["modelId"].as_str())?;
            let mut e = entry(q, "hf", name, &format!("https://huggingface.co/{name}"), Kind::Model, "huggingface", &r.provenance);
            let tags = i["tags"].as_array().map(Vec::as_slice).unwrap_or_default();
            e.license = tags.iter().filter_map(Value::as_str).find_map(|t| t.strip_prefix("license:")).map(String::from);
            e.license_source = e.license.as_ref().map(|_| "huggingface license tag".into());
            e.language = text(&i["library_name"]);
            e.downloads = i["downloads"].as_u64();
            e.stars = i["likes"].as_u64();
            e.last_activity = text(&i["lastModified"]);
            e.capability = text(&i["pipeline_tag"]);
            Some(e)
        })
        .collect())
}

/// Only classifiers that name one license; "BSD License" alone does not say which.
fn classifier_spdx(c: &str) -> Option<&'static str> {
    Some(match c.strip_prefix("License :: ")?.trim_start_matches("OSI Approved :: ") {
        "MIT License" => "MIT",
        "Apache Software License" => "Apache-2.0",
        "ISC License (ISCL)" => "ISC",
        "Mozilla Public License 2.0 (MPL 2.0)" => "MPL-2.0",
        "GNU General Public License v2 (GPLv2)" => "GPL-2.0-only",
        "GNU General Public License v3 (GPLv3)" => "GPL-3.0-only",
        "GNU General Public License v3 or later (GPLv3+)" => "GPL-3.0-or-later",
        "GNU Lesser General Public License v3 (LGPLv3)" => "LGPL-3.0-only",
        "GNU Affero General Public License v3" => "AGPL-3.0-only",
        _ => return None,
    })
}

fn pypi(q: &Query, r: &Fetched) -> Result<Vec<Entry>> {
    let info = &r.json["info"];
    let name = info["name"].as_str().ok_or_else(|| anyhow!("pypi: no info.name"))?;
    let mut e = entry(q, "pypi", name, &format!("https://pypi.org/project/{name}/"), Kind::PythonPkg, "pypi", &r.provenance);
    e.package = Some(name.into());
    e.version = text(&info["version"]);
    // The SPDX expression, else a short license field, else a classifier.
    let short = info["license"].as_str().map(str::trim).filter(|s| !s.is_empty() && s.len() <= 60 && !s.contains('\n'));
    let classifier = info["classifiers"].as_array().and_then(|c| c.iter().filter_map(Value::as_str).find_map(classifier_spdx));
    let license = [
        (info["license_expression"].as_str().filter(|s| !s.is_empty()), "pypi info.license_expression"),
        (short.filter(|s| super::license::classify(s).process_ok()), "pypi info.license"),
        (classifier, "pypi classifier"),
        (short, "pypi info.license"),
    ]
    .into_iter()
    .find_map(|(v, s)| Some((v?.to_string(), s.to_string())));
    (e.license, e.license_source) = license.map_or((None, None), |(l, s)| (Some(l), Some(s)));
    e.language = Some("Python".into());
    e.last_activity = r.json["urls"].as_array().and_then(|u| u.iter().filter_map(|u| u["upload_time_iso_8601"].as_str()).max()).map(String::from);
    e.capability = text(&info["summary"]);
    Ok(vec![e])
}

/// The crates.io search has no license field, so each hit's version is read too.
async fn crates(f: &dyn Fetcher, q: &Query, r: &Fetched, errors: &mut Vec<String>) -> Result<Vec<Entry>> {
    let items = r.json["crates"].as_array().ok_or_else(|| anyhow!("crates: no crates"))?;
    let mut out = Vec::new();
    for i in items.iter().take(q.limit) {
        let Some(name) = i["name"].as_str().filter(|n| n.chars().all(|c| c.is_ascii_alphanumeric() || "-_".contains(c))) else { continue };
        let version = text(&i["max_stable_version"]).or_else(|| text(&i["max_version"]));
        let mut e = entry(q, "crate", name, &format!("https://crates.io/crates/{name}"), Kind::RustCrate, "crates.io", &r.provenance);
        e.package = Some(name.into());
        e.language = Some("Rust".into());
        e.downloads = i["downloads"].as_u64();
        e.last_activity = text(&i["updated_at"]);
        e.capability = text(&i["description"]);
        if let Some(v) = &version {
            match fetch(f, q, &format!("https://crates.io/api/v1/crates/{name}/{}", encode(v)), None).await {
                Ok(d) => {
                    e.license = text(&d.json["version"]["license"]);
                    e.license_source = e.license.as_ref().map(|_| "crates.io version.license".into());
                    e.provenance.push(d.provenance);
                }
                Err(err) => errors.push(format!("{name}: license not read: {err:#}")),
            }
        }
        e.version = version;
        out.push(e);
    }
    Ok(out)
}

async fn one(f: &dyn Fetcher, q: &Query, token: Option<&str>, errors: &mut Vec<String>) -> Result<Vec<Entry>> {
    let n = q.limit.clamp(1, 100);
    let s = encode(&q.query);
    let url = match q.source {
        Source::Github => format!("https://api.github.com/search/repositories?q={s}&per_page={n}"),
        Source::Crates => format!("https://crates.io/api/v1/crates?q={s}&sort=downloads&per_page={n}"),
        Source::Huggingface => format!("https://huggingface.co/api/models?search={s}&sort=downloads&limit={n}"),
        Source::Pypi => format!("https://pypi.org/pypi/{s}/json"),
    };
    let r = fetch(f, q, &url, token).await?;
    match q.source {
        Source::Github => github(q, &r),
        Source::Crates => crates(f, q, &r, errors).await,
        Source::Huggingface => huggingface(q, &r),
        Source::Pypi => pypi(q, &r),
    }
}

#[derive(Debug, Default)]
pub struct Report {
    pub counts: Merged,
    /// Queries (or detail reads) that failed; the rest were kept.
    pub errors: Vec<String>,
}

/// Run every query, merging into the catalog after each one.
pub async fn discover(root: &Path, fetcher: &dyn Fetcher, queries: &[Query], github_token: Option<&str>) -> Result<Report> {
    let mut report = Report::default();
    for q in queries {
        let found = match one(fetcher, q, github_token, &mut report.errors).await {
            Ok(v) => v,
            Err(e) => {
                report.errors.push(format!("{:?} '{}': {e:#}", q.source, q.query));
                continue;
            }
        };
        update(root, |entries| {
            for e in found {
                if upsert(entries, e)? {
                    report.counts.added += 1;
                } else {
                    report.counts.merged += 1;
                }
            }
            Ok(())
        })?;
    }
    Ok(report)
}
