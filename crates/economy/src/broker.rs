//! The credential broker: the node's agents, workers and self-built tools use
//! the owner's GitHub, Vercel and Gmail access, and a vault of the accounts
//! the node registered itself, without ever reading a raw secret.
//!
//! A root-owned service (`throng-economy broker serve`, procd) holds the
//! secrets (`<dir>/secrets.env`, 0600) and answers authenticated local
//! requests by making the API call itself, with the secret injected:
//!
//! | endpoint | does |
//! |---|---|
//! | `POST /v1/github` `{method,path,body}` | GitHub REST (`api.github.com`) |
//! | `POST /v1/github/graphql` `{query,variables}` | GitHub GraphQL |
//! | `/git/github.com/<owner>/<repo>.git/...` | git smart HTTP (clone, fetch, push) with the token injected |
//! | `POST /v1/vercel` `{method,path,body}` | Vercel REST (`api.vercel.com`, team scoped) |
//! | `POST /v1/vercel/rollback` `{project}` | promotes the production deployment recorded before the last production deploy |
//! | `POST /v1/gmail/send` `{to,subject,text}` | Gmail API send (scope `gmail.send`: the executor's policy gate only) |
//! | `POST /v1/gmail/search` `{q,max}` / `get` `{id}` / `modify` `{id,add,remove}` | read the mailbox, labels |
//! | `POST /v1/vault/put` `{name,value}` / `get` `{name}` / `list` | the node's own account credentials, encrypted at rest |
//!
//! Clients authenticate with a bearer token (`clients.json` keeps only its
//! hash) and get scopes (`github`, `git`, `vercel`, `gmail.read`,
//! `gmail.send`, `vault`). Every call, allowed or refused, is appended to a
//! hash-chained log (client, job, service, method, path, target, status,
//! decision). The emergency stop (`<economy home>/STOP`) refuses every call.
//!
//! Hard rules, whatever the client asks: no deletion or transfer of a GitHub
//! repository or Vercel project the broker did not create; no deletion of
//! domains; no DNS record under a subdomain (Vercel stops answering the
//! subdomain itself: two outages on Dec 14 2026) and no change to a record
//! the broker did not create; a push that rewrites or deletes a repository's
//! default branch is refused (deletion) or reverted at once (non-fast-forward).
//! Production deploys are allowed and logged with the previous production
//! deployment, so `rollback` is one call.

use crate::util::{blake3_hex, now, rfc3339};
use anyhow::{anyhow, bail, Context, Result};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const SCOPES: &[&str] = &["github", "git", "vercel", "gmail.read", "gmail.send", "vault"];
const ZERO: &str = "0000000000000000000000000000000000000000";

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct BrokerCfg {
    /// Addresses to listen on (loopback and the toolbox bridge).
    pub listen: Vec<String>,
    /// Hash-chained call log.
    pub log_file: PathBuf,
    /// The economy node's home: its `STOP` file stops the broker too.
    pub economy_home: PathBuf,
    pub github_api: String,
    pub vercel_api: String,
    /// Vercel team id (`teamId` on every call); empty: personal scope.
    pub vercel_team: String,
    pub gmail_api: String,
    /// The mailbox (for the `From` header).
    pub gmail_from: String,
    pub max_body_mb: usize,
}

impl Default for BrokerCfg {
    fn default() -> Self {
        BrokerCfg {
            listen: vec!["127.0.0.1:7790".into()],
            log_file: PathBuf::from("/srv/throng-broker/calls.jsonl"),
            economy_home: PathBuf::from("/etc/throng-economy"),
            github_api: "https://api.github.com".into(),
            vercel_api: "https://api.vercel.com".into(),
            vercel_team: String::new(),
            gmail_api: "https://gmail.googleapis.com".into(),
            gmail_from: String::new(),
            max_body_mb: 200,
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Client {
    pub name: String,
    pub token_hash: String,
    pub scopes: Vec<String>,
}

/// What the broker created itself (it may delete only these).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Created {
    pub repos: Vec<String>,
    pub projects: Vec<String>,
    pub dns_records: Vec<String>,
    /// project -> production deployment before the last production deploy
    pub prev_production: BTreeMap<String, String>,
}

/// (what the broker created, the cached Gmail access token and its expiry, the log's head hash)
type BrokerState = (Created, Option<(String, u64)>, String);

pub struct Broker {
    pub dir: PathBuf,
    pub cfg: BrokerCfg,
    secrets: HashMap<String, String>,
    clients: Vec<Client>,
    state: Mutex<BrokerState>,
    default_branches: Mutex<HashMap<String, String>>,
}

// ------------------------------------------------------------------ setup

pub fn load_env(path: &Path) -> Result<HashMap<String, String>> {
    let mut m = HashMap::new();
    let text = match fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(m),
        Err(e) => return Err(e).with_context(|| format!("read {}", path.display())),
    };
    for l in text.lines() {
        let l = l.trim().trim_start_matches("export ");
        if l.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = l.split_once('=') {
            m.insert(k.trim().to_string(), v.trim().trim_matches('"').trim_matches('\'').to_string());
        }
    }
    Ok(m)
}

fn random_hex(n: usize) -> Result<String> {
    let mut b = vec![0u8; n];
    getrandom::getrandom(&mut b).map_err(|e| anyhow!("random: {e}"))?;
    Ok(b.iter().map(|x| format!("{x:02x}")).collect())
}

/// Adds a client; returns its token (shown once, written by the caller to a file only its user reads).
pub fn add_client(dir: &Path, name: &str, scopes: &[String]) -> Result<String> {
    for s in scopes {
        if !SCOPES.contains(&s.as_str()) {
            bail!("unknown scope {s:?} (known: {})", SCOPES.join(", "));
        }
    }
    let path = dir.join("clients.json");
    let mut cs: Vec<Client> = crate::util::read_json_or_default(&path)?;
    cs.retain(|c| c.name != name);
    let token = format!("thb_{}", random_hex(24)?);
    cs.push(Client { name: name.into(), token_hash: blake3_hex(token.as_bytes()), scopes: scopes.to_vec() });
    crate::util::write_json_atomic(&path, &cs)?;
    set_mode(&path, 0o600);
    Ok(token)
}

fn set_mode(p: &Path, mode: u32) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(p, fs::Permissions::from_mode(mode));
    }
    #[cfg(not(unix))]
    let _ = (p, mode);
}

impl Broker {
    pub fn open(dir: &Path) -> Result<Broker> {
        let cfg: BrokerCfg = match fs::read_to_string(dir.join("broker.toml")) {
            Ok(t) => toml::from_str(&t).context("broker.toml")?,
            Err(_) => BrokerCfg::default(),
        };
        let secrets = load_env(&dir.join("secrets.env"))?;
        let clients: Vec<Client> = crate::util::read_json_or_default(&dir.join("clients.json"))?;
        let created: Created = crate::util::read_json_or_default(&dir.join("created.json"))?;
        let head = last_hash(&cfg.log_file);
        Ok(Broker { dir: dir.to_path_buf(), cfg, secrets, clients, state: Mutex::new((created, None, head)), default_branches: Mutex::new(HashMap::new()) })
    }

    fn secret(&self, k: &str) -> Result<&str> {
        self.secrets.get(k).map(|s| s.as_str()).filter(|s| !s.is_empty()).ok_or_else(|| anyhow!("the broker has no {k}"))
    }

    fn client(&self, token: &str) -> Option<&Client> {
        let h = blake3_hex(token.as_bytes());
        self.clients.iter().find(|c| c.token_hash == h)
    }

    fn stopped(&self) -> bool {
        self.cfg.economy_home.join("STOP").exists()
    }

    fn save_created(&self, c: &Created) {
        let p = self.dir.join("created.json");
        let _ = crate::util::write_json_atomic(&p, c);
        set_mode(&p, 0o600);
    }

    /// Appends one record to the hash-chained call log.
    pub fn log(&self, mut rec: Value) {
        let mut st = self.state.lock().unwrap();
        rec["ts"] = json!(rfc3339(now()));
        rec["prev"] = json!(st.2.clone());
        let h = blake3_hex(rec.to_string().as_bytes());
        rec["hash"] = json!(h.clone());
        st.2 = h;
        if let Some(d) = self.cfg.log_file.parent() {
            let _ = fs::create_dir_all(d);
        }
        if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(&self.cfg.log_file) {
            let _ = writeln!(f, "{rec}");
        }
        set_mode(&self.cfg.log_file, 0o600);
    }
}

fn last_hash(p: &Path) -> String {
    fs::read_to_string(p).ok().and_then(|t| t.lines().last().and_then(|l| serde_json::from_str::<Value>(l).ok())).and_then(|v| v["hash"].as_str().map(String::from)).unwrap_or_default()
}

/// Checks the call log's hash chain; Ok(number of records).
pub fn verify_log(p: &Path) -> Result<usize> {
    let text = fs::read_to_string(p).unwrap_or_default();
    let mut prev = String::new();
    let mut n = 0;
    for (i, l) in text.lines().enumerate() {
        let mut v: Value = serde_json::from_str(l).with_context(|| format!("line {}", i + 1))?;
        let h = v["hash"].as_str().unwrap_or("").to_string();
        if v["prev"].as_str().unwrap_or("") != prev {
            bail!("line {}: chain broken", i + 1);
        }
        // `retain` keeps the other keys in file order whether or not serde_json
        // preserves insertion order (`remove` would move the last key into the gap).
        v.as_object_mut().unwrap().retain(|k, _| k != "hash");
        if blake3_hex(v.to_string().as_bytes()) != h {
            bail!("line {}: hash mismatch (record changed)", i + 1);
        }
        prev = h;
        n += 1;
    }
    Ok(n)
}

// ------------------------------------------------------------------ outbound

/// (status, headers lowercased, body)
pub type Out = (u16, Vec<(String, String)>, Vec<u8>);

fn qq(s: &str) -> Result<String> {
    if s.contains(['\n', '\r']) {
        bail!("newline in a request field");
    }
    Ok(format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\"")))
}

/// One HTTPS request through curl, configured on stdin (secrets never in argv).
pub fn fetch(method: &str, url: &str, headers: &[(String, String)], body: Option<&[u8]>) -> Result<Out> {
    if !url.starts_with("https://") {
        bail!("the broker calls https URLs only");
    }
    let dir = std::env::temp_dir().join(format!("thb-{}", random_hex(6)?));
    fs::create_dir_all(&dir)?;
    set_mode(&dir, 0o700);
    let hdr = dir.join("h");
    let mut cfg = format!(
        "url = {}\nproto = \"=https\"\nmax-time = 300\nrequest = {}\nuser-agent = {}\nwrite-out = \"\\n%{{http_code}}\"\ndump-header = {}\n",
        qq(url)?,
        qq(method)?,
        qq(crate::http::USER_AGENT)?,
        qq(&hdr.to_string_lossy())?
    );
    for (k, v) in headers {
        cfg.push_str(&format!("header = {}\n", qq(&format!("{k}: {v}"))?));
    }
    if let Some(b) = body {
        let bf = dir.join("b");
        fs::write(&bf, b)?;
        cfg.push_str(&format!("data-binary = {}\n", qq(&format!("@{}", bf.to_string_lossy()))?));
    }
    let mut child = Command::new(std::env::var("THRONG_ECONOMY_CURL").unwrap_or_else(|_| "curl".into()))
        .args(["-sS", "-K", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("run curl")?;
    child.stdin.take().unwrap().write_all(cfg.as_bytes())?;
    let out = child.wait_with_output()?;
    let htext = fs::read_to_string(&hdr).unwrap_or_default();
    let _ = fs::remove_dir_all(&dir);
    let mut b = out.stdout;
    let nl = b.iter().rposition(|&c| c == b'\n').ok_or_else(|| anyhow!("request failed: {}", String::from_utf8_lossy(&out.stderr).trim()))?;
    let code: u16 = std::str::from_utf8(&b[nl + 1..]).ok().and_then(|s| s.trim().parse().ok()).unwrap_or(0);
    b.truncate(nl);
    if code == 0 {
        bail!("request failed: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    // keep the last response's headers (after redirects / 100-continue)
    let last = htext.rsplit("\r\n\r\n").find(|s| s.trim_start().starts_with("HTTP/")).unwrap_or(&htext);
    let hs = last.lines().filter_map(|l| l.split_once(':')).map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string())).collect();
    Ok((code, hs, b))
}

// ------------------------------------------------------------------ rules (pure)

/// GitHub REST rule. `Err(reason)` refuses the call.
pub fn github_rule(method: &str, path: &str, body: &Value, created: &Created) -> std::result::Result<(), String> {
    let p = path.split('?').next().unwrap_or("");
    let m = method.to_ascii_uppercase();
    let repo = Regex::new(r"^/repos/([^/]+)/([^/]+)$").unwrap();
    if m == "DELETE" {
        if let Some(c) = repo.captures(p) {
            let full = format!("{}/{}", &c[1], &c[2]).to_ascii_lowercase();
            if !created.repos.iter().any(|r| r.eq_ignore_ascii_case(&full)) {
                return Err(format!("deleting {full} is refused: the broker deletes only repositories it created"));
            }
        }
        if Regex::new(r"^/orgs/[^/]+$").unwrap().is_match(p) || p == "/user" {
            return Err("deleting an organization or account is refused".into());
        }
    }
    if m == "POST" && Regex::new(r"^/repos/[^/]+/[^/]+/transfer$").unwrap().is_match(p) {
        return Err("transferring a repository is refused".into());
    }
    if m == "PATCH" && repo.is_match(p) && (body.get("archived").and_then(|v| v.as_bool()) == Some(true) || body.get("visibility").is_some() && false) {
        // archiving is reversible; allowed but logged
    }
    Ok(())
}

pub fn graphql_rule(query: &str) -> std::result::Result<(), String> {
    let q = query.to_ascii_lowercase();
    for bad in ["deleterepository", "transferrepository", "deleteref", "updaterefs", "deletebranchprotectionrule"] {
        if q.contains(bad) {
            return Err(format!("GraphQL mutation {bad} is refused through the broker (use REST, where the default-branch and ownership rules apply)"));
        }
    }
    Ok(())
}

/// What a Vercel call needs beyond being forwarded.
#[derive(Debug, PartialEq)]
pub enum VercelNeed {
    Plain,
    /// a production deployment of this project: record the previous one first
    ProductionDeploy(String),
}

pub fn vercel_rule(method: &str, path: &str, body: &Value, created: &Created) -> std::result::Result<VercelNeed, String> {
    let p = path.split('?').next().unwrap_or("");
    let m = method.to_ascii_uppercase();
    let proj = Regex::new(r"^/v\d+/projects/([^/]+)$").unwrap();
    if m == "DELETE" {
        if let Some(c) = proj.captures(p) {
            if !created.projects.iter().any(|x| x == &c[1]) {
                return Err(format!("deleting project {} is refused: the broker deletes only projects it created", &c[1]));
            }
            return Ok(VercelNeed::Plain);
        }
        if Regex::new(r"^/v\d+/domains/[^/]+$").unwrap().is_match(p) || Regex::new(r"^/v\d+/projects/[^/]+/domains/").unwrap().is_match(p) {
            return Err("removing a domain is refused through the broker".into());
        }
    }
    let records = Regex::new(r"^/v\d+/domains/([^/]+)/records/?$").unwrap();
    if m == "POST" && records.is_match(p) {
        let name = body.get("name").and_then(|v| v.as_str()).unwrap_or("").trim();
        if !name.is_empty() && name != "@" {
            return Err(format!(
                "DNS record {name:?} is under a subdomain: refused (a record under <sub>.domain makes Vercel stop answering <sub> itself; this took two Tensorust subdomains offline on Dec 14 2026). Only apex records are allowed."
            ));
        }
        return Ok(VercelNeed::Plain);
    }
    if (m == "PATCH" || m == "DELETE") && Regex::new(r"^/v\d+/domains/(?:[^/]+/)?records/([^/]+)$").unwrap().is_match(p) {
        let id = p.rsplit('/').next().unwrap_or("");
        if !created.dns_records.iter().any(|r| r == id) {
            return Err(format!("changing DNS record {id} is refused: the broker changes only records it created"));
        }
        return Ok(VercelNeed::Plain);
    }
    if m == "POST" && Regex::new(r"^/v\d+/deployments$").unwrap().is_match(p) && body.get("target").and_then(|v| v.as_str()) == Some("production") {
        let project = body.get("project").or_else(|| body.get("name")).and_then(|v| v.as_str()).unwrap_or("").to_string();
        return Ok(VercelNeed::ProductionDeploy(project));
    }
    Ok(VercelNeed::Plain)
}

/// Ref updates in a git receive-pack request: (old, new, ref).
pub fn receive_pack_commands(body: &[u8]) -> Vec<(String, String, String)> {
    let mut out = vec![];
    let mut i = 0;
    while i + 4 <= body.len() {
        let Some(len) = std::str::from_utf8(&body[i..i + 4]).ok().and_then(|s| usize::from_str_radix(s, 16).ok()) else { break };
        if len == 0 || len < 4 || i + len > body.len() {
            break;
        }
        let line = String::from_utf8_lossy(&body[i + 4..i + len]);
        let line = line.split('\0').next().unwrap_or("").trim_end();
        let parts: Vec<&str> = line.split(' ').collect();
        if parts.len() >= 3 && parts[0].len() == 40 && parts[1].len() == 40 {
            out.push((parts[0].to_string(), parts[1].to_string(), parts[2].to_string()));
        }
        i += len;
    }
    out
}

// ------------------------------------------------------------------ vault (encrypted at rest)

fn keystream_xor(key: &[u8; 32], nonce: &[u8], data: &mut [u8]) {
    let mut h = blake3::Hasher::new_keyed(key);
    h.update(b"throng-broker-vault-stream");
    h.update(nonce);
    let mut r = h.finalize_xof();
    let mut ks = vec![0u8; data.len()];
    r.fill(&mut ks);
    for (d, k) in data.iter_mut().zip(ks) {
        *d ^= k;
    }
}

fn mac(key: &[u8; 32], nonce: &[u8], ct: &[u8]) -> String {
    let mut h = blake3::Hasher::new_keyed(key);
    h.update(b"throng-broker-vault-mac");
    h.update(nonce);
    h.update(ct);
    h.finalize().to_hex().to_string()
}

pub fn seal(key: &[u8; 32], plain: &[u8]) -> Result<Value> {
    use base64::Engine;
    let mut nonce = [0u8; 24];
    getrandom::getrandom(&mut nonce).map_err(|e| anyhow!("random: {e}"))?;
    let mut ct = plain.to_vec();
    keystream_xor(key, &nonce, &mut ct);
    let b = base64::engine::general_purpose::STANDARD;
    Ok(json!({"n": b.encode(nonce), "c": b.encode(&ct), "m": mac(key, &nonce, &ct)}))
}

pub fn open_sealed(key: &[u8; 32], v: &Value) -> Result<Vec<u8>> {
    use base64::Engine;
    let b = base64::engine::general_purpose::STANDARD;
    let nonce = b.decode(v["n"].as_str().unwrap_or("")).context("nonce")?;
    let mut ct = b.decode(v["c"].as_str().unwrap_or("")).context("ciphertext")?;
    if mac(key, &nonce, &ct) != v["m"].as_str().unwrap_or("") {
        bail!("vault entry failed authentication");
    }
    keystream_xor(key, &nonce, &mut ct);
    Ok(ct)
}

impl Broker {
    fn vault_key(&self) -> Result<[u8; 32]> {
        let p = self.dir.join("vault.key");
        let hex = match fs::read_to_string(&p) {
            Ok(h) => h,
            Err(_) => {
                let h = random_hex(32)?;
                fs::write(&p, &h)?;
                set_mode(&p, 0o600);
                h
            }
        };
        let mut k = [0u8; 32];
        for (i, k) in k.iter_mut().enumerate() {
            *k = u8::from_str_radix(hex.trim().get(i * 2..i * 2 + 2).ok_or_else(|| anyhow!("vault.key is not 64 hex chars"))?, 16)?;
        }
        Ok(k)
    }

    fn vault(&self, client: &str, op: &str, req: &Value) -> Result<Value> {
        let p = self.dir.join("vault.json");
        let mut all: BTreeMap<String, BTreeMap<String, Value>> = crate::util::read_json_or_default(&p)?;
        let key = self.vault_key()?;
        let ns = all.entry(client.to_string()).or_default();
        let name = req["name"].as_str().unwrap_or("").to_string();
        match op {
            "list" => Ok(json!({"names": ns.keys().collect::<Vec<_>>() })),
            "put" => {
                if name.is_empty() {
                    bail!("name required");
                }
                ns.insert(name.clone(), seal(&key, req["value"].to_string().as_bytes())?);
                crate::util::write_json_atomic(&p, &all)?;
                set_mode(&p, 0o600);
                Ok(json!({"ok": true, "name": name}))
            }
            "get" => {
                let e = ns.get(&name).ok_or_else(|| anyhow!("no vault entry {name:?}"))?;
                let v: Value = serde_json::from_slice(&open_sealed(&key, e)?)?;
                Ok(json!({"name": name, "value": v}))
            }
            _ => bail!("unknown vault op"),
        }
    }
}

// ------------------------------------------------------------------ services

impl Broker {
    fn gh_headers(&self) -> Result<Vec<(String, String)>> {
        Ok(vec![
            ("Authorization".into(), format!("Bearer {}", self.secret("GITHUB_TOKEN")?)),
            ("Accept".into(), "application/vnd.github+json".into()),
            ("X-GitHub-Api-Version".into(), "2022-11-28".into()),
            ("Content-Type".into(), "application/json".into()),
        ])
    }

    fn github(&self, req: &Value) -> Result<(u16, Value, Value)> {
        let method = req["method"].as_str().unwrap_or("GET").to_ascii_uppercase();
        let path = req["path"].as_str().unwrap_or("");
        if !path.starts_with('/') || path.contains("://") {
            bail!("path must start with /");
        }
        let body = req.get("body").cloned().unwrap_or(Value::Null);
        let created = self.state.lock().unwrap().0.clone();
        if let Err(why) = github_rule(&method, path, &body, &created) {
            return Ok((403, json!({"refused": why}), json!({"decision": "refused", "reason": why})));
        }
        // a default-branch ref may not be deleted or force-moved through REST either
        if let Some(c) = Regex::new(r"^/repos/([^/]+)/([^/]+)/git/refs/heads/(.+)$").unwrap().captures(path.split('?').next().unwrap_or("")) {
            let def = self.default_branch(&c[1], &c[2]).unwrap_or_default();
            if c[3] == def && (method == "DELETE" || (method == "PATCH" && body["force"].as_bool() == Some(true))) {
                let why = format!("{} the default branch {def} is refused", if method == "DELETE" { "deleting" } else { "force-moving" });
                return Ok((403, json!({"refused": why}), json!({"decision": "refused", "reason": why})));
            }
        }
        let url = format!("{}{}", self.cfg.github_api, path);
        let b = if body.is_null() { None } else { Some(body.to_string().into_bytes()) };
        let (code, _, out) = fetch(&method, &url, &self.gh_headers()?, b.as_deref())?;
        let v: Value = serde_json::from_slice(&out).unwrap_or_else(|_| json!(String::from_utf8_lossy(&out)));
        if method == "POST" && (200..300).contains(&code) && Regex::new(r"^/(user|orgs/[^/]+)/repos$").unwrap().is_match(path) {
            if let Some(full) = v["full_name"].as_str() {
                let mut st = self.state.lock().unwrap();
                st.0.repos.push(full.to_string());
                self.save_created(&st.0);
            }
        }
        Ok((code, v, json!({"decision": "allowed"})))
    }

    fn default_branch(&self, owner: &str, repo: &str) -> Result<String> {
        let k = format!("{owner}/{repo}").to_ascii_lowercase();
        if let Some(b) = self.default_branches.lock().unwrap().get(&k) {
            return Ok(b.clone());
        }
        let (code, _, out) = fetch("GET", &format!("{}/repos/{owner}/{repo}", self.cfg.github_api), &self.gh_headers()?, None)?;
        if code != 200 {
            bail!("repo lookup HTTP {code}");
        }
        let v: Value = serde_json::from_slice(&out)?;
        let b = v["default_branch"].as_str().unwrap_or("main").to_string();
        self.default_branches.lock().unwrap().insert(k, b.clone());
        Ok(b)
    }

    fn graphql(&self, req: &Value) -> Result<(u16, Value, Value)> {
        let q = req["query"].as_str().unwrap_or("");
        if let Err(why) = graphql_rule(q) {
            return Ok((403, json!({"refused": why}), json!({"decision": "refused", "reason": why})));
        }
        let body = json!({"query": q, "variables": req.get("variables").cloned().unwrap_or(json!({}))});
        let (code, _, out) = fetch("POST", &format!("{}/graphql", self.cfg.github_api), &self.gh_headers()?, Some(body.to_string().as_bytes()))?;
        Ok((code, serde_json::from_slice(&out).unwrap_or(Value::Null), json!({"decision": "allowed"})))
    }

    fn vercel_url(&self, path: &str) -> String {
        let sep = if path.contains('?') { '&' } else { '?' };
        if self.cfg.vercel_team.is_empty() {
            format!("{}{}", self.cfg.vercel_api, path)
        } else {
            format!("{}{}{sep}teamId={}", self.cfg.vercel_api, path, self.cfg.vercel_team)
        }
    }

    fn vc_headers(&self) -> Result<Vec<(String, String)>> {
        Ok(vec![("Authorization".into(), format!("Bearer {}", self.secret("VERCEL_TOKEN")?)), ("Content-Type".into(), "application/json".into())])
    }

    fn production_of(&self, project: &str) -> Option<String> {
        let (code, _, out) = fetch("GET", &self.vercel_url(&format!("/v6/deployments?projectId={project}&target=production&state=READY&limit=1")), &self.vc_headers().ok()?, None).ok()?;
        if code != 200 {
            return None;
        }
        let v: Value = serde_json::from_slice(&out).ok()?;
        v["deployments"][0]["uid"].as_str().map(String::from)
    }

    fn vercel(&self, req: &Value) -> Result<(u16, Value, Value)> {
        let method = req["method"].as_str().unwrap_or("GET").to_ascii_uppercase();
        let path = req["path"].as_str().unwrap_or("");
        if !path.starts_with('/') || path.contains("://") || path.contains("teamId=") {
            bail!("path must start with / and carry no teamId (the broker adds it)");
        }
        let body = req.get("body").cloned().unwrap_or(Value::Null);
        let created = self.state.lock().unwrap().0.clone();
        let need = match vercel_rule(&method, path, &body, &created) {
            Ok(n) => n,
            Err(why) => return Ok((403, json!({"refused": why}), json!({"decision": "refused", "reason": why}))),
        };
        let mut extra = json!({"decision": "allowed"});
        if let VercelNeed::ProductionDeploy(p) = &need {
            let prev = self.production_of(p);
            extra["production_deploy"] = json!(p);
            extra["previous_production"] = json!(prev);
            if let Some(prev) = prev {
                let mut st = self.state.lock().unwrap();
                st.0.prev_production.insert(p.clone(), prev);
                self.save_created(&st.0);
            }
        }
        let b = if body.is_null() { None } else { Some(body.to_string().into_bytes()) };
        let (code, _, out) = fetch(&method, &self.vercel_url(path), &self.vc_headers()?, b.as_deref())?;
        let v: Value = serde_json::from_slice(&out).unwrap_or_else(|_| json!(String::from_utf8_lossy(&out)));
        if method == "POST" && (200..300).contains(&code) {
            let p = path.split('?').next().unwrap_or("");
            let mut st = self.state.lock().unwrap();
            let mut changed = false;
            if Regex::new(r"^/v\d+/projects$").unwrap().is_match(p) {
                for k in ["id", "name"] {
                    if let Some(x) = v[k].as_str() {
                        st.0.projects.push(x.to_string());
                        changed = true;
                    }
                }
            }
            if Regex::new(r"^/v\d+/domains/[^/]+/records/?$").unwrap().is_match(p) {
                if let Some(x) = v["uid"].as_str().or(v["id"].as_str()) {
                    st.0.dns_records.push(x.to_string());
                    changed = true;
                }
            }
            if changed {
                self.save_created(&st.0);
            }
        }
        Ok((code, v, extra))
    }

    fn vercel_rollback(&self, req: &Value) -> Result<(u16, Value, Value)> {
        let project = req["project"].as_str().unwrap_or("");
        let prev = self.state.lock().unwrap().0.prev_production.get(project).cloned().ok_or_else(|| anyhow!("no recorded previous production deployment for {project:?}"))?;
        let (code, _, out) = fetch("POST", &self.vercel_url(&format!("/v10/projects/{project}/promote/{prev}")), &self.vc_headers()?, Some(b"{}"))?;
        Ok((code, serde_json::from_slice(&out).unwrap_or(json!({"promoted": prev})), json!({"decision": "allowed", "rollback_to": prev})))
    }

    fn gmail_token(&self) -> Result<String> {
        {
            let st = self.state.lock().unwrap();
            if let Some((t, exp)) = &st.1 {
                if *exp > now() + 60 {
                    return Ok(t.clone());
                }
            }
        }
        let form = format!(
            "client_id={}&client_secret={}&refresh_token={}&grant_type=refresh_token",
            pct(self.secret("GMAIL_CLIENT_ID")?),
            pct(self.secret("GMAIL_CLIENT_SECRET")?),
            pct(self.secret("GMAIL_REFRESH_TOKEN")?)
        );
        let (code, _, out) = fetch("POST", "https://oauth2.googleapis.com/token", &[("Content-Type".into(), "application/x-www-form-urlencoded".into())], Some(form.as_bytes()))?;
        let v: Value = serde_json::from_slice(&out).unwrap_or(Value::Null);
        let t = v["access_token"].as_str().ok_or_else(|| anyhow!("gmail token refresh HTTP {code}: {}", v["error"].as_str().unwrap_or("?")))?.to_string();
        self.state.lock().unwrap().1 = Some((t.clone(), now() + v["expires_in"].as_u64().unwrap_or(3000)));
        Ok(t)
    }

    fn gmail(&self, op: &str, req: &Value) -> Result<(u16, Value, Value)> {
        let tok = self.gmail_token()?;
        let h = vec![("Authorization".to_string(), format!("Bearer {tok}")), ("Content-Type".to_string(), "application/json".to_string())];
        let base = format!("{}/gmail/v1/users/me", self.cfg.gmail_api);
        use base64::Engine;
        let b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD;
        match op {
            "send" => {
                let to = req["to"].as_str().unwrap_or("").trim();
                if to.is_empty() || to.contains([',', ';', '\n', '\r']) {
                    bail!("one recipient per message");
                }
                let subject = req["subject"].as_str().unwrap_or("").replace(['\r', '\n'], " ");
                let from = req["from"].as_str().map(String::from).unwrap_or_else(|| self.cfg.gmail_from.clone()).replace(['\r', '\n'], " ");
                let mut raw = format!("From: {from}\r\nTo: {to}\r\nSubject: {subject}\r\nMIME-Version: 1.0\r\nContent-Type: text/plain; charset=UTF-8\r\n");
                if let Some(hs) = req["headers"].as_object() {
                    for (k, v) in hs {
                        let v = v.as_str().unwrap_or("").replace(['\r', '\n'], " ");
                        if k.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
                            raw.push_str(&format!("{k}: {v}\r\n"));
                        }
                    }
                }
                raw.push_str("\r\n");
                raw.push_str(&req["text"].as_str().unwrap_or("").replace("\r\n", "\n").replace('\n', "\r\n"));
                let body = json!({"raw": b64.encode(raw.as_bytes())});
                let (code, _, out) = fetch("POST", &format!("{base}/messages/send"), &h, Some(body.to_string().as_bytes()))?;
                let v: Value = serde_json::from_slice(&out).unwrap_or(Value::Null);
                Ok((code, json!({"id": v["id"], "threadId": v["threadId"], "error": v["error"]["message"]}), json!({"decision": "allowed", "to": to})))
            }
            "search" => {
                let q = req["q"].as_str().unwrap_or("");
                let max = req["max"].as_u64().unwrap_or(10).min(50);
                let (code, _, out) = fetch("GET", &format!("{base}/messages?maxResults={max}&q={}", pct(q)), &h, None)?;
                let v: Value = serde_json::from_slice(&out).unwrap_or(Value::Null);
                let mut list = vec![];
                for m in v["messages"].as_array().cloned().unwrap_or_default() {
                    let id = m["id"].as_str().unwrap_or("");
                    if let Ok((200, _, o)) =
                        fetch("GET", &format!("{base}/messages/{id}?format=metadata&metadataHeaders=From&metadataHeaders=Subject&metadataHeaders=Date&metadataHeaders=To"), &h, None)
                    {
                        let mv: Value = serde_json::from_slice(&o).unwrap_or(Value::Null);
                        let hdr = |n: &str| {
                            mv["payload"]["headers"]
                                .as_array()
                                .and_then(|a| a.iter().find(|x| x["name"].as_str().map(|s| s.eq_ignore_ascii_case(n)).unwrap_or(false)))
                                .and_then(|x| x["value"].as_str())
                                .unwrap_or("")
                                .to_string()
                        };
                        list.push(json!({"id": id, "from": hdr("From"), "to": hdr("To"), "subject": hdr("Subject"), "date": hdr("Date"), "snippet": mv["snippet"], "labels": mv["labelIds"]}));
                    }
                }
                Ok((code, json!({"messages": list}), json!({"decision": "allowed", "q": q})))
            }
            "get" => {
                let id = req["id"].as_str().unwrap_or("");
                if !id.chars().all(|c| c.is_ascii_alphanumeric()) {
                    bail!("bad id");
                }
                let (code, _, out) = fetch("GET", &format!("{base}/messages/{id}?format=full"), &h, None)?;
                let v: Value = serde_json::from_slice(&out).unwrap_or(Value::Null);
                let mut text = String::new();
                collect_text(&v["payload"], &mut text);
                let hdrs: Vec<Value> =
                    v["payload"]["headers"].as_array().cloned().unwrap_or_default().into_iter().filter(|x| ["From", "To", "Subject", "Date"].iter().any(|n| x["name"].as_str() == Some(n))).collect();
                Ok((code, json!({"id": id, "headers": hdrs, "text": text, "labels": v["labelIds"]}), json!({"decision": "allowed", "id": id})))
            }
            "modify" => {
                let id = req["id"].as_str().unwrap_or("");
                let body = json!({"addLabelIds": req["add"], "removeLabelIds": req["remove"]});
                let (code, _, out) = fetch("POST", &format!("{base}/messages/{id}/modify"), &h, Some(body.to_string().as_bytes()))?;
                Ok((code, serde_json::from_slice(&out).unwrap_or(Value::Null), json!({"decision": "allowed", "id": id})))
            }
            _ => bail!("unknown gmail op"),
        }
    }
}

fn collect_text(part: &Value, out: &mut String) {
    use base64::Engine;
    let mime = part["mimeType"].as_str().unwrap_or("");
    if let Some(d) = part["body"]["data"].as_str() {
        if mime.starts_with("text/") {
            if let Ok(b) = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(d.trim_end_matches('=')) {
                if mime == "text/plain" || out.is_empty() {
                    out.push_str(&String::from_utf8_lossy(&b));
                    out.push('\n');
                }
            }
        }
    }
    for p in part["parts"].as_array().cloned().unwrap_or_default() {
        collect_text(&p, out);
    }
}

pub fn pct(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

// ------------------------------------------------------------------ HTTP server

struct Req {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Req {
    fn header(&self, k: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(k)).map(|(_, v)| v.as_str())
    }
}

fn read_req(s: &mut TcpStream, max: usize) -> Result<Req> {
    let mut r = BufReader::new(s.try_clone()?);
    let mut line = String::new();
    r.read_line(&mut line)?;
    let mut it = line.split_whitespace();
    let method = it.next().unwrap_or("").to_string();
    let path = it.next().unwrap_or("").to_string();
    let mut headers = vec![];
    loop {
        let mut l = String::new();
        if r.read_line(&mut l)? == 0 {
            break;
        }
        let l = l.trim_end();
        if l.is_empty() {
            break;
        }
        if let Some((k, v)) = l.split_once(':') {
            headers.push((k.trim().to_string(), v.trim().to_string()));
        }
        if headers.len() > 100 {
            bail!("too many headers");
        }
    }
    let get = |k: &str| headers.iter().find(|(n, _): &&(String, String)| n.eq_ignore_ascii_case(k)).map(|(_, v)| v.clone());
    let mut body = vec![];
    if get("transfer-encoding").map(|v| v.to_ascii_lowercase().contains("chunked")).unwrap_or(false) {
        loop {
            let mut sz = String::new();
            r.read_line(&mut sz)?;
            let n = usize::from_str_radix(sz.trim().split(';').next().unwrap_or("0"), 16).unwrap_or(0);
            if n == 0 {
                let mut end = String::new();
                let _ = r.read_line(&mut end);
                break;
            }
            if body.len() + n > max {
                bail!("body too large");
            }
            let mut chunk = vec![0u8; n];
            r.read_exact(&mut chunk)?;
            body.extend_from_slice(&chunk);
            let mut crlf = [0u8; 2];
            r.read_exact(&mut crlf)?;
        }
    } else if let Some(n) = get("content-length").and_then(|v| v.parse::<usize>().ok()) {
        if n > max {
            bail!("body too large");
        }
        body = vec![0u8; n];
        r.read_exact(&mut body)?;
    }
    Ok(Req { method, path, headers, body })
}

fn respond(s: &mut TcpStream, code: u16, ctype: &str, body: &[u8], extra: &[(String, String)]) {
    let reason = match code {
        200 => "OK",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        503 => "Service Unavailable",
        _ => "Status",
    };
    let mut h = format!("HTTP/1.1 {code} {reason}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n", body.len());
    for (k, v) in extra {
        h.push_str(&format!("{k}: {v}\r\n"));
    }
    h.push_str("\r\n");
    let _ = s.write_all(h.as_bytes());
    let _ = s.write_all(body);
}

fn json_resp(s: &mut TcpStream, code: u16, v: &Value) {
    respond(s, code, "application/json", v.to_string().as_bytes(), &[]);
}

impl Broker {
    fn handle(&self, mut s: TcpStream) {
        let _ = s.set_read_timeout(Some(Duration::from_secs(120)));
        let req = match read_req(&mut s, self.cfg.max_body_mb << 20) {
            Ok(r) => r,
            Err(e) => return json_resp(&mut s, 400, &json!({"error": e.to_string()})),
        };
        if req.path == "/v1/health" {
            return json_resp(&mut s, 200, &json!({"ok": true, "stopped": self.stopped()}));
        }
        let token = req.header("authorization").and_then(|v| v.strip_prefix("Bearer ")).unwrap_or("").trim().to_string();
        let Some(client) = self.client(&token).cloned() else {
            self.log(json!({"client": null, "method": req.method, "path": strip_query(&req.path), "decision": "refused", "reason": "no or unknown client token"}));
            return json_resp(&mut s, 401, &json!({"error": "unknown client token"}));
        };
        let job = req.header("x-throng-job").unwrap_or("").chars().take(64).collect::<String>();
        if self.stopped() {
            self.log(json!({"client": client.name, "job": job, "method": req.method, "path": strip_query(&req.path), "decision": "refused", "reason": "emergency stop"}));
            return json_resp(&mut s, 503, &json!({"error": "emergency stop: the broker is disabled"}));
        }
        if req.path.starts_with("/git/") {
            return self.git(&mut s, &client, &job, &req);
        }
        let (service, scope) = match req.path.as_str() {
            "/v1/github" => ("github", "github"),
            "/v1/github/graphql" => ("github.graphql", "github"),
            "/v1/vercel" => ("vercel", "vercel"),
            "/v1/vercel/rollback" => ("vercel.rollback", "vercel"),
            "/v1/gmail/send" => ("gmail.send", "gmail.send"),
            "/v1/gmail/search" | "/v1/gmail/get" | "/v1/gmail/modify" => ("gmail.read", "gmail.read"),
            "/v1/vault/put" | "/v1/vault/get" | "/v1/vault/list" => ("vault", "vault"),
            _ => return json_resp(&mut s, 404, &json!({"error": "no such endpoint"})),
        };
        if !client.scopes.iter().any(|x| x == scope) {
            self.log(json!({"client": client.name, "job": job, "service": service, "decision": "refused", "reason": format!("client lacks scope {scope}")}));
            return json_resp(&mut s, 403, &json!({"error": format!("this client lacks scope {scope}")}));
        }
        let body: Value = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
        let op = req.path.rsplit('/').next().unwrap_or("");
        let r = match req.path.as_str() {
            "/v1/github" => self.github(&body),
            "/v1/github/graphql" => self.graphql(&body),
            "/v1/vercel" => self.vercel(&body),
            "/v1/vercel/rollback" => self.vercel_rollback(&body),
            p if p.starts_with("/v1/gmail/") => self.gmail(op, &body),
            _ => self.vault(&client.name, op, &body).map(|v| (200, v, json!({"decision": "allowed", "name": body["name"]}))),
        };
        match r {
            Ok((code, v, mut meta)) => {
                meta["client"] = json!(client.name);
                meta["job"] = json!(job);
                meta["service"] = json!(service);
                meta["method"] = body["method"].clone();
                meta["path"] = json!(body["path"].as_str().map(strip_query));
                meta["status"] = json!(code);
                self.log(meta);
                json_resp(&mut s, 200, &json!({"status": code, "body": v}));
            }
            Err(e) => {
                self.log(json!({"client": client.name, "job": job, "service": service, "decision": "error", "reason": e.to_string()}));
                json_resp(&mut s, 502, &json!({"error": e.to_string()}));
            }
        }
    }

    /// git smart HTTP to github.com with the token injected.
    fn git(&self, s: &mut TcpStream, client: &Client, job: &str, req: &Req) {
        if !client.scopes.iter().any(|x| x == "git") {
            return json_resp(s, 403, &json!({"error": "this client lacks scope git"}));
        }
        let rest = req.path.trim_start_matches("/git/");
        let re = Regex::new(r"^github\.com/([A-Za-z0-9_.-]+)/([A-Za-z0-9_.-]+?)(?:\.git)?/(info/refs\?service=git-(?:upload|receive)-pack|git-upload-pack|git-receive-pack)$").unwrap();
        let Some(c) = re.captures(rest) else { return json_resp(s, 404, &json!({"error": "only github.com/<owner>/<repo>.git smart HTTP is proxied"})) };
        let (owner, repo, op) = (c[1].to_string(), c[2].to_string(), c[3].to_string());
        let mut updates = vec![];
        let tok = match self.secret("GITHUB_TOKEN") {
            Ok(t) => t.to_string(),
            Err(e) => return json_resp(s, 502, &json!({"error": e.to_string()})),
        };
        use base64::Engine;
        let basic = base64::engine::general_purpose::STANDARD.encode(format!("x-access-token:{tok}"));
        let def = if op == "git-receive-pack" { self.default_branch(&owner, &repo).ok() } else { None };
        if op == "git-receive-pack" {
            updates = receive_pack_commands(&req.body);
            if let Some(d) = &def {
                for (_, new, r) in &updates {
                    if r == &format!("refs/heads/{d}") && new == ZERO {
                        let why = format!("deleting the default branch {d} of {owner}/{repo} is refused");
                        self.log(json!({"client": client.name, "job": job, "service": "git", "method": "push", "path": format!("{owner}/{repo}"), "decision": "refused", "reason": why}));
                        return json_resp(s, 403, &json!({"error": why}));
                    }
                }
            }
        }
        let mut h = vec![("Authorization".to_string(), format!("Basic {basic}"))];
        for k in ["content-type", "accept", "git-protocol", "content-encoding"] {
            if let Some(v) = req.header(k) {
                h.push((k.to_string(), v.to_string()));
            }
        }
        let url = format!("https://github.com/{owner}/{repo}.git/{op}");
        let body = if req.method == "POST" { Some(req.body.as_slice()) } else { None };
        match fetch(&req.method, &url, &h, body) {
            Ok((code, hs, out)) => {
                let mut reverted = vec![];
                if op == "git-receive-pack" && code == 200 {
                    if let Some(d) = &def {
                        for (old, new, r) in &updates {
                            if r == &format!("refs/heads/{d}") && old != ZERO {
                                if let Some(why) = self.ensure_fast_forward(&owner, &repo, d, old, new) {
                                    reverted.push(why);
                                }
                            }
                        }
                    }
                }
                self.log(json!({"client": client.name, "job": job, "service": "git", "method": if op.contains("receive") { "push" } else { "fetch" }, "path": format!("{owner}/{repo}"), "status": code,
                    "refs": updates.iter().map(|(o, n, r)| format!("{r} {}..{}", &o[..7], &n[..7])).collect::<Vec<_>>(), "decision": if reverted.is_empty() { "allowed" } else { "reverted" }, "reason": reverted.join("; ")}));
                let ct = hs.iter().find(|(k, _)| k == "content-type").map(|(_, v)| v.clone()).unwrap_or_else(|| "application/octet-stream".into());
                respond(s, code, &ct, &out, &[("Cache-Control".into(), "no-cache".into())]);
            }
            Err(e) => json_resp(s, 502, &json!({"error": e.to_string()})),
        }
    }

    /// After a push moved the default branch: if it was not a fast-forward,
    /// put the branch back where it was. Some(reason) when reverted.
    fn ensure_fast_forward(&self, owner: &str, repo: &str, branch: &str, old: &str, new: &str) -> Option<String> {
        let h = self.gh_headers().ok()?;
        let (code, _, out) = fetch("GET", &format!("{}/repos/{owner}/{repo}/compare/{old}...{new}", self.cfg.github_api), &h, None).ok()?;
        let v: Value = serde_json::from_slice(&out).unwrap_or(Value::Null);
        let st = v["status"].as_str().unwrap_or("");
        if code == 200 && (st == "ahead" || st == "identical") {
            return None;
        }
        let body = json!({"sha": old, "force": true});
        let _ = fetch("PATCH", &format!("{}/repos/{owner}/{repo}/git/refs/heads/{branch}", self.cfg.github_api), &h, Some(body.to_string().as_bytes()));
        Some(format!("non-fast-forward push to the default branch {branch} ({st}) reverted to {}", &old[..7]))
    }
}

fn strip_query(p: &str) -> String {
    p.split('?').next().unwrap_or("").to_string()
}

/// Serves until the process is killed. Addresses that cannot be bound yet
/// (the toolbox bridge comes up with the first container) are retried.
pub fn serve(dir: &Path) -> Result<()> {
    let b = Arc::new(Broker::open(dir)?);
    let mut handles = vec![];
    for addr in b.cfg.listen.clone() {
        let b = b.clone();
        handles.push(std::thread::spawn(move || loop {
            match TcpListener::bind(&addr) {
                Ok(l) => {
                    eprintln!("throng broker: listening on {addr}");
                    for s in l.incoming().flatten() {
                        let b = b.clone();
                        std::thread::spawn(move || b.handle(s));
                    }
                }
                Err(e) => {
                    eprintln!("throng broker: {addr}: {e}; retrying in 15 s");
                    std::thread::sleep(Duration::from_secs(15));
                }
            }
        }));
    }
    for h in handles {
        let _ = h.join();
    }
    Ok(())
}

/// A local client of the broker (the executor's built-in effectors use it):
/// plain HTTP to a loopback address, bearer token from a file.
pub fn call(base: &str, token_file: &Path, path: &str, job: &str, body: &Value) -> Result<Value> {
    let addr = base.trim_start_matches("http://").trim_end_matches('/');
    let host = addr.split(':').next().unwrap_or("");
    if !(host == "127.0.0.1" || host == "localhost" || host.starts_with("10.") || host.starts_with("192.168.")) {
        bail!("the broker is reached on a local address only");
    }
    let token = fs::read_to_string(token_file).with_context(|| format!("broker token {}", token_file.display()))?;
    let b = body.to_string();
    let mut s = TcpStream::connect(addr).with_context(|| format!("connect to the broker at {addr}"))?;
    s.set_read_timeout(Some(Duration::from_secs(320)))?;
    let job: String = job.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').collect();
    write!(
        s,
        "POST {path} HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {}\r\nX-Throng-Job: {job}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{b}",
        token.trim(),
        b.len()
    )?;
    let mut out = String::new();
    s.read_to_string(&mut out)?;
    let (head, body) = out.split_once("\r\n\r\n").unwrap_or((&out, ""));
    let code: u16 = head.split_whitespace().nth(1).and_then(|c| c.parse().ok()).unwrap_or(0);
    let v: Value = serde_json::from_str(body).unwrap_or_else(|_| json!({"raw": body}));
    if code != 200 {
        bail!("broker HTTP {code}: {}", v["error"].as_str().unwrap_or(body));
    }
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A log written with sorted keys ("hash" in the middle, as builds without
    /// serde_json's preserve_order write it) verifies in every build.
    #[test]
    fn sorted_key_logs_verify() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("calls.jsonl");
        let body = r#"{"method":"GET","prev":"","ts":"2026-12-18T00:00:00Z","url":"https://api.github.com/x"}"#;
        let h = blake3_hex(body.as_bytes());
        let line = format!(r#"{{"hash":"{h}","method":"GET","prev":"","ts":"2026-12-18T00:00:00Z","url":"https://api.github.com/x"}}"#);
        std::fs::write(&p, format!("{line}\n")).unwrap();
        assert_eq!(verify_log(&p).unwrap(), 1);
    }

    #[test]
    fn github_rules_keep_ownership_and_default_branches() {
        let mut c = Created::default();
        assert!(github_rule("DELETE", "/repos/tensorust-ai/shop", &Value::Null, &c).is_err());
        c.repos.push("tensorust-ai/tmp-1".into());
        assert!(github_rule("DELETE", "/repos/tensorust-ai/tmp-1", &Value::Null, &c).is_ok());
        assert!(github_rule("POST", "/repos/a/b/transfer", &Value::Null, &c).is_err());
        assert!(github_rule("DELETE", "/orgs/tensorust-ai", &Value::Null, &c).is_err());
        assert!(github_rule("POST", "/orgs/tensorust-ai/repos", &json!({"name": "x"}), &c).is_ok());
        assert!(graphql_rule("mutation { deleteRepository(input:{}) { clientMutationId } }").is_err());
        assert!(graphql_rule("query { viewer { login } }").is_ok());
    }

    #[test]
    fn vercel_rules_protect_dns_domains_and_projects() {
        let mut c = Created::default();
        assert!(vercel_rule("POST", "/v2/domains/tensorust.com/records", &json!({"name": "x.feed", "type": "TXT"}), &c).is_err());
        assert!(vercel_rule("POST", "/v2/domains/tensorust.com/records", &json!({"name": "", "type": "TXT"}), &c).is_ok());
        assert!(vercel_rule("DELETE", "/v2/domains/records/rec_1", &Value::Null, &c).is_err());
        c.dns_records.push("rec_1".into());
        assert!(vercel_rule("DELETE", "/v2/domains/records/rec_1", &Value::Null, &c).is_ok());
        assert!(vercel_rule("DELETE", "/v9/projects/shop", &Value::Null, &c).is_err());
        c.projects.push("tmp".into());
        assert!(vercel_rule("DELETE", "/v9/projects/tmp", &Value::Null, &c).is_ok());
        assert!(vercel_rule("DELETE", "/v6/domains/tensorust.com", &Value::Null, &c).is_err());
        assert_eq!(vercel_rule("POST", "/v13/deployments", &json!({"name": "shop", "target": "production"}), &c), Ok(VercelNeed::ProductionDeploy("shop".into())));
        assert_eq!(vercel_rule("POST", "/v13/deployments", &json!({"name": "shop"}), &c), Ok(VercelNeed::Plain));
    }

    #[test]
    fn receive_pack_commands_are_parsed() {
        let a = "a".repeat(40);
        let b = "b".repeat(40);
        let line = format!("{a} {b} refs/heads/main\0report-status\n");
        let pkt = format!("{:04x}{line}0000PACK", line.len() + 4);
        assert_eq!(receive_pack_commands(pkt.as_bytes()), vec![(a, b, "refs/heads/main".to_string())]);
    }

    #[test]
    fn vault_seals_and_detects_tampering() {
        let k = [7u8; 32];
        let v = seal(&k, b"{\"password\":\"x\"}").unwrap();
        assert_eq!(open_sealed(&k, &v).unwrap(), b"{\"password\":\"x\"}");
        assert!(!v.to_string().contains("password"));
        let mut t = v.clone();
        t["m"] = json!("00");
        assert!(open_sealed(&k, &t).is_err());
    }

    #[test]
    fn clients_are_stored_hashed_with_known_scopes() {
        let d = tempfile::tempdir().unwrap();
        let t = add_client(d.path(), "agent", &["github".into(), "vault".into()]).unwrap();
        let text = fs::read_to_string(d.path().join("clients.json")).unwrap();
        assert!(!text.contains(&t));
        assert!(add_client(d.path(), "x", &["root".into()]).is_err());
        let b = Broker::open(d.path()).unwrap();
        assert_eq!(b.client(&t).unwrap().name, "agent");
        assert!(b.client("thb_wrong").is_none());
    }
}
