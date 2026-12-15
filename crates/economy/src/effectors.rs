//! Built-in effectors: the tools that perform an outward side effect after
//! the policy gate cleared the exact action (see [`crate::executor`]).
//!
//! They are named in `executor.effectors` with a `builtin:` value:
//!
//! | key | value | what it does |
//! |---|---|---|
//! | `send_message:email` | `builtin:email` | one plain-text email through Resend, from the configured sender on a verified domain, with a one-click opt-out link (and `List-Unsubscribe` headers) served by the router's gateway |
//! | `publish_listing:x402` | `builtin:x402-listing` | sets the cleared price on the strategy's gateway routes (so the gateway quotes it in its 402 terms and its discovery documents) and registers the origin with x402 discovery directories (x402scan, SIWX-signed by a dedicated listing key) |
//! | `set_price:x402` | `builtin:x402-price` | sets the cleared price on one of the strategy's routes |
//!
//! An effector gets only what the gate cleared (`{"job","strategy","action"}`)
//! and checks it again on its own terms (a price above zero, one recipient,
//! no opted-out recipient, a sender on an allowed domain, a route of the
//! same strategy). It never pays: a directory that asks for payment is
//! skipped and reported.

use crate::http::Secret;
use crate::policy::{Action, Channel};
use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Email through Resend.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EmailCfg {
    /// Sender, e.g. `Tensorust LLC <hello@auth.tensorust.com>`. Its name
    /// must contain the policy identity; its domain must be in `from_domains`.
    pub from: String,
    /// Domains verified with the provider that mail may come from.
    pub from_domains: Vec<String>,
    /// Optional Reply-To address.
    pub reply_to: String,
    /// Env var with the provider's API key (from the node's env file).
    pub api_key_env: String,
    pub api_url: String,
    /// Subject when the body does not start with a `Subject:` line.
    pub subject: String,
    /// The opt-out link key shared with the router's gateway.
    pub optout_key_file: PathBuf,
    /// `builtin:gmail`: the sender as the Gmail mailbox sends it, e.g.
    /// `Tensorust LLC <mattbusel@tensorust.com>` (sent through the broker).
    pub gmail_from: String,
}

/// The credential broker as the executor reaches it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BrokerClientCfg {
    pub url: String,
    pub token_file: PathBuf,
}

impl Default for BrokerClientCfg {
    fn default() -> Self {
        BrokerClientCfg { url: "http://127.0.0.1:7790".into(), token_file: PathBuf::from("/etc/throng-economy/broker.token") }
    }
}

/// `builtin:browser-signup` (create_account): the documented registration
/// workflow. It registers as the policy identity with honest details only.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SignupCfg {
    /// The mailbox the broker reads; sign-ups use a plus address of it
    /// (`user+<platform>@domain`) so verification mail can be found.
    pub mailbox: String,
    /// The person named on accounts that need one (the company's officer).
    pub contact_name: String,
    /// Seconds to wait for a verification email.
    pub verify_wait_s: u64,
}

impl Default for SignupCfg {
    fn default() -> Self {
        SignupCfg { mailbox: String::new(), contact_name: String::new(), verify_wait_s: 240 }
    }
}

impl Default for EmailCfg {
    fn default() -> Self {
        EmailCfg {
            from: String::new(),
            from_domains: vec![],
            reply_to: String::new(),
            api_key_env: "RESEND_API_KEY".into(),
            api_url: "https://api.resend.com/emails".into(),
            subject: String::new(),
            optout_key_file: PathBuf::from("/etc/throng/optout.key"),
            gmail_from: String::new(),
        }
    }
}

/// x402 listings.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ListingCfg {
    /// Discovery directories to register the gateway's origin with:
    /// `x402scan`.
    pub directories: Vec<String>,
    pub x402scan_url: String,
    /// The dedicated key that signs directory registrations (SIWX). Created
    /// in the node's home on first use; never the payout wallet's key.
    pub key_file: Option<PathBuf>,
}

impl Default for ListingCfg {
    fn default() -> Self {
        ListingCfg { directories: vec!["x402scan".into()], x402scan_url: "https://www.x402scan.com".into(), key_file: None }
    }
}

/// (status, response headers lowercased, body).
pub type Reply = (u16, Vec<(String, String)>, String);

/// Outbound HTTPS for effectors (the connectors' HTTP stays read-only).
pub trait Net {
    /// POST JSON; (status, response headers lowercased, body).
    fn post(&self, url: &str, headers: &[(String, Secret)], body: &str) -> Result<Reply>;
}

/// `curl`, configured on stdin so keys never appear in a process list.
pub struct CurlNet;

fn q(s: &str) -> Result<String> {
    if s.contains(['\n', '\r']) {
        bail!("newline in a request field");
    }
    Ok(format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\"")))
}

impl Net for CurlNet {
    fn post(&self, url: &str, headers: &[(String, Secret)], body: &str) -> Result<Reply> {
        if !url.starts_with("https://") {
            bail!("effectors only call https URLs");
        }
        let dir = tempfile_dir()?;
        let hdr = dir.join("h");
        let mut cfg = format!(
            "url = {}\nproto = \"=https\"\nmax-time = 60\nrequest = \"POST\"\nuser-agent = {}\nwrite-out = \"\\n%{{http_code}}\"\ndump-header = {}\nheader = \"Content-Type: application/json\"\n",
            q(url)?,
            q(crate::http::USER_AGENT)?,
            q(&hdr.to_string_lossy())?
        );
        for (k, v) in headers {
            cfg.push_str(&format!("header = {}\n", q(&format!("{k}: {}", v.expose()))?));
        }
        cfg.push_str(&format!("data-binary = {}\n", q(body)?));
        let mut child = Command::new(std::env::var("THRONG_ECONOMY_CURL").unwrap_or_else(|_| "curl".into()))
            .args(["-sS", "-K", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context("run curl")?;
        child.stdin.take().unwrap().write_all(cfg.as_bytes())?;
        let out = child.wait_with_output()?;
        let headers = std::fs::read_to_string(&hdr).unwrap_or_default();
        let _ = std::fs::remove_dir_all(&dir);
        let mut b = out.stdout;
        let nl = b.iter().rposition(|&c| c == b'\n').ok_or_else(|| anyhow!("request failed: {}", String::from_utf8_lossy(&out.stderr).trim()))?;
        let code: u16 = std::str::from_utf8(&b[nl + 1..]).ok().and_then(|s| s.trim().parse().ok()).unwrap_or(0);
        b.truncate(nl);
        if code == 0 {
            bail!("request failed: {}", String::from_utf8_lossy(&out.stderr).trim());
        }
        let hs = headers.lines().filter_map(|l| l.split_once(':')).map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string())).collect();
        Ok((code, hs, String::from_utf8_lossy(&b).into_owned()))
    }
}

fn tempfile_dir() -> Result<PathBuf> {
    let mut r = [0u8; 8];
    let _ = getrandom::getrandom(&mut r);
    let d = std::env::temp_dir().join(format!("throng-effector-{}-{}", std::process::id(), r.iter().map(|b| format!("{b:02x}")).collect::<String>()));
    std::fs::create_dir_all(&d)?;
    Ok(d)
}

/// Everything a built-in effector may touch.
pub struct Builtins<'a> {
    pub home: &'a Path,
    pub cfg: &'a crate::executor::ExecutorCfg,
    pub net: &'a dyn Net,
}

impl Builtins<'_> {
    /// Run `builtin:<name>` on the gate's input; Ok(output line).
    pub fn run(&self, name: &str, input: &Value) -> std::result::Result<String, String> {
        let action: Action = serde_json::from_value(input["action"].clone()).map_err(|e| format!("not an action: {e}"))?;
        let strategy = input["strategy"].as_str();
        let job = input["job"].as_str().unwrap_or("");
        let r = match name {
            "email" => self.email(job, &action),
            "gmail" => self.gmail(job, &action),
            "browser-signup" => self.signup(job, &action, input.get("plan")),
            "usdc-base" => self.usdc(job, &action, input.get("plan")),
            "x402-listing" => self.listing(strategy, &action),
            "x402-price" => self.price(strategy, &action),
            n => Err(anyhow!("no built-in effector {n:?} (email, gmail, browser-signup, x402-listing, x402-price)")),
        };
        r.map_err(|e| format!("{e:#}"))
    }

    // ------------------------------------------------------------ email

    fn email(&self, job: &str, a: &Action) -> Result<String> {
        let Action::SendMessage { channel, to, body, as_identity, .. } = a else { bail!("builtin:email sends send_message actions only") };
        if *channel != Channel::Email {
            bail!("builtin:email sends email only");
        }
        let [rcpt] = to.as_slice() else { bail!("one recipient per message") };
        let rcpt = rcpt.trim().to_ascii_lowercase();
        if !valid_email(&rcpt) {
            bail!("recipient {rcpt:?} is not an email address");
        }
        let e = &self.cfg.email;
        let from_addr = e.from.rsplit_once('<').map(|(_, r)| r.trim_end_matches('>').trim()).unwrap_or(e.from.trim()).to_ascii_lowercase();
        let from_domain = from_addr.rsplit_once('@').map(|(_, d)| d.to_string()).unwrap_or_default();
        if e.from.trim().is_empty() || !valid_email(&from_addr) || !e.from_domains.iter().any(|d| d.eq_ignore_ascii_case(&from_domain)) {
            bail!("executor.email.from must be an address on one of executor.email.from_domains (a domain verified with the provider)");
        }
        if as_identity.trim().is_empty() || !e.from.to_ascii_lowercase().contains(&as_identity.trim().to_ascii_lowercase()) {
            bail!("the sender name must be the identity the message was cleared as ({as_identity})");
        }
        // checked again here: an opt-out is permanent
        let contacts = crate::actions::Contacts::load(self.home).map_err(|e| anyhow!("contacts: {e}"))?;
        if contacts.0.get(&rcpt).is_some_and(|c| c.opted_out) {
            bail!("{rcpt} opted out");
        }
        let key = Secret::from_env(&e.api_key_env).ok_or_else(|| anyhow!("{} is not set in the node's env file", e.api_key_env))?;
        let link = self.optout_link(&rcpt)?;
        let (subject, text) = split_subject(body, if e.subject.is_empty() { format!("A note from {as_identity}") } else { e.subject.clone() });
        let text = format!("{}\n\nOne-click opt-out: {link}\n", text.trim_end());
        let mut msg = json!({
            "from": e.from, "to": [rcpt], "subject": subject, "text": text,
            "headers": {"List-Unsubscribe": format!("<{link}>"), "List-Unsubscribe-Post": "List-Unsubscribe=One-Click"},
        });
        if !e.reply_to.trim().is_empty() {
            msg["reply_to"] = json!(e.reply_to.trim());
        }
        let headers = vec![("Authorization".to_string(), Secret::new(&format!("Bearer {}", key.expose()))), ("Idempotency-Key".to_string(), Secret::new(&format!("throng-{job}")))];
        let (code, _, resp) = self.net.post(&e.api_url, &headers, &msg.to_string())?;
        let v: Value = serde_json::from_str(&resp).unwrap_or(Value::Null);
        if (200..300).contains(&code) {
            Ok(json!({"ok": true, "provider": "resend", "id": v["id"], "to": rcpt}).to_string())
        } else {
            bail!("email provider HTTP {code}: {}", v["message"].as_str().unwrap_or(&resp).chars().take(200).collect::<String>())
        }
    }

    /// `builtin:gmail`: the same message rules as `builtin:email`, sent from
    /// the Gmail mailbox through the credential broker (scope `gmail.send`,
    /// which only the executor holds).
    fn gmail(&self, job: &str, a: &Action) -> Result<String> {
        let Action::SendMessage { channel, to, body, as_identity, .. } = a else { bail!("builtin:gmail sends send_message actions only") };
        if *channel != Channel::Email {
            bail!("builtin:gmail sends email only");
        }
        let [rcpt] = to.as_slice() else { bail!("one recipient per message") };
        let rcpt = rcpt.trim().to_ascii_lowercase();
        if !valid_email(&rcpt) {
            bail!("recipient {rcpt:?} is not an email address");
        }
        let e = &self.cfg.email;
        if e.gmail_from.trim().is_empty() {
            bail!("executor.email.gmail_from is not set");
        }
        if as_identity.trim().is_empty() || !e.gmail_from.to_ascii_lowercase().contains(&as_identity.trim().to_ascii_lowercase()) {
            bail!("the sender name must be the identity the message was cleared as ({as_identity})");
        }
        let contacts = crate::actions::Contacts::load(self.home).map_err(|e| anyhow!("contacts: {e}"))?;
        if contacts.0.get(&rcpt).is_some_and(|c| c.opted_out) {
            bail!("{rcpt} opted out");
        }
        let link = self.optout_link(&rcpt)?;
        let (subject, text) = split_subject(body, if e.subject.is_empty() { format!("A note from {as_identity}") } else { e.subject.clone() });
        let text = format!("{}\n\nOne-click opt-out: {link}\n", text.trim_end());
        let req =
            json!({"to": rcpt, "from": e.gmail_from, "subject": subject, "text": text, "headers": {"List-Unsubscribe": format!("<{link}>"), "List-Unsubscribe-Post": "List-Unsubscribe=One-Click"}});
        let b = &self.cfg.broker;
        let v = crate::broker::call(&b.url, &b.token_file, "/v1/gmail/send", job, &req)?;
        if v["status"].as_u64().is_some_and(|c| (200..300).contains(&c)) {
            Ok(json!({"ok": true, "provider": "gmail", "id": v["body"]["id"], "to": rcpt}).to_string())
        } else {
            bail!("gmail HTTP {}: {}", v["status"], v["body"]["error"].as_str().unwrap_or("?"))
        }
    }

    /// `builtin:browser-signup`: registers the company on a platform with a
    /// headless browser in the toolbox, following the agent's `plan`
    /// (`signup_url`, `steps`; `{email}`, `{password}`, `{company}`,
    /// `{name}`, `{address}` are filled in here, from the policy identity
    /// and a fresh password), then confirms the account from the
    /// verification email (read through the broker), and keeps the
    /// credentials in the broker's vault (`account:<platform>`), never in
    /// a file or a log. A CAPTCHA, phone or ID check, or a payment card stops
    /// it with an owner request; it never works around one.
    fn signup(&self, job: &str, a: &Action, plan: Option<&Value>) -> Result<String> {
        let Action::CreateAccount { platform } = a else { bail!("builtin:browser-signup performs create_account only") };
        let tb = &self.cfg.toolbox;
        if !tb.enabled {
            bail!("the toolbox (headless browser) is not enabled");
        }
        let sc = &self.cfg.signup;
        let plan = plan.ok_or_else(|| anyhow!("no plan: the preparing agent must give signup_url and steps in a ```plan block"))?;
        let url = plan["signup_url"].as_str().unwrap_or("");
        if !url.starts_with("https://") {
            bail!("plan.signup_url must be an https URL");
        }
        let slug: String = platform.to_ascii_lowercase().chars().filter(|c| c.is_ascii_alphanumeric()).take(24).collect();
        let (user, domain) = sc.mailbox.split_once('@').ok_or_else(|| anyhow!("executor.signup.mailbox is not set"))?;
        let email = format!("{user}+{slug}@{domain}");
        let mut pw = [0u8; 18];
        getrandom::getrandom(&mut pw).map_err(|e| anyhow!("random: {e}"))?;
        use base64::Engine;
        let password = format!("T{}9!", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(pw));
        let identity = self.cfg_identity();
        let fill = |v: &str| v.replace("{email}", &email).replace("{password}", &password).replace("{company}", &identity.0).replace("{name}", &sc.contact_name).replace("{address}", &identity.1);
        let steps: Vec<Value> = plan["steps"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .map(|mut s| {
                if let Some(o) = s.as_object_mut() {
                    for (_, v) in o.iter_mut() {
                        if let Some(t) = v.as_str() {
                            *v = json!(fill(t));
                        }
                    }
                }
                s
            })
            .collect();
        let b = &self.cfg.broker;
        // the credentials go to the vault before the form is sent, so an account is never orphaned
        crate::broker::call(
            &b.url,
            &b.token_file,
            "/v1/vault/put",
            job,
            &json!({"name": format!("account:{slug}"), "value": {"platform": platform, "email": email, "password": password, "signup_url": url, "state": "registering", "job": job}}),
        )?;
        let data = tb.data_for(&format!("signup-{slug}"));
        let _ = std::fs::create_dir_all(&data);
        crate::toolbox::chown_for_container(tb, &data);
        let req = json!({"url": url, "steps": steps, "storage_state": "/data/state.json", "detect_human_steps": true, "text_chars": 4000});
        let r = self.browse(&req, &data)?;
        if let Some(n) = r.get("needs_owner").filter(|n| n.is_object()) {
            return Err(anyhow!(
                "needs_owner {}",
                json!({"ok": false, "needs_owner": {"kind": n["kind"], "detail": n["detail"], "needed": format!("finish the {platform} sign-up step by hand (credentials in the broker vault as account:{slug})")}})
            ));
        }
        if r["ok"] != true {
            bail!("sign-up on {platform} failed: {}", r["error"].as_str().unwrap_or("?").chars().take(300).collect::<String>());
        }
        // verification email
        let mut verified = Value::Null;
        let t0 = std::time::Instant::now();
        while t0.elapsed().as_secs() < sc.verify_wait_s {
            std::thread::sleep(std::time::Duration::from_secs(15));
            let found = crate::broker::call(&b.url, &b.token_file, "/v1/gmail/search", job, &json!({"q": format!("to:{email} newer_than:1d"), "max": 5}))?;
            let Some(m) = found["body"]["messages"].as_array().and_then(|a| a.first().cloned()) else { continue };
            let full = crate::broker::call(&b.url, &b.token_file, "/v1/gmail/get", job, &json!({"id": m["id"]}))?;
            let text = full["body"]["text"].as_str().unwrap_or("");
            let link = regex::Regex::new(r#"https://[^\s"'<>)\]]+"#).unwrap().find_iter(text).map(|x| x.as_str().to_string()).find(|l| {
                let l = l.to_ascii_lowercase();
                ["verif", "confirm", "activat", "validate"].iter().any(|k| l.contains(k))
            });
            match link {
                Some(l) => {
                    let v = self.browse(&json!({"url": l, "storage_state": "/data/state.json", "text_chars": 2000}), &data)?;
                    verified = json!({"link_host": l.split('/').nth(2), "status": v["status"], "ok": v["ok"]});
                }
                None => verified = json!({"email": m["subject"], "link": null}),
            }
            break;
        }
        crate::broker::call(
            &b.url,
            &b.token_file,
            "/v1/vault/put",
            job,
            &json!({"name": format!("account:{slug}"), "value": {"platform": platform, "email": email, "password": password, "signup_url": url, "state": if verified.is_null() { "registered, no verification email yet" } else { "registered" }, "verification": verified, "job": job}}),
        )?;
        Ok(json!({"ok": true, "platform": platform, "email": email, "vault": format!("account:{slug}"), "landed": r["url"], "verification": verified}).to_string())
    }

    /// `builtin:usdc-base`: a `spend` on `base` from the node's operations
    /// wallet (see [`crate::spend`]), gasless. The plan names either an
    /// x402-priced API to pay (`x402_url`, optional `method` and `body`), or
    /// a destination address (`to`) for a plain USDC payment.
    fn usdc(&self, job: &str, a: &Action, plan: Option<&Value>) -> Result<String> {
        let Action::Spend { platform, usd, .. } = a else { bail!("builtin:usdc-base performs spend actions only") };
        if !platform.eq_ignore_ascii_case("base") && !platform.eq_ignore_ascii_case("x402") {
            bail!("builtin:usdc-base spends USDC on Base (platform base or x402)");
        }
        let plan = plan.ok_or_else(|| anyhow!("no plan: name x402_url (an x402 API to pay) or to (an address on Base)"))?;
        let i = crate::spend::Instrument { cfg: &self.cfg.spend, net: self.net };
        if let Some(url) = plan["x402_url"].as_str() {
            if !url.starts_with("https://") {
                bail!("x402_url must be https");
            }
            let (code, body, receipt) = i.x402_pay(plan["method"].as_str().unwrap_or("GET"), url, plan["body"].as_str(), *usd, job)?;
            let p = self.home.join("artifacts").join(job).join("x402-response.txt");
            let _ = crate::util::write_atomic(&p, body.as_bytes());
            return Ok(json!({"ok": (200..300).contains(&code), "status": code, "paid": !receipt.is_empty(), "response": format!("artifacts/{job}/x402-response.txt")}).to_string());
        }
        let to = plan["to"].as_str().ok_or_else(|| anyhow!("the plan must name x402_url or to"))?;
        let tx = i.transfer(to, *usd, job)?;
        Ok(json!({"ok": true, "tx": tx, "to": to, "usd": usd}).to_string())
    }

    fn cfg_identity(&self) -> (String, String) {
        crate::config::Config::load(self.home).map(|c| (c.policy.identity.clone(), c.policy.postal_address.clone())).unwrap_or_default()
    }

    /// `throng-browse` in the toolbox with this sign-up's data directory.
    fn browse(&self, req: &Value, data: &Path) -> Result<Value> {
        let tb = &self.cfg.toolbox;
        let run = crate::toolbox::Run { mounts: vec![(data.to_path_buf(), "/data".into(), false)], interactive: true, ..Default::default() };
        let mut c = Command::new(&tb.engine);
        c.args(tb.args(&run, "exec throng-browse"));
        let (code, out, err) = crate::capabilities::run_with_timeout(c, Some(req.to_string().as_bytes()), std::time::Duration::from_secs(180)).map_err(|e| anyhow!("browser: {e}"))?;
        let line = out.lines().rev().find(|l| l.trim_start().starts_with('{')).unwrap_or("");
        serde_json::from_str(line).map_err(|_| anyhow!("browser exit {code}: {}", err.chars().take(300).collect::<String>()))
    }

    /// The one-click link the router's gateway serves (`/_optout`).
    pub fn optout_link(&self, rcpt: &str) -> Result<String> {
        let base = self.cfg.public_base_url.trim().trim_end_matches('/');
        if !base.starts_with("https://") {
            bail!("an opt-out link needs executor.public_base_url (the gateway's public origin)");
        }
        let hex = std::fs::read_to_string(&self.cfg.email.optout_key_file).with_context(|| format!("opt-out key {}", self.cfg.email.optout_key_file.display()))?;
        let key = hex32(hex.trim()).ok_or_else(|| anyhow!("opt-out key {} is not 64 hex chars", self.cfg.email.optout_key_file.display()))?;
        Ok(format!("{base}/_optout?r={}&t={}", pct(rcpt), optout_token(&key, rcpt)))
    }

    // ------------------------------------------------------------ x402

    fn listing(&self, strategy: Option<&str>, a: &Action) -> Result<String> {
        let Action::PublishListing { platform, title, body, price_usd } = a else { bail!("builtin:x402-listing publishes publish_listing actions only") };
        if !platform.eq_ignore_ascii_case("x402") {
            bail!("builtin:x402-listing lists on x402 only");
        }
        let price = price_usd.filter(|p| price_ok(*p)).ok_or_else(|| anyhow!("a listing needs a price above zero"))?;
        let strategy = strategy.ok_or_else(|| anyhow!("a listing belongs to a strategy"))?;
        let names = self.set_routes(strategy, None, price, Some((title, body)))?;
        let mut out = vec![format!("price ${price} set on {}", names.iter().map(|n| format!("/{n}/")).collect::<Vec<_>>().join(", "))];
        let origin = self.cfg.public_base_url.trim().trim_end_matches('/').to_string();
        let mut ok = 0;
        let mut failed = vec![];
        for d in &self.cfg.listing.directories {
            match d.as_str() {
                "x402scan" => match self.x402scan(&origin) {
                    Ok(s) => {
                        ok += 1;
                        out.push(format!("x402scan: {s}"));
                    }
                    Err(e) => failed.push(format!("x402scan: {e:#}")),
                },
                other => failed.push(format!("{other}: not a supported directory")),
            }
        }
        if ok == 0 && !self.cfg.listing.directories.is_empty() {
            bail!("price set, but no directory accepted the listing: {}", failed.join("; "));
        }
        out.extend(failed);
        Ok(out.join("; "))
    }

    fn price(&self, strategy: Option<&str>, a: &Action) -> Result<String> {
        let Action::SetPrice { platform, item, price_usd } = a else { bail!("builtin:x402-price sets set_price actions only") };
        if !platform.eq_ignore_ascii_case("x402") {
            bail!("builtin:x402-price prices x402 routes only");
        }
        if !price_ok(*price_usd) {
            bail!("a price must be above zero");
        }
        let strategy = strategy.ok_or_else(|| anyhow!("a price belongs to a strategy"))?;
        let names = self.set_routes(strategy, Some(item.trim_matches('/')), *price_usd, None)?;
        Ok(format!("price ${price_usd} set on /{}/", names.join("/, /")))
    }

    /// Set the price (and listing text) on the strategy's routes in the
    /// gateway's file; only routes that strategy exposed.
    fn set_routes(&self, strategy: &str, only: Option<&str>, price: f64, text: Option<(&String, &String)>) -> Result<Vec<String>> {
        let path = &self.cfg.services_file;
        let mut file: Value = std::fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_else(|| json!({"services": {}}));
        let owners = crate::executor::route_owners(self.home);
        let mut names = vec![];
        if let Some(map) = file["services"].as_object_mut() {
            for (name, r) in map.iter_mut() {
                let owner = r["strategy"].as_str().map(String::from).or_else(|| owners.get(name).cloned());
                if owner.as_deref() != Some(strategy) || only.is_some_and(|o| o != name) {
                    continue;
                }
                r["strategy"] = json!(strategy);
                r["price_usd"] = json!(price);
                if let Some((t, b)) = text {
                    r["title"] = json!(t.chars().take(120).collect::<String>());
                    r["description"] = json!(b.chars().take(1000).collect::<String>());
                }
                names.push(name.clone());
            }
        }
        if names.is_empty() {
            bail!("strategy {strategy} has no exposed route{} on the gateway (expose_service first)", only.map(|o| format!(" named {o}")).unwrap_or_default());
        }
        crate::util::write_atomic(path, serde_json::to_string_pretty(&file)?.as_bytes())?;
        if !self.cfg.services_owner.is_empty() {
            let _ = Command::new("chown").arg(format!("{0}:{0}", self.cfg.services_owner)).arg(path).stdin(Stdio::null()).status();
        }
        Ok(names)
    }

    fn listing_key(&self) -> Result<ListingKey> {
        let p = self.cfg.listing.key_file.clone().unwrap_or_else(|| self.home.join("listing.key"));
        ListingKey::load_or_create(&p)
    }

    /// x402scan `register-origin`: an unauthenticated POST gets a
    /// Sign-In-With-X challenge (402); the listing key signs it (EIP-191) and
    /// the POST is repeated with the signed payload. x402scan then reads the
    /// origin's discovery documents and probes each route for a 402.
    fn x402scan(&self, origin: &str) -> Result<String> {
        if !origin.starts_with("https://") {
            bail!("executor.public_base_url must be the gateway's https origin");
        }
        let url = format!("{}/api/x402/registry/register-origin", self.cfg.listing.x402scan_url.trim_end_matches('/'));
        let body = json!({"origin": origin}).to_string();
        let (code, _, resp) = self.net.post(&url, &[], &body)?;
        let (code, resp) = if code == 402 {
            let v: Value = serde_json::from_str(&resp).map_err(|_| anyhow!("x402scan 402 without JSON: {}", excerpt(&resp)))?;
            let info = v["extensions"]["sign-in-with-x"]["info"].clone();
            if info["nonce"].as_str().unwrap_or("").is_empty() || info["domain"].as_str().unwrap_or("").is_empty() {
                // a payment demand, not a sign-in: never paid
                bail!("x402scan asked for something other than a sign-in (not paid): {}", excerpt(&resp));
            }
            if !matches!(info["type"].as_str(), None | Some("") | Some("eip191")) {
                bail!("x402scan wants signature type {} (only eip191 is supported)", info["type"]);
            }
            let key = self.listing_key()?;
            let msg = siwe_message(&info, &key.address());
            let sig = key.sign_personal(msg.as_bytes())?;
            let mut payload = info.clone();
            payload["address"] = json!(key.address());
            payload["signature"] = json!(sig);
            if payload["type"].as_str().unwrap_or("").is_empty() {
                payload["type"] = json!("eip191");
            }
            use base64::Engine;
            let hdr = base64::engine::general_purpose::STANDARD.encode(payload.to_string());
            let (c, _, r) = self.net.post(&url, &[("SIGN-IN-WITH-X".into(), Secret::new(&hdr))], &body)?;
            (c, r)
        } else {
            (code, resp)
        };
        let v: Value = serde_json::from_str(&resp).unwrap_or(Value::Null);
        match code {
            200 if v["success"] != false => Ok(format!("registered {} of {} resources ({} failed)", v["registered"], v["total"], v["failed"])),
            404 => bail!("x402scan found no discovery document at {origin}"),
            422 => bail!("x402scan found no route answering a valid 402 at {origin}: {}", excerpt(&resp)),
            402 => bail!("x402scan rejected the sign-in: {}", excerpt(&resp)),
            c => bail!("x402scan HTTP {c}: {}", excerpt(&resp)),
        }
    }
}

fn excerpt(s: &str) -> String {
    s.chars().take(300).collect()
}

pub fn price_ok(p: f64) -> bool {
    p.is_finite() && p > 0.0 && (p * 1_000_000.0).round() >= 1.0 && p <= 1_000_000.0
}

fn valid_email(s: &str) -> bool {
    let Some((l, d)) = s.split_once('@') else { return false };
    !l.is_empty() && d.contains('.') && !d.starts_with('.') && !d.ends_with('.') && s.len() <= 254 && !s.contains(char::is_whitespace) && !s.contains(['<', '>', ',', ';', '"'])
}

/// `Subject: ...` as the body's first line, or the default subject.
fn split_subject(body: &str, default: String) -> (String, String) {
    let mut lines = body.splitn(2, '\n');
    let first = lines.next().unwrap_or("");
    match first.strip_prefix("Subject:").or_else(|| first.strip_prefix("subject:")) {
        Some(s) if !s.trim().is_empty() => (s.trim().chars().take(150).collect(), lines.next().unwrap_or("").trim_start_matches(['\r', '\n']).to_string()),
        _ => (default, body.to_string()),
    }
}

fn pct(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

fn hex32(h: &str) -> Option<[u8; 32]> {
    if h.len() != 64 {
        return None;
    }
    let mut k = [0u8; 32];
    for (i, b) in k.iter_mut().enumerate() {
        *b = u8::from_str_radix(&h[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(k)
}

/// Same as the router's `x402::optout_token` (shared key, same input).
pub fn optout_token(key: &[u8; 32], recipient: &str) -> String {
    blake3::keyed_hash(key, format!("optout:{}", recipient.trim().to_ascii_lowercase()).as_bytes()).to_hex()[..32].to_string()
}

// ---------------------------------------------------------------- SIWX

/// The EIP-4361 message for a Sign-In-With-X challenge (the server renders
/// the same text from the echoed fields, so the layout must match exactly).
pub fn siwe_message(info: &Value, address: &str) -> String {
    let s = |k: &str| info[k].as_str().unwrap_or("").to_string();
    let mut m = format!("{} wants you to sign in with your Ethereum account:\n{address}\n\n", s("domain"));
    if !s("statement").is_empty() {
        m.push_str(&format!("{}\n", s("statement")));
    }
    m.push('\n');
    let chain = s("chainId");
    let chain = chain.split_once(':').map(|(_, c)| c.to_string()).unwrap_or(chain);
    m.push_str(&format!("URI: {}\nVersion: {}\nChain ID: {chain}\nNonce: {}\nIssued At: {}", s("uri"), s("version"), s("nonce"), s("issuedAt")));
    for (k, label) in [("expirationTime", "Expiration Time"), ("notBefore", "Not Before"), ("requestId", "Request ID")] {
        if !s(k).is_empty() {
            m.push_str(&format!("\n{label}: {}", s(k)));
        }
    }
    if let Some(rs) = info["resources"].as_array().filter(|r| !r.is_empty()) {
        m.push_str("\nResources:");
        for r in rs {
            m.push_str(&format!("\n- {}", r.as_str().unwrap_or("")));
        }
    }
    m
}

/// The dedicated secp256k1 key that signs directory registrations. It
/// controls no funds and is never the payout wallet's key.
pub struct ListingKey(k256::ecdsa::SigningKey);

impl std::fmt::Debug for ListingKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ListingKey({})", self.address())
    }
}

pub fn keccak(b: &[u8]) -> [u8; 32] {
    use sha3::Digest;
    sha3::Keccak256::digest(b).into()
}

impl ListingKey {
    pub fn from_bytes(b: &[u8; 32]) -> Result<ListingKey> {
        Ok(ListingKey(k256::ecdsa::SigningKey::from_bytes(b.into()).map_err(|_| anyhow!("invalid listing key"))?))
    }

    /// Read the key file (64 hex chars), or create it (mode 0600) from the
    /// system's random source.
    pub fn load_or_create(path: &Path) -> Result<ListingKey> {
        if let Ok(s) = std::fs::read_to_string(path) {
            let k = hex32(s.trim()).ok_or_else(|| anyhow!("listing key {} is not 64 hex chars", path.display()))?;
            return ListingKey::from_bytes(&k);
        }
        let mut b = [0u8; 32];
        getrandom::getrandom(&mut b).map_err(|e| anyhow!("no system randomness for a new listing key: {e}"))?;
        let key = ListingKey::from_bytes(&b)?;
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d)?;
        }
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            o.mode(0o600);
        }
        o.open(path)?.write_all(b.iter().map(|x| format!("{x:02x}")).collect::<String>().as_bytes())?;
        Ok(key)
    }

    /// EIP-55 checksummed address.
    pub fn address(&self) -> String {
        let p = self.0.verifying_key().to_encoded_point(false);
        let h = keccak(&p.as_bytes()[1..]);
        checksum(&h[12..].iter().map(|b| format!("{b:02x}")).collect::<String>())
    }

    /// EIP-191 personal_sign: 0x r || s || v (v = 27 + recovery id).
    pub fn sign_personal(&self, msg: &[u8]) -> Result<String> {
        let mut pre = format!("\x19Ethereum Signed Message:\n{}", msg.len()).into_bytes();
        pre.extend_from_slice(msg);
        let digest = keccak(&pre);
        let (sig, rec) = self.0.sign_prehash_recoverable(&digest).map_err(|e| anyhow!("sign: {e}"))?;
        let mut out = sig.to_bytes().to_vec();
        out.push(27 + rec.to_byte());
        Ok(format!("0x{}", out.iter().map(|b| format!("{b:02x}")).collect::<String>()))
    }
}

/// EIP-55 mixed-case checksum of a lowercase hex address (no 0x).
pub fn checksum(lower: &str) -> String {
    let h = keccak(lower.as_bytes());
    let mut s = String::from("0x");
    for (i, c) in lower.chars().enumerate() {
        let nib = (h[i / 2] >> (if i % 2 == 0 { 4 } else { 0 })) & 0xf;
        s.push(if c.is_ascii_alphabetic() && nib >= 8 { c.to_ascii_uppercase() } else { c });
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eip55_and_eip191_known_vectors() {
        // EIP-55 test vector
        assert_eq!(checksum("5aaeb6053f3e94c9b9a09f33669435e7ef1beaed"), "0x5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAed");
        // private key 1 -> the well-known address
        let mut k = [0u8; 32];
        k[31] = 1;
        let key = ListingKey::from_bytes(&k).unwrap();
        assert_eq!(key.address(), "0x7E5F4552091A69125d5DfCb7b8C2659029395Bdf");
        let sig = key.sign_personal(b"hello").unwrap();
        assert_eq!(sig.len(), 132);
        assert!(sig.ends_with("1b") || sig.ends_with("1c"));
        // recover and compare
        let raw: Vec<u8> = (0..65).map(|i| u8::from_str_radix(&sig[2 + 2 * i..4 + 2 * i], 16).unwrap()).collect();
        let s = k256::ecdsa::Signature::from_slice(&raw[..64]).unwrap();
        let rid = k256::ecdsa::RecoveryId::from_byte(raw[64] - 27).unwrap();
        let mut pre = b"\x19Ethereum Signed Message:\n5".to_vec();
        pre.extend_from_slice(b"hello");
        let vk = k256::ecdsa::VerifyingKey::recover_from_prehash(&keccak(&pre), &s, rid).unwrap();
        assert_eq!(vk, *key.0.verifying_key());
    }

    #[test]
    fn siwe_layout() {
        let info = json!({"domain": "x402scan.com", "uri": "https://x402scan.com", "version": "1", "chainId": "eip155:8453", "type": "eip191", "nonce": "abc123", "issuedAt": "2026-12-15T00:00:00Z", "statement": "Register an origin", "resources": ["https://o.example"]});
        let m = siwe_message(&info, "0x7E5F4552091A69125d5DfCb7b8C2659029395Bdf");
        assert_eq!(
            m,
            "x402scan.com wants you to sign in with your Ethereum account:\n0x7E5F4552091A69125d5DfCb7b8C2659029395Bdf\n\nRegister an origin\n\nURI: https://x402scan.com\nVersion: 1\nChain ID: 8453\nNonce: abc123\nIssued At: 2026-12-15T00:00:00Z\nResources:\n- https://o.example"
        );
    }

    #[test]
    fn listing_key_is_created_once_private() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("listing.key");
        let a = ListingKey::load_or_create(&p).unwrap().address();
        assert_eq!(ListingKey::load_or_create(&p).unwrap().address(), a);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
        }
        assert!(!format!("{:?}", ListingKey::load_or_create(&p).unwrap()).contains(&std::fs::read_to_string(&p).unwrap()));
    }

    #[test]
    fn subjects_and_links() {
        assert_eq!(split_subject("Subject: Hi\nBody here", "d".into()), ("Hi".into(), "Body here".into()));
        assert_eq!(split_subject("Body", "d".into()), ("d".into(), "Body".into()));
        assert_eq!(pct("a+b@x.com"), "a%2Bb%40x.com");
        assert!(valid_email("a@b.co") && !valid_email("a@b") && !valid_email("a b@c.com") && !valid_email("x@y.com, z@w.com"));
        assert!(price_ok(0.001) && !price_ok(0.0) && !price_ok(-1.0) && !price_ok(f64::NAN) && !price_ok(0.0000001));
    }
}
