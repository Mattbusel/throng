//! Coordinator configuration. On OpenWrt the init script renders
//! /etc/config/throng (UCI) into this JSON at /var/etc/throng/config.json;
//! elsewhere write it by hand.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use throng_swarmnet::proto::JobSpec;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Coordinator name (shown to members and peers).
    pub name: String,
    /// Keys, enrollments, invites, jobs and spend live here (on flash by
    /// default; point it at USB storage on small-flash routers).
    pub state_dir: PathBuf,
    /// Swarm listener (Noise). The firewall decides who reaches it: LAN
    /// only unless the owner opens the WAN rule.
    pub listen: String,
    /// Status/control HTTP API (bearer token on every route).
    pub api_listen: String,
    /// Service gateway (`/<service>/...` to loopback services), the one port
    /// a public tunnel points at. Empty: off.
    pub service_listen: String,
    /// Addresses put into invites (LAN first, then public).
    pub advertise: Vec<String>,
    /// Announce the coordinator over mDNS on these interface addresses.
    pub mdns: bool,
    pub mdns_ifaces: Vec<String>,
    /// File with the Anthropic API key (one line), readable by this user only.
    pub anthropic_key_file: String,
    pub openai_key_file: String,
    pub gemini_key_file: String,
    /// Upstream API bases (override for a proxy or a compatible endpoint).
    pub anthropic_base_url: String,
    pub openai_base_url: String,
    pub gemini_base_url: String,
    /// $ per million tokens (input, output) for models not in the built-in
    /// table. Unknown models are metered at a high default, never at zero.
    pub prices: std::collections::BTreeMap<String, (f64, f64)>,
    /// Model the coordinator plans and researches with, provider/model
    /// (anthropic/..., gemini/... or openai/...; openai means any
    /// OpenAI-compatible chat completions server at `openai_base_url`).
    pub planner_model: String,
    /// The verified cost ladder: every subtask starts on the first rung and
    /// moves up only when the engine's check rejects the result.
    pub ladder: Vec<String>,
    pub max_attempts: u32,
    pub max_subtasks: u32,
    pub job_budget_usd: f64,
    pub daily_budget_usd: f64,
    pub max_parallel_jobs: u32,
    /// Longest one subtask attempt may run on a worker, seconds. 0 (the
    /// default): no limit (a slow shared local model can take hours).
    pub task_timeout_s: u64,
    /// Longest one model call through the coordinator may take, seconds.
    /// 0 (the default): no limit.
    pub model_timeout_s: u64,
    /// How long a worker's running tasks wait for it to reconnect after its
    /// link drops, seconds; it resumes them when it comes back. A worker
    /// that restarted (its tasks are gone) loses them at once. 0: forever.
    pub reconnect_grace_s: u64,
    /// Model calls the model server runs at once (llama-server `-np`). When
    /// worker sessions already fill them, the coordinator's own research
    /// waits for a free one, so building goes first. 0 (the default): research
    /// never waits.
    pub model_slots: u32,
    /// Every member's model spend per UTC day, in dollars.
    pub node_usd_per_day: f64,
    /// Jobs a node with the submit role may submit per hour.
    pub node_submits_per_hour: u32,
    /// Most simultaneous links, and unauthenticated handshakes per minute
    /// from one address.
    pub max_links: usize,
    pub handshakes_per_minute: u32,
    pub fetch: FetchCfg,
    /// Transient failures (network unreachable, DNS, the model server
    /// waking up, 429/5xx): attempts per model call, and how often a job
    /// whose planning or research failed that way goes back to the queue,
    /// waiting `retry_base_s` doubling up to `retry_max_s` in between.
    pub model_call_tries: u32,
    pub job_retries: u32,
    pub retry_base_s: u64,
    pub retry_max_s: u64,
    /// x402 payments on the service gateway (off while `pay_to` is empty).
    pub x402: X402Cfg,
    pub peers: Vec<Peer>,
    pub schedules: Vec<Schedule>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct FetchCfg {
    pub enabled: bool,
    pub allow_private: bool,
    pub allow_hosts: Vec<String>,
    pub deny_hosts: Vec<String>,
    pub max_bytes: usize,
    pub timeout_s: u64,
    pub max_per_job: u32,
    pub web_search: bool,
    /// A headless-browser service on the router (the economy toolbox's
    /// `throng-browse` behind a loopback port), offered to research agents
    /// as the `browse` tool for pages that need JavaScript or interaction.
    /// Empty: no browser. Targets pass the same SSRF rules as fetch_url.
    pub browser_url: String,
}

impl Default for FetchCfg {
    fn default() -> Self {
        FetchCfg { enabled: true, allow_private: false, allow_hosts: vec![], deny_hosts: vec![], max_bytes: 512 * 1024, timeout_s: 20, max_per_job: 8, web_search: true, browser_url: String::new() }
    }
}

/// x402 on the service gateway: every request to a route must be paid
/// (USDC, `exact` scheme) at the route's price before it is forwarded.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct X402Cfg {
    /// The owner's wallet that receives every payment. Empty: x402 off and
    /// routes are forwarded unpaid (0.5.5 behaviour).
    pub pay_to: String,
    /// `base` (mainnet) or `base-sepolia` (testnet).
    pub network: String,
    /// The facilitator that verifies and settles payments.
    pub facilitator_url: String,
    /// Files holding the CDP API key id and secret (Coinbase's facilitator
    /// authenticates each call with a short-lived JWT signed by the key).
    pub cdp_key_id_file: String,
    pub cdp_key_secret_file: String,
    /// The public origin (e.g. `https://skynet.example.ts.net`) used in
    /// payment terms and discovery documents. Empty: the request's Host.
    pub public_url: String,
    /// Name shown in discovery documents.
    pub service_name: String,
    /// The node's own operations wallet: this share of the gateway's payment
    /// requests (every 1/share-th challenge) names it as `payTo`, so the
    /// node funds its own spending from its income without any access to
    /// the owner's wallet. Empty or 0: everything goes to `pay_to`.
    pub ops_pay_to: String,
    pub ops_share: f64,
}

impl Default for X402Cfg {
    fn default() -> Self {
        X402Cfg {
            pay_to: String::new(),
            network: "base".into(),
            facilitator_url: "https://api.cdp.coinbase.com/platform/v2/x402".into(),
            cdp_key_id_file: String::new(),
            cdp_key_secret_file: String::new(),
            public_url: String::new(),
            service_name: String::new(),
            ops_pay_to: String::new(),
            ops_share: 0.0,
        }
    }
}

/// Another coordinator this one keeps an outbound link to.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Peer {
    pub name: String,
    /// host:port to dial.
    pub addr: String,
    /// The peer's Noise public key (base64), pinned.
    pub key: String,
    /// Invite from the peer, used once to enroll.
    pub invite: String,
    /// Lend this coordinator's workers to the peer: it may send tasks here.
    pub lend: bool,
    /// Be reachable through the peer as a relay (for a coordinator behind NAT
    /// with no public address).
    pub relay: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Schedule {
    pub name: String,
    pub cron: String,
    pub job: JobSpec,
    /// Ask the job to end its report with proposed opportunities in
    /// ```opportunity blocks (the Economic Node's inbox reads them). The
    /// format request is appended to the job's goal; the goal is unchanged.
    #[serde(default)]
    pub propose: bool,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            name: "throng-router".into(),
            state_dir: PathBuf::from("/etc/throng"),
            listen: format!("0.0.0.0:{}", throng_swarmnet::DEFAULT_PORT),
            api_listen: "127.0.0.1:7788".into(),
            service_listen: String::new(),
            advertise: vec![],
            mdns: true,
            mdns_ifaces: vec![],
            anthropic_key_file: String::new(),
            openai_key_file: String::new(),
            gemini_key_file: String::new(),
            anthropic_base_url: "https://api.anthropic.com".into(),
            openai_base_url: "https://api.openai.com/v1".into(),
            gemini_base_url: "https://generativelanguage.googleapis.com".into(),
            prices: Default::default(),
            planner_model: "anthropic/claude-haiku-5-5".into(),
            ladder: vec!["anthropic/claude-haiku-5-5".into(), "anthropic/claude-sonnet-5-5".into()],
            max_attempts: 3,
            max_subtasks: 4,
            job_budget_usd: 1.0,
            daily_budget_usd: 5.0,
            max_parallel_jobs: 2,
            task_timeout_s: 0,
            model_timeout_s: 0,
            reconnect_grace_s: 3600,
            model_slots: 0,
            node_usd_per_day: 3.0,
            node_submits_per_hour: 30,
            max_links: 64,
            handshakes_per_minute: 20,
            fetch: FetchCfg::default(),
            model_call_tries: 4,
            job_retries: 4,
            retry_base_s: 60,
            retry_max_s: 1800,
            x402: X402Cfg::default(),
            peers: vec![],
            schedules: vec![],
        }
    }
}

/// What "no limit" becomes where a duration is needed: ten years.
pub const NO_LIMIT_S: u64 = 10 * 365 * 86_400;

/// A limit in seconds where 0 means none.
pub fn limit_s(v: u64) -> u64 {
    if v == 0 {
        NO_LIMIT_S
    } else {
        v.min(NO_LIMIT_S)
    }
}

impl Config {
    pub fn load(path: &std::path::Path) -> Result<Config, String> {
        let s = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let c: Config = serde_json::from_str(&s).map_err(|e| format!("{}: {e}", path.display()))?;
        for s in &c.schedules {
            crate::cron::Cron::parse(&s.cron).map_err(|e| format!("schedule {}: {e}", s.name))?;
        }
        if c.ladder.is_empty() {
            return Err("ladder is empty".into());
        }
        Ok(c)
    }

    pub fn key(&self, api: &str) -> Option<String> {
        let (file, env) = match api {
            "anthropic" => (&self.anthropic_key_file, "ANTHROPIC_API_KEY"),
            "openai" => (&self.openai_key_file, "OPENAI_API_KEY"),
            "gemini" => (&self.gemini_key_file, "GEMINI_API_KEY"),
            _ => return None,
        };
        if !file.is_empty() {
            if let Ok(s) = std::fs::read_to_string(file) {
                let k = s.trim().to_string();
                if !k.is_empty() {
                    return Some(k);
                }
            }
        }
        std::env::var(env).ok().filter(|k| !k.trim().is_empty())
    }

    /// (api, model) of the planner.
    pub fn planner(&self) -> (String, String) {
        match self.planner_model.split_once('/') {
            Some((p, m)) if ["anthropic", "gemini", "openai"].contains(&p) => (p.to_string(), m.to_string()),
            _ => ("anthropic".into(), self.planner_model.clone()),
        }
    }

    pub fn base_url(&self, api: &str) -> String {
        match api {
            "anthropic" => &self.anthropic_base_url,
            "openai" => &self.openai_base_url,
            _ => &self.gemini_base_url,
        }
        .trim_end_matches('/')
        .to_string()
    }

    pub fn price(&self, model: &str) -> (f64, f64) {
        let m = model.rsplit('/').next().unwrap_or(model);
        self.prices.get(m).or_else(|| self.prices.get(model)).copied().unwrap_or_else(|| crate::llm::price(m))
    }

    pub fn identity_path(&self) -> PathBuf {
        self.state_dir.join("identity.json")
    }
    pub fn token_path(&self) -> PathBuf {
        self.state_dir.join("api_token")
    }
    /// Routes of the service gateway (written by the Economic Node).
    pub fn services_file(&self) -> PathBuf {
        self.state_dir.join("services.json")
    }
    /// One line per settled x402 payment (the Economic Node attributes the
    /// on-chain income to the route's strategy from it).
    pub fn settlements_file(&self) -> PathBuf {
        self.state_dir.join("settlements.jsonl")
    }
    /// Opt-outs received on the gateway's one-click link.
    pub fn optouts_file(&self) -> PathBuf {
        self.state_dir.join("optouts.jsonl")
    }
    /// The key that signs one-click opt-out links (shared with the node).
    pub fn optout_key_file(&self) -> PathBuf {
        self.state_dir.join("optout.key")
    }
}
