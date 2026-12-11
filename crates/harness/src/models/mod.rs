//! The model registry: every model throng could route to, from public
//! sources, kept in `<home>/models.json`. Calibration (see [`calibrate`])
//! measures each model on a small verified suite and the router (see
//! [`router`]) picks by verified cost, so new models from any lab become
//! routable once they have proven themselves, with no config change.
//!
//! Nothing here sends telemetry: sync only GETs public catalogs (OpenRouter's
//! model list, the local Ollama tag list) and calibration only talks to the
//! providers the user already configured.

pub mod calibrate;
pub mod router;

pub use router::{OutcomeTable, Pick, Router};

use crate::llm::pricing;
use crate::session::config::ModelSpec;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub const OPENROUTER_MODELS_URL: &str = "https://openrouter.ai/api/v1/models";

/// Where throng keeps models.json and outcomes.jsonl: `THRONG_HOME`, else `~/.throng`.
pub fn home_dir() -> PathBuf {
    if let Some(p) = std::env::var_os("THRONG_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(p);
    }
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
    home.join(".throng")
}

/// One way to reach a model: a provider kind plus the model name that
/// provider knows it by, with the prices ($ per million tokens) it charges.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Route {
    pub provider: String,
    pub model: String,
    #[serde(default)]
    pub price_in: Option<f64>,
    #[serde(default)]
    pub price_out: Option<f64>,
    #[serde(default)]
    pub cache_read: Option<f64>,
    #[serde(default)]
    pub cache_write: Option<f64>,
}

impl Route {
    pub fn label(&self) -> String {
        format!("{}/{}", self.provider, self.model)
    }
    pub fn is_direct(&self) -> bool {
        self.provider != "openrouter"
    }
    pub fn is_local(&self) -> bool {
        matches!(self.provider.as_str(), "ollama" | "lmstudio" | "vllm") || self.provider.starts_with("mock")
    }
    pub fn is_free(&self) -> bool {
        self.price_in == Some(0.0) && self.price_out == Some(0.0)
    }
    pub fn model_price(&self) -> Option<pricing::ModelPrice> {
        Some(pricing::ModelPrice { input: self.price_in?, output: self.price_out?, cache_read: self.cache_read, cache_write: self.cache_write })
    }
    pub fn spec(&self) -> ModelSpec {
        ModelSpec::new(&self.provider, &self.model)
    }
    fn total_price(&self) -> f64 {
        match (self.price_in, self.price_out) {
            (Some(i), Some(o)) => i + o,
            _ => f64::MAX,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ModelEntry {
    pub id: String,
    pub routes: Vec<Route>,
    /// $ per million tokens on the cheapest priced route.
    #[serde(default)]
    pub price_in: Option<f64>,
    #[serde(default)]
    pub price_out: Option<f64>,
    #[serde(default)]
    pub cache_read: Option<f64>,
    #[serde(default)]
    pub cache_write: Option<f64>,
    #[serde(default)]
    pub context: Option<u64>,
    /// $0 to run: an OpenRouter `:free` variant or a local model.
    #[serde(default)]
    pub free: bool,
    /// Supports native tool calling, when a source said so.
    #[serde(default)]
    pub tools: Option<bool>,
    /// YYYY-MM-DD of the sync that first listed it.
    pub first_seen: String,
}

impl ModelEntry {
    fn reprice(&mut self) {
        let best =
            self.routes.iter().filter(|r| r.price_in.is_some() && r.price_out.is_some()).min_by(|a, b| a.total_price().partial_cmp(&b.total_price()).unwrap_or(std::cmp::Ordering::Equal)).cloned();
        if let Some(b) = best {
            self.price_in = b.price_in;
            self.price_out = b.price_out;
            self.cache_read = b.cache_read;
            self.cache_write = b.cache_write;
        }
        self.free = self.routes.iter().any(|r| r.is_free()) || self.id.ends_with(":free");
        if self.free && self.routes.iter().all(|r| r.price_in.is_none()) {
            self.price_in = Some(0.0);
            self.price_out = Some(0.0);
        }
    }
    pub fn has_route(&self, provider: &str, model: &str) -> bool {
        self.routes.iter().any(|r| r.provider == provider && r.model == model)
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Registry {
    /// Date of the last successful sync.
    #[serde(default)]
    pub synced: String,
    /// Ids first listed by the last sync (what `calibrate --new` runs).
    #[serde(default)]
    pub new_ids: Vec<String>,
    /// canonical key -> entry
    #[serde(default)]
    pub models: BTreeMap<String, ModelEntry>,
}

/// Canonical key that merges the same model across sources:
/// `anthropic/claude-sonnet-4.5` and `claude-sonnet-4-5` are one key. Local
/// models (`ollama/<tag>`) keep their own namespace; `:free` stays distinct.
pub fn canon(id: &str) -> String {
    let s = id.trim().to_ascii_lowercase();
    if s.starts_with("ollama/") {
        return s;
    }
    let s = s.strip_prefix("models/").unwrap_or(&s);
    let s = s.rsplit('/').next().unwrap_or(s);
    s.replace('.', "-")
}

impl Registry {
    pub fn path(home: &Path) -> PathBuf {
        home.join("models.json")
    }

    /// The saved registry, or an empty one.
    pub fn load(home: &Path) -> Registry {
        std::fs::read_to_string(Self::path(home)).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
    }

    pub fn exists(home: &Path) -> bool {
        Self::path(home).is_file()
    }

    pub fn save(&self, home: &Path) -> Result<()> {
        std::fs::create_dir_all(home).with_context(|| format!("create {}", home.display()))?;
        let tmp = home.join("models.json.tmp");
        std::fs::write(&tmp, serde_json::to_string_pretty(self)?)?;
        std::fs::rename(&tmp, Self::path(home))?;
        Ok(())
    }

    pub fn get(&self, id: &str) -> Option<&ModelEntry> {
        self.models.values().find(|m| m.id == id).or_else(|| self.models.get(&canon(id)))
    }

    /// The entry a `provider/model` label (as the knowledge ladder records it) belongs to.
    pub fn resolve_label(&self, label: &str) -> Option<&ModelEntry> {
        let (p, m) = label.split_once('/')?;
        self.models.values().find(|e| e.has_route(p, m)).or_else(|| self.models.get(&canon(m)))
    }

    pub fn entries(&self) -> impl Iterator<Item = &ModelEntry> {
        self.models.values()
    }

    /// Insert or update one route of a model. Returns true when the model is new.
    pub fn upsert(&mut self, display_id: &str, route: Route, context: Option<u64>, tools: Option<bool>, today: &str) -> bool {
        let key = canon(display_id);
        let mut fresh = false;
        let e = self.models.entry(key).or_insert_with(|| {
            fresh = true;
            ModelEntry {
                id: display_id.to_string(),
                routes: vec![],
                price_in: None,
                price_out: None,
                cache_read: None,
                cache_write: None,
                context: None,
                free: false,
                tools: None,
                first_seen: today.to_string(),
            }
        });
        match e.routes.iter_mut().find(|r| r.provider == route.provider && r.model == route.model) {
            Some(r) => *r = route,
            None => e.routes.push(route),
        }
        if context.is_some() {
            e.context = context;
        }
        if tools.is_some() {
            e.tools = tools;
        }
        // Prefer the vendor-qualified id for display when one shows up.
        if display_id.contains('/') && !e.id.contains('/') && !e.id.starts_with("ollama/") {
            e.id = display_id.to_string();
        }
        e.reprice();
        fresh
    }
}

/// HTTP GET behind a trait so tests (and offline use) never touch the network.
#[async_trait::async_trait]
pub trait Fetch: Send + Sync {
    async fn get(&self, url: &str) -> Result<String>;
}

pub struct HttpFetch;

#[async_trait::async_trait]
impl Fetch for HttpFetch {
    async fn get(&self, url: &str) -> Result<String> {
        let c = reqwest::Client::builder().connect_timeout(std::time::Duration::from_secs(5)).timeout(std::time::Duration::from_secs(30)).build()?;
        let r = c.get(url).header("User-Agent", "throng").send().await?;
        let status = r.status();
        anyhow::ensure!(status.is_success(), "GET {url}: HTTP {status}");
        Ok(r.text().await?)
    }
}

pub fn ollama_base() -> String {
    std::env::var("OLLAMA_HOST").ok().filter(|h| !h.is_empty()).map(|h| if h.starts_with("http") { h } else { format!("http://{h}") }).unwrap_or_else(|| "http://127.0.0.1:11434".into())
}

/// Today as YYYY-MM-DD (UTC).
pub fn today() -> String {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0) as i64;
    let z = secs.div_euclid(86400) + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    format!("{y:04}-{m:02}-{d:02}")
}

#[derive(Clone, Debug, Default)]
pub struct SyncReport {
    /// Ids first seen by this sync (all of them on the first sync).
    pub new: Vec<String>,
    /// Of the new ones, those that cost $0.
    pub new_free: Vec<String>,
    pub total: usize,
    pub openrouter: Option<usize>,
    pub ollama: Option<usize>,
    pub direct: usize,
    pub configured: usize,
    /// The OpenRouter fetch failed, so the previous registry was kept untouched.
    pub kept_previous: bool,
    pub errors: Vec<String>,
}

pub struct SyncOptions<'a> {
    pub fetch: &'a dyn Fetch,
    pub openrouter_url: String,
    pub ollama_url: String,
    /// Models named in the user's throng config (roles and pool).
    pub configured: Vec<ModelSpec>,
    pub today: String,
}

impl<'a> SyncOptions<'a> {
    pub fn new(fetch: &'a dyn Fetch, configured: Vec<ModelSpec>) -> SyncOptions<'a> {
        SyncOptions { fetch, openrouter_url: OPENROUTER_MODELS_URL.into(), ollama_url: ollama_base(), configured, today: today() }
    }
}

/// Every model the user's config names.
pub fn configured_models(cfg: &crate::session::config::Config) -> Vec<ModelSpec> {
    let mut v: Vec<ModelSpec> = ["lead", "worker", "planner", "reviewer"].iter().filter_map(|r| cfg.role(r)).collect();
    v.extend(cfg.models.pool.iter().filter_map(|s| ModelSpec::parse(s)));
    v.sort();
    v.dedup();
    v
}

fn per_million(s: &serde_json::Value) -> Option<f64> {
    let x: f64 = match s {
        serde_json::Value::String(t) => t.trim().parse().ok()?,
        serde_json::Value::Number(n) => n.as_f64()?,
        _ => return None,
    };
    if x < 0.0 {
        return None; // OpenRouter uses -1 for variable-priced routers.
    }
    Some((x * 1e12).round() / 1e6)
}

/// Routes parsed from an OpenRouter catalog body: (id, route, context, tools).
pub fn parse_openrouter(body: &str) -> Result<Vec<(String, Route, Option<u64>, Option<bool>)>> {
    let v: serde_json::Value = serde_json::from_str(body).context("OpenRouter catalog is not JSON")?;
    let data = v["data"].as_array().context("OpenRouter catalog has no data array")?;
    let mut out = vec![];
    for m in data {
        let Some(id) = m["id"].as_str() else { continue };
        let p = &m["pricing"];
        let (mut pin, mut pout) = (per_million(&p["prompt"]), per_million(&p["completion"]));
        if id.ends_with(":free") {
            pin = Some(0.0);
            pout = Some(0.0);
        }
        let tools = m["supported_parameters"].as_array().map(|a| a.iter().any(|x| x.as_str() == Some("tools")));
        let route = Route {
            provider: "openrouter".into(),
            model: id.to_string(),
            price_in: pin,
            price_out: pout,
            cache_read: per_million(&p["input_cache_read"]),
            cache_write: per_million(&p["input_cache_write"]),
        };
        out.push((id.to_string(), route, m["context_length"].as_u64(), tools));
    }
    Ok(out)
}

pub fn parse_ollama_tags(body: &str) -> Result<Vec<String>> {
    let v: serde_json::Value = serde_json::from_str(body).context("Ollama tags are not JSON")?;
    Ok(v["models"].as_array().context("no models array")?.iter().filter_map(|m| m["name"].as_str().or_else(|| m["model"].as_str()).map(String::from)).collect())
}

fn direct_provider(p: &str) -> Option<&'static str> {
    Some(match p {
        "anthropic" => "anthropic",
        "openai" => "openai",
        "google" | "gemini" => "gemini",
        "deepseek" => "deepseek",
        "groq" => "groq",
        "together" => "together",
        "fireworks" => "fireworks",
        "mistral" => "mistral",
        "xai" => "xai",
        _ => return None,
    })
}

/// Rebuild the registry from every source and save it. A failed OpenRouter
/// fetch keeps the previous registry untouched (and reports it).
pub async fn sync(home: &Path, opts: &SyncOptions<'_>) -> Result<SyncReport> {
    let prev = Registry::load(home);
    let had_prev = Registry::exists(home);
    let mut rep = SyncReport::default();

    let or_rows = match opts.fetch.get(&opts.openrouter_url).await.and_then(|b| parse_openrouter(&b)) {
        Ok(r) => Some(r),
        Err(e) => {
            rep.errors.push(format!("openrouter: {e:#}"));
            if had_prev {
                rep.kept_previous = true;
                rep.total = prev.models.len();
                return Ok(rep);
            }
            None
        }
    };
    let tags = match opts.fetch.get(&format!("{}/api/tags", opts.ollama_url.trim_end_matches('/'))).await.and_then(|b| parse_ollama_tags(&b)) {
        Ok(t) => Some(t),
        Err(_) => None, // Ollama not running is normal.
    };

    let mut reg = prev.clone();
    let mut fresh: Vec<String> = vec![];
    let mut note = |id: &str, reg: &Registry, was_new: bool| {
        if was_new {
            if let Some(e) = reg.models.get(&canon(id)) {
                fresh.push(e.id.clone());
            }
        }
    };

    // Direct-provider prices from the llm_prices table.
    for p in llm_prices::all() {
        let Some(kind) = direct_provider(p.provider) else { continue };
        if p.status == "retired" {
            continue;
        }
        let (Some(i), Some(o)) = (p.input, p.output) else { continue };
        let cw = p.cache_write("5m").or_else(|| p.cache_write.first().map(|(_, v)| *v));
        let route = Route { provider: kind.into(), model: p.model.to_string(), price_in: Some(i), price_out: Some(o), cache_read: p.cache_read, cache_write: cw };
        let n = reg.upsert(p.model, route, None, None, &opts.today);
        note(p.model, &reg, n);
        rep.direct += 1;
    }

    if let Some(rows) = &or_rows {
        for (id, route, ctx, tools) in rows {
            let n = reg.upsert(id, route.clone(), *ctx, *tools, &opts.today);
            note(id, &reg, n);
        }
        rep.openrouter = Some(rows.len());
    }

    if let Some(tags) = &tags {
        for t in tags {
            let id = format!("ollama/{t}");
            let route = Route { provider: "ollama".into(), model: t.clone(), price_in: Some(0.0), price_out: Some(0.0), cache_read: None, cache_write: None };
            let n = reg.upsert(&id, route, None, None, &opts.today);
            note(&id, &reg, n);
        }
        rep.ollama = Some(tags.len());
    }

    // Providers the user configured: routes with the user's own prices winning.
    for spec in &opts.configured {
        let local = spec.is_local();
        let id = if spec.provider == "ollama" { format!("ollama/{}", spec.model) } else { spec.model.clone() };
        let price = if local { Some(pricing::ModelPrice { input: 0.0, output: 0.0, cache_read: None, cache_write: None }) } else { pricing::price_for(&spec.provider, &spec.model) };
        let route = Route {
            provider: spec.provider.clone(),
            model: spec.model.clone(),
            price_in: price.map(|p| p.input),
            price_out: price.map(|p| p.output),
            cache_read: price.and_then(|p| p.cache_read),
            cache_write: price.and_then(|p| p.cache_write),
        };
        let n = reg.upsert(&id, route, None, None, &opts.today);
        note(&id, &reg, n);
        rep.configured += 1;
    }

    fresh.sort();
    fresh.dedup();
    rep.new_free = fresh.iter().filter(|id| reg.get(id).map(|e| e.free).unwrap_or(false)).cloned().collect();
    rep.new = fresh.clone();
    reg.new_ids = fresh;
    reg.synced = opts.today.clone();
    rep.total = reg.models.len();
    reg.save(home)?;
    Ok(rep)
}
