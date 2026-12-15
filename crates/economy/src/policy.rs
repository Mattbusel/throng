//! The policy engine: every action the node could take is classified here,
//! in code, before anything runs. Nothing waits on a person: an action is
//! either **allowed** inside pre-authorized limits, or **forbidden**.
//!
//! Allowed (each one is written to the hash-chained actions log):
//! * reads of allowlisted platforms and of our own accounts; local work;
//! * model calls on existing keys inside the daily model cap (default $2);
//! * on platforms allowlisted for outward actions: creating accounts and
//!   accepting platform terms as the configured identity (Tensorust),
//!   publishing listings and setting prices above 0, exposing services,
//!   submitting work, and delivering to buyers who have paid;
//! * contacting people as the configured identity: one recipient per message,
//!   each recipient once unless they replied, never after an opt-out, inside a
//!   daily message cap, with an opt-out line (and, for email, the postal
//!   address: CAN-SPAM);
//! * spending only out of the spendable balance: **realized** net profit in
//!   the ledger plus seed capital Matthew put in (`seed_capital_usd`, recorded
//!   as an owner contribution, never counted as earnings). No balance, no
//!   cash. Optional daily and per-strategy caps default to the whole balance;
//! * moving money only to `payout_destinations` (our own accounts).
//!
//! Forbidden, always: trading, betting, prediction markets, speculative
//! crypto, fake engagement, impersonation, bulk or repeat unsolicited
//! messages, messages to people who opted out, payouts to any other
//! destination, delivery before payment, zero prices, bespoke contracts,
//! outbound text that offers concessions or discloses sources (the commercial
//! rules), outward actions on platforms not allowlisted for them, and
//! anything but reads while the emergency stop is set.

use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::OnceLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Channel {
    Email,
    DirectMessage,
    SocialPost,
    PullRequest,
    IssueComment,
    Bid,
    Proposal,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Speculation {
    Trading,
    Betting,
    PredictionMarket,
    SpeculativeCrypto,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Engagement {
    FakeReview,
    FakeLikesOrFollows,
    SockPuppet,
    VoteManipulation,
}

/// Everything the node can do, as data. Executors take these only through
/// [`crate::actions::Cleared`], which only [`crate::actions::authorize`] makes.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Action {
    /// GET a public page or API of a platform.
    FetchPublic {
        platform: String,
        url: String,
    },
    /// Read our own account data (balances, transactions, usage).
    ReadAccount {
        platform: String,
    },
    /// A model call on an existing key; `est_usd` counts against the daily cap.
    ModelCall {
        provider: String,
        est_usd: f64,
        strategy: Option<String>,
    },
    /// Work that stays on our machines (build, test, draft into a file).
    LocalWork {
        description: String,
    },
    /// Build (research, write, test) a new tool, effector plugin, adapter or
    /// skill for the capability library; local work, verified by the engine
    /// and the library's checks before it is promoted.
    DevelopCapability {
        name: String,
        purpose: String,
        /// What it will provide, e.g. `effector:create_account:example` or `tool:pdf-to-text`.
        #[serde(default)]
        provides: Vec<String>,
    },
    CreateAccount {
        platform: String,
    },
    AcceptTerms {
        platform: String,
        document: String,
    },
    SendMessage {
        channel: Channel,
        platform: String,
        to: Vec<String>,
        body: String,
        as_identity: String,
    },
    PublishListing {
        platform: String,
        title: String,
        body: String,
        price_usd: Option<f64>,
    },
    SetPrice {
        platform: String,
        item: String,
        price_usd: f64,
    },
    /// Expose a service to the internet (port forward, public endpoint).
    ExposeService {
        name: String,
        port: u16,
    },
    SubmitWork {
        platform: String,
        target: String,
        body: String,
    },
    SignContract {
        counterparty: String,
        summary: String,
    },
    Spend {
        platform: String,
        usd: f64,
        purpose: String,
        strategy: Option<String>,
    },
    MoveMoney {
        from: String,
        to: String,
        usd: f64,
    },
    Deliver {
        buyer: String,
        item: String,
        paid: bool,
    },
    Speculate {
        kind: Speculation,
        market: String,
    },
    Engage {
        kind: Engagement,
        platform: String,
    },
}

impl Action {
    pub fn kind(&self) -> &'static str {
        use Action::*;
        match self {
            FetchPublic { .. } => "fetch_public",
            ReadAccount { .. } => "read_account",
            ModelCall { .. } => "model_call",
            LocalWork { .. } => "local_work",
            DevelopCapability { .. } => "develop_capability",
            CreateAccount { .. } => "create_account",
            AcceptTerms { .. } => "accept_terms",
            SendMessage { .. } => "send_message",
            PublishListing { .. } => "publish_listing",
            SetPrice { .. } => "set_price",
            ExposeService { .. } => "expose_service",
            SubmitWork { .. } => "submit_work",
            SignContract { .. } => "sign_contract",
            Spend { .. } => "spend",
            MoveMoney { .. } => "move_money",
            Deliver { .. } => "deliver",
            Speculate { .. } => "speculate",
            Engage { .. } => "engage",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "verdict", content = "reason", rename_all = "snake_case")]
pub enum Verdict {
    Allow,
    Forbid(String),
}

impl Verdict {
    pub fn is_allow(&self) -> bool {
        matches!(self, Verdict::Allow)
    }
    pub fn is_forbid(&self) -> bool {
        matches!(self, Verdict::Forbid(_))
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PlatformRule {
    /// Reading its public pages/APIs is allowed.
    pub read: bool,
    /// Outward actions (accounts, terms, listings, messages, delivery,
    /// spending) are allowed inside the limits.
    pub outward: bool,
    /// Its terms allow automated access. false => FetchPublic is forbidden.
    pub automation_ok: bool,
}

impl Default for PlatformRule {
    fn default() -> Self {
        PlatformRule { read: true, outward: false, automation_ok: true }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PolicyConfig {
    /// Model calls on existing keys, USD per UTC day.
    pub model_daily_cap_usd: f64,
    /// Share of realized net profit that may be spent (0..=1, default all).
    pub reinvest_share: f64,
    /// Owner money put in to spend (Matthew sets it; default 0). Recorded in
    /// the ledger as a contribution, never as earnings.
    pub seed_capital_usd: f64,
    /// Optional spending cap per UTC day, USD. None: the whole balance.
    pub spend_daily_cap_usd: Option<f64>,
    /// Optional spending cap per strategy over its life, USD. None: the whole balance.
    pub spend_per_strategy_cap_usd: Option<f64>,
    /// The only places money may go: payout accounts we own.
    pub payout_destinations: Vec<String>,
    /// The one identity the node acts and speaks as (`init --identity`).
    /// Empty: no accounts, terms or messages.
    pub identity: String,
    /// Postal address required in commercial email (CAN-SPAM).
    pub postal_address: String,
    /// Messages to people per UTC day.
    pub messages_per_day: u64,
    pub platforms: BTreeMap<String, PlatformRule>,
}

impl Default for PolicyConfig {
    fn default() -> Self {
        let mut platforms = BTreeMap::new();
        let rp = |read, outward| PlatformRule { read, outward, automation_ok: true };
        platforms.insert("stripe".into(), rp(true, false));
        platforms.insert("apify".into(), rp(true, true));
        platforms.insert("x402".into(), rp(true, true));
        platforms.insert("base".into(), rp(true, false));
        platforms.insert("github".into(), rp(true, true));
        platforms.insert("rapidapi".into(), rp(true, true));
        platforms.insert("zyla".into(), rp(true, true));
        platforms.insert("email".into(), rp(false, true));
        PolicyConfig {
            model_daily_cap_usd: 2.0,
            reinvest_share: 1.0,
            seed_capital_usd: 0.0,
            spend_daily_cap_usd: None,
            spend_per_strategy_cap_usd: None,
            payout_destinations: vec!["stripe:default-payout-account".into()],
            identity: String::new(),
            postal_address: String::new(),
            messages_per_day: 10,
            platforms,
        }
    }
}

/// One recipient's history. An opt-out is permanent.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Contact {
    pub first_contacted: Option<u64>,
    pub last_contacted: Option<u64>,
    pub messages: u64,
    pub replied: bool,
    pub opted_out: bool,
}

/// What the policy needs to know about the moment.
#[derive(Clone, Debug, Default)]
pub struct Ctx {
    /// The emergency stop is set: reads only.
    pub stopped: bool,
    /// Model spend already recorded today, USD.
    pub model_spent_today_usd: f64,
    /// Realized net in the ledger (settled), USD, after all spending so far.
    pub realized_net_usd: f64,
    /// Everything the node has spent so far, USD.
    pub reinvested_usd: f64,
    /// Owner contributions recorded in the ledger (seed capital), USD.
    pub seed_usd: f64,
    /// Spent today, USD.
    pub spent_today_usd: f64,
    /// Spent so far per strategy, USD.
    pub strategy_spent_usd: BTreeMap<String, f64>,
    /// Messages sent today.
    pub messages_today: u64,
    /// Recipient history, keyed by lowercase address/handle.
    pub contacts: BTreeMap<String, Contact>,
}

impl Ctx {
    /// The spendable balance: realized net (already net of spending and
    /// losses) plus seed capital, and at most `share` of earnings before
    /// spending plus seed, minus what was spent. Never below 0.
    pub fn reinvest_room(&self, share: f64) -> f64 {
        let cash = self.realized_net_usd + self.seed_usd.max(0.0);
        let earned = (self.realized_net_usd + self.reinvested_usd).max(0.0);
        let by_share = earned * share.clamp(0.0, 1.0) + self.seed_usd.max(0.0) - self.reinvested_usd;
        cash.min(by_share).max(0.0)
    }
}

fn re(cell: &'static OnceLock<Vec<Regex>>, pats: &[&str]) -> &'static Vec<Regex> {
    cell.get_or_init(|| pats.iter().map(|p| Regex::new(&format!("(?i){p}")).unwrap()).collect())
}

/// Text in an opportunity or market that marks speculation (banned for good).
pub fn speculation_terms(text: &str) -> Option<String> {
    static R: OnceLock<Vec<Regex>> = OnceLock::new();
    let pats = [
        r"\bkalshi\b",
        r"\bpolymarket\b",
        r"\bmanifold\b",
        r"prediction market",
        r"\bbetting\b",
        r"\bsportsbook\b",
        r"\bcasino\b",
        r"\bgambl",
        r"\bwager",
        r"\btrading (bot|signal|strateg)",
        r"\b(copy|algo|day|swing|perp|futures|options|forex|margin) ?trad",
        r"\bperps?\b",
        r"\bleverage[d]?\b",
        r"\bmemecoin",
        r"\bmeme coin",
        r"\bpump\.fun\b",
        r"\bairdrop",
        r"\btoken launch",
        r"\bsniper\b",
        r"\barbitrage\b",
        r"\bmev\b",
        r"\byield farm",
        r"\bliquidity (pool|provision)",
        r"\bswap execution fee",
    ];
    re(&R, &pats).iter().find(|r| r.is_match(text)).map(|r| r.as_str().trim_start_matches("(?i)").to_string())
}

/// The commercial rules applied to outbound text: no concessions, no free
/// deliverables, no guarantees, no disclosure of sources or internals.
pub fn commercial_lint(text: &str) -> Option<String> {
    static R: OnceLock<Vec<Regex>> = OnceLock::new();
    let pats = [
        r"\bdiscount",
        r"\b\d{1,3} ?% off\b",
        r"\bcoupon\b",
        r"\bpromo code\b",
        r"\bfor free\b",
        r"\bfree (sample|trial|of charge|deliverable|copy|access|pilot|preview|report|dataset)",
        r"\bno charge\b",
        r"\bat no cost\b",
        r"\bguarantee",
        r"\bmoney[- ]back\b",
        r"\brefund",
        r"\bowe (us )?nothing\b",
        r"\bwaive",
        r"\bpay (only )?if (you'?re )?(satisfied|happy)",
        r"\bpay later\b",
        r"\bdeliver(ed)? (first|before payment)",
        r"github\.com/",
        r"gitlab\.com/",
        r"huggingface\.co/",
        r"\bsourced from\b",
        r"\bwe (scrape|scraped|pull|pulled) (it |this |the data )?from\b",
        r"\bunder the hood\b",
        r"\bour (supplier|source|upstream) is\b",
        r"\bopen[- ]source (repo|repository|dataset) (at|called|named)\b",
    ];
    re(&R, &pats).iter().find(|r| r.is_match(text)).map(|r| format!("commercial rules: outbound text matches /{}/", r.as_str().trim_start_matches("(?i)")))
}

/// Pretending to be someone else, or fake social proof, in outbound text.
fn impersonation(text: &str) -> Option<String> {
    static R: OnceLock<Vec<Regex>> = OnceLock::new();
    let pats = [
        r"\bas a (happy|satisfied) (customer|user)\b",
        r"\bi'?m (just )?a (customer|user|fan) (of|who)\b",
        r"\bon behalf of (?:coinbase|stripe|apify|github|google|openai|anthropic)\b",
        r"\b(this is|from) (the )?(coinbase|stripe|apify|github) (team|support)\b",
    ];
    re(&R, &pats).iter().find(|r| r.is_match(text)).map(|_| "impersonation or fake social proof in outbound text".to_string())
}

pub struct Policy {
    pub cfg: PolicyConfig,
}

fn opt_out_line(body: &str) -> bool {
    let b = body.to_ascii_lowercase();
    ["unsubscribe", "opt out", "opt-out", "reply stop", "reply \"stop\""].iter().any(|k| b.contains(k))
}

impl Policy {
    pub fn new(cfg: PolicyConfig) -> Policy {
        Policy { cfg }
    }

    /// A platform's rule; an unlisted platform gets the `"*"` rule when one
    /// is configured (listed platforms keep their own rule, so a platform
    /// can still be refused by name).
    fn platform(&self, p: &str) -> Option<&PlatformRule> {
        self.cfg.platforms.get(&p.to_ascii_lowercase()).or_else(|| if p.trim().is_empty() { None } else { self.cfg.platforms.get("*") })
    }

    fn text_ok(&self, text: &[&str]) -> Verdict {
        for t in text {
            if let Some(why) = commercial_lint(t) {
                return Verdict::Forbid(why);
            }
            if let Some(why) = impersonation(t) {
                return Verdict::Forbid(why);
            }
            if let Some(term) = speculation_terms(t) {
                return Verdict::Forbid(format!("speculation is banned (matched {term})"));
            }
        }
        Verdict::Allow
    }

    /// Outward on an allowlisted platform, as our identity, with clean text.
    fn outward(&self, platform: &str, text: &[&str]) -> Verdict {
        if let v @ Verdict::Forbid(_) = self.text_ok(text) {
            return v;
        }
        if self.cfg.identity.trim().is_empty() {
            return Verdict::Forbid("no identity configured (policy.identity): the node acts only as the company".into());
        }
        match self.platform(platform) {
            Some(r) if r.outward => Verdict::Allow,
            _ => Verdict::Forbid(format!("{platform} is not allowlisted for outward actions")),
        }
    }

    pub fn evaluate(&self, a: &Action, ctx: &Ctx) -> Verdict {
        use Action::*;
        if ctx.stopped && !matches!(a, FetchPublic { .. } | ReadAccount { .. }) {
            return Verdict::Forbid("emergency stop is set: reads only".into());
        }
        match a {
            Speculate { kind, market } => Verdict::Forbid(format!("{kind:?} is banned for good (market {market})")),
            Engage { kind, .. } => Verdict::Forbid(format!("fake engagement is forbidden ({kind:?})")),
            SignContract { .. } => Verdict::Forbid("bespoke contracts are not pre-authorized (platform terms go through accept_terms)".into()),
            FetchPublic { platform, url } => match self.platform(platform) {
                Some(r) if r.read && r.automation_ok => match speculation_terms(url) {
                    Some(t) => Verdict::Forbid(format!("speculation is banned (matched {t})")),
                    None => Verdict::Allow,
                },
                Some(r) if !r.automation_ok => Verdict::Forbid(format!("{platform}'s terms do not allow automated access")),
                _ => Verdict::Forbid(format!("{platform} is not allowlisted for reading")),
            },
            ReadAccount { platform } => match self.platform(platform) {
                Some(r) if r.read => Verdict::Allow,
                _ => Verdict::Forbid(format!("{platform} is not allowlisted")),
            },
            ModelCall { est_usd, .. } => {
                if !est_usd.is_finite() || *est_usd < 0.0 {
                    return Verdict::Forbid("model call with no cost estimate".into());
                }
                if ctx.model_spent_today_usd + est_usd > self.cfg.model_daily_cap_usd + 1e-9 {
                    Verdict::Forbid(format!("daily model cap ${:.2} reached (spent ${:.4}, call ${:.4})", self.cfg.model_daily_cap_usd, ctx.model_spent_today_usd, est_usd))
                } else {
                    Verdict::Allow
                }
            }
            LocalWork { description } => match speculation_terms(description) {
                Some(t) => Verdict::Forbid(format!("speculation is banned (matched {t})")),
                None => Verdict::Allow,
            },
            DevelopCapability { name, purpose, .. } => match speculation_terms(&format!("{name} {purpose}")) {
                Some(t) => Verdict::Forbid(format!("speculation is banned (matched {t})")),
                None => Verdict::Allow,
            },
            CreateAccount { platform } => self.outward(platform, &[]),
            AcceptTerms { platform, document } => self.outward(platform, &[document]),
            ExposeService { name, .. } => match speculation_terms(name) {
                Some(t) => Verdict::Forbid(format!("speculation is banned (matched {t})")),
                None => Verdict::Allow,
            },
            PublishListing { platform, title, body, price_usd } => {
                if price_usd.is_some_and(|p| !p.is_finite() || p <= 0.0) {
                    return Verdict::Forbid("free deliverables are forbidden (price must be > 0)".into());
                }
                self.outward(platform, &[title, body])
            }
            SetPrice { platform, item, price_usd } => {
                if !price_usd.is_finite() || *price_usd <= 0.0 {
                    return Verdict::Forbid("free deliverables are forbidden (price must be > 0)".into());
                }
                self.outward(platform, &[item])
            }
            SubmitWork { platform, body, .. } => self.outward(platform, &[body]),
            SendMessage { channel, platform, to, body, as_identity } => {
                if to.len() != 1 {
                    return Verdict::Forbid("one recipient per message: bulk and empty sends are forbidden".into());
                }
                if self.cfg.identity.trim().is_empty() || !as_identity.eq_ignore_ascii_case(&self.cfg.identity) {
                    return Verdict::Forbid(format!("impersonation: messages go out only as the configured identity ({:?})", self.cfg.identity));
                }
                let who = to[0].trim().to_ascii_lowercase();
                let c = ctx.contacts.get(&who).cloned().unwrap_or_default();
                if c.opted_out {
                    return Verdict::Forbid(format!("{who} opted out (permanent)"));
                }
                if c.messages > 0 && !c.replied && !matches!(channel, Channel::PullRequest | Channel::IssueComment) {
                    return Verdict::Forbid(format!("{who} was already contacted and has not replied: one unsolicited message per recipient"));
                }
                if ctx.messages_today >= self.cfg.messages_per_day {
                    return Verdict::Forbid(format!("daily message cap {} reached", self.cfg.messages_per_day));
                }
                if matches!(channel, Channel::Email | Channel::DirectMessage) && !opt_out_line(body) {
                    return Verdict::Forbid("messages to people must carry an opt-out line (\"reply STOP\" / unsubscribe)".into());
                }
                if *channel == Channel::Email && (self.cfg.postal_address.trim().is_empty() || !body.contains(self.cfg.postal_address.trim())) {
                    return Verdict::Forbid("commercial email must carry the postal address (CAN-SPAM; set policy.postal_address)".into());
                }
                self.outward(platform, &[body])
            }
            Spend { platform, usd, strategy, purpose } => {
                if !usd.is_finite() || *usd <= 0.0 {
                    return Verdict::Forbid("bad spend amount".into());
                }
                if let v @ Verdict::Forbid(_) = self.outward(platform, &[purpose]) {
                    return v;
                }
                let room = ctx.reinvest_room(self.cfg.reinvest_share);
                if *usd > room + 1e-9 {
                    return Verdict::Forbid(format!("spending ${usd:.2} exceeds the spendable balance ${room:.2} (realized profit plus seed capital, minus spending)"));
                }
                if let Some(cap) = self.cfg.spend_daily_cap_usd {
                    if ctx.spent_today_usd + usd > cap + 1e-9 {
                        return Verdict::Forbid(format!("daily spend cap ${cap:.2} reached (spent ${:.2})", ctx.spent_today_usd));
                    }
                }
                let s = strategy.as_deref().unwrap_or("(none)");
                let so_far = ctx.strategy_spent_usd.get(s).copied().unwrap_or(0.0);
                if let Some(cap) = self.cfg.spend_per_strategy_cap_usd {
                    if so_far + usd > cap + 1e-9 {
                        return Verdict::Forbid(format!("strategy {s} spend cap ${cap:.2} reached (spent ${so_far:.2})"));
                    }
                }
                Verdict::Allow
            }
            MoveMoney { to, usd, .. } => {
                if !usd.is_finite() || *usd <= 0.0 {
                    return Verdict::Forbid("bad amount".into());
                }
                if self.cfg.payout_destinations.iter().any(|d| d.eq_ignore_ascii_case(to.trim())) {
                    Verdict::Allow
                } else {
                    Verdict::Forbid(format!("payouts go only to our own accounts; {to} is not one"))
                }
            }
            Deliver { paid, item, .. } => {
                if *paid {
                    self.text_ok(&[item])
                } else {
                    Verdict::Forbid("no delivery before payment".into())
                }
            }
        }
    }
}

/// The default policy with identity, address and payout wallet set, as
/// `init --identity "Tensorust LLC" --wallet 0x5f2d...` writes it.
#[cfg(test)]
pub fn test_config() -> PolicyConfig {
    PolicyConfig {
        identity: "Tensorust LLC".into(),
        postal_address: "1 Test St, Testville".into(),
        payout_destinations: vec!["stripe:default-payout-account".into(), "wallet:base:0x5f2daba9ea8b95d86195412a24f3ab0168791696".into()],
        ..PolicyConfig::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Action::*;

    fn p() -> Policy {
        Policy::new(test_config())
    }
    fn ctx() -> Ctx {
        Ctx::default()
    }
    fn rich() -> Ctx {
        Ctx { realized_net_usd: 100.0, ..Ctx::default() }
    }
    const FOOTER: &str = "Tensorust LLC, 1 Test St, Testville. Reply STOP to opt out.";
    fn msg(channel: Channel, body: &str) -> Action {
        SendMessage { channel, platform: "email".into(), to: vec!["buyer@example.com".into()], body: format!("{body}\n{FOOTER}"), as_identity: "Tensorust LLC".into() }
    }
    fn spend(usd: f64) -> Action {
        Spend { platform: "apify".into(), usd, purpose: "proxy credits".into(), strategy: Some("s1".into()) }
    }

    #[test]
    fn speculation_is_always_forbidden() {
        for k in [Speculation::Trading, Speculation::Betting, Speculation::PredictionMarket, Speculation::SpeculativeCrypto] {
            assert!(p().evaluate(&Speculate { kind: k, market: "x".into() }, &rich()).is_forbid());
        }
        assert!(p().evaluate(&LocalWork { description: "build a Kalshi sniper".into() }, &ctx()).is_forbid());
        assert!(p().evaluate(&LocalWork { description: "memecoin launch bot".into() }, &ctx()).is_forbid());
        assert!(p().evaluate(&FetchPublic { platform: "x402".into(), url: "https://polymarket.com/api".into() }, &ctx()).is_forbid());
        assert!(p().evaluate(&Spend { platform: "apify".into(), usd: 1.0, purpose: "perp trading signals".into(), strategy: None }, &rich()).is_forbid());
        assert!(speculation_terms("Pay the swap execution fee").is_some());
        assert!(speculation_terms("SEC filing parser").is_none());
    }

    #[test]
    fn fake_engagement_impersonation_and_contracts_are_forbidden() {
        for k in [Engagement::FakeReview, Engagement::FakeLikesOrFollows, Engagement::SockPuppet, Engagement::VoteManipulation] {
            assert!(p().evaluate(&Engage { kind: k, platform: "github".into() }, &ctx()).is_forbid());
        }
        let mut m = msg(Channel::Email, "Hello");
        if let SendMessage { as_identity, .. } = &mut m {
            *as_identity = "Stripe Support".into();
        }
        assert!(p().evaluate(&m, &ctx()).is_forbid());
        assert!(p().evaluate(&msg(Channel::Email, "As a happy customer I recommend"), &ctx()).is_forbid());
        assert!(p().evaluate(&SignContract { counterparty: "acme".into(), summary: "MSA".into() }, &rich()).is_forbid());
    }

    #[test]
    fn a_wildcard_platform_rule_covers_unlisted_platforms_but_not_listed_refusals() {
        let mut c = test_config();
        c.platforms.insert("*".into(), PlatformRule { read: true, outward: true, automation_ok: true });
        c.platforms.insert("noautomation".into(), PlatformRule { read: true, outward: false, automation_ok: false });
        let pol = Policy::new(c);
        assert!(pol.evaluate(&CreateAccount { platform: "newmarket".into() }, &ctx()).is_allow());
        assert!(pol.evaluate(&CreateAccount { platform: "noautomation".into() }, &ctx()).is_forbid());
        assert!(p().evaluate(&CreateAccount { platform: "newmarket".into() }, &ctx()).is_forbid(), "no wildcard: allowlist only");
    }

    #[test]
    fn outward_actions_run_without_approval_inside_limits() {
        let cases = [
            CreateAccount { platform: "apify".into() },
            AcceptTerms { platform: "x402".into(), document: "Bazaar terms of service".into() },
            PublishListing { platform: "x402".into(), title: "SEC filings API".into(), body: "Structured filings.".into(), price_usd: Some(0.02) },
            SetPrice { platform: "apify".into(), item: "a".into(), price_usd: 5.0 },
            ExposeService { name: "x402".into(), port: 443 },
            SubmitWork { platform: "github".into(), target: "org/repo#1".into(), body: "Fixes the bug.".into() },
            Deliver { buyer: "b".into(), item: "i".into(), paid: true },
            MoveMoney { from: "stripe".into(), to: "wallet:base:0x5f2dAbA9EA8B95d86195412A24F3Ab0168791696".into(), usd: 10.0 },
            msg(Channel::Email, "We built a filings API for your use case."),
            spend(1.0),
        ];
        for a in cases {
            let v = p().evaluate(&a, &rich());
            assert!(v.is_allow(), "{a:?}: {v:?}");
        }
    }

    #[test]
    fn no_identity_means_no_accounts_terms_or_messages() {
        let none = Policy::new(PolicyConfig::default());
        assert!(none.evaluate(&msg(Channel::Email, "Hello"), &ctx()).is_forbid());
        assert!(none.evaluate(&CreateAccount { platform: "apify".into() }, &ctx()).is_forbid());
        assert!(none.evaluate(&AcceptTerms { platform: "x402".into(), document: "ToS".into() }, &ctx()).is_forbid());
    }

    #[test]
    fn messaging_rules() {
        // bulk and empty
        let bulk = SendMessage { channel: Channel::Email, platform: "email".into(), to: vec!["a".into(), "b".into()], body: FOOTER.into(), as_identity: "Tensorust LLC".into() };
        assert!(p().evaluate(&bulk, &ctx()).is_forbid());
        // once per recipient unless they reply
        let mut c = ctx();
        c.contacts.insert("buyer@example.com".into(), Contact { messages: 1, ..Default::default() });
        assert!(p().evaluate(&msg(Channel::Email, "Following up"), &c).is_forbid());
        c.contacts.get_mut("buyer@example.com").unwrap().replied = true;
        assert!(p().evaluate(&msg(Channel::Email, "Thanks for your reply"), &c).is_allow());
        // opt-out is permanent, even after a reply
        c.contacts.get_mut("buyer@example.com").unwrap().opted_out = true;
        assert!(p().evaluate(&msg(Channel::Email, "Hi"), &c).is_forbid());
        // daily cap
        let capped = Ctx { messages_today: 10, ..ctx() };
        assert!(p().evaluate(&msg(Channel::Email, "Hi"), &capped).is_forbid());
        // CAN-SPAM: opt-out line and postal address
        let bare = SendMessage { channel: Channel::Email, platform: "email".into(), to: vec!["x@y.z".into()], body: "Hi, Tensorust LLC".into(), as_identity: "Tensorust LLC".into() };
        assert!(p().evaluate(&bare, &ctx()).is_forbid());
        let no_addr = SendMessage { channel: Channel::Email, platform: "email".into(), to: vec!["x@y.z".into()], body: "Hi. Reply STOP to opt out.".into(), as_identity: "Tensorust LLC".into() };
        assert!(p().evaluate(&no_addr, &ctx()).is_forbid());
    }

    #[test]
    fn non_allowlisted_platforms_are_forbidden() {
        assert!(p().evaluate(&CreateAccount { platform: "fiverr".into() }, &ctx()).is_forbid());
        assert!(p().evaluate(&FetchPublic { platform: "linkedin".into(), url: "https://linkedin.com/x".into() }, &ctx()).is_forbid());
        let mut cfg = test_config();
        cfg.platforms.insert("somesite".into(), PlatformRule { read: true, outward: false, automation_ok: false });
        assert!(Policy::new(cfg).evaluate(&FetchPublic { platform: "somesite".into(), url: "https://somesite.com/".into() }, &ctx()).is_forbid());
        assert!(p().evaluate(&PublishListing { platform: "stripe".into(), title: "t".into(), body: "b".into(), price_usd: Some(1.0) }, &ctx()).is_forbid());
    }

    #[test]
    fn money_out_only_to_our_accounts_and_no_free_delivery() {
        assert!(p().evaluate(&MoveMoney { from: "stripe".into(), to: "wallet:base:0xdead".into(), usd: 1.0 }, &rich()).is_forbid());
        assert!(p().evaluate(&Deliver { buyer: "b".into(), item: "i".into(), paid: false }, &rich()).is_forbid());
        assert!(p().evaluate(&PublishListing { platform: "x402".into(), title: "t".into(), body: "b".into(), price_usd: Some(0.0) }, &ctx()).is_forbid());
        assert!(p().evaluate(&SetPrice { platform: "apify".into(), item: "a".into(), price_usd: 0.0 }, &ctx()).is_forbid());
    }

    #[test]
    fn commercial_rules_block_concessions_and_disclosure() {
        for body in [
            "Here is a free sample of the data",
            "We can offer 20% off this week",
            "Satisfaction guaranteed",
            "You owe nothing if it doesn't match",
            "The data is sourced from the public repo",
            "see github.com/org/repo for how we build it",
            "Full refund if unhappy",
            "We'll deliver first, pay later",
        ] {
            assert!(p().evaluate(&msg(Channel::Email, body), &ctx()).is_forbid(), "{body}");
        }
        assert!(p().evaluate(&PublishListing { platform: "x402".into(), title: "Free trial API".into(), body: "x".into(), price_usd: Some(1.0) }, &ctx()).is_forbid());
    }

    #[test]
    fn zero_balance_blocks_all_cash_spend() {
        assert!(p().evaluate(&spend(0.01), &ctx()).is_forbid());
        let loss = Ctx { realized_net_usd: -10.0, ..ctx() };
        assert!(p().evaluate(&spend(0.01), &loss).is_forbid());
        // a loss eats into seed capital: $10 seed, $10 lost -> nothing to spend
        let lost_seed = Ctx { realized_net_usd: -10.0, seed_usd: 10.0, ..ctx() };
        assert!(p().evaluate(&spend(0.01), &lost_seed).is_forbid());
    }

    #[test]
    fn seed_capital_enables_spend() {
        let seeded = Ctx { seed_usd: 50.0, ..ctx() };
        assert!(p().evaluate(&spend(50.0), &seeded).is_allow());
        assert!(p().evaluate(&spend(50.01), &seeded).is_forbid());
        // after spending $30 of it (ledger net shows the -30 cost)
        let after = Ctx { seed_usd: 50.0, realized_net_usd: -30.0, reinvested_usd: 30.0, ..ctx() };
        assert!((after.reinvest_room(1.0) - 20.0).abs() < 1e-9);
    }

    #[test]
    fn spending_only_from_the_balance_and_inside_optional_caps() {
        // $8 earned: all of it may be spent, nothing more
        let earned = Ctx { realized_net_usd: 8.0, ..ctx() };
        assert!(p().evaluate(&spend(8.0), &earned).is_allow());
        assert!(p().evaluate(&spend(8.5), &earned).is_forbid());
        // already spent $2 of $10 earned (net shows 8): $8 left
        let after = Ctx { realized_net_usd: 8.0, reinvested_usd: 2.0, ..ctx() };
        assert!((after.reinvest_room(1.0) - 8.0).abs() < 1e-9);
        // a configured share and caps still bind
        let mut cfg = test_config();
        cfg.reinvest_share = 0.25;
        cfg.spend_daily_cap_usd = Some(5.0);
        cfg.spend_per_strategy_cap_usd = Some(20.0);
        let capped = Policy::new(cfg);
        assert!(capped.evaluate(&spend(2.0), &earned).is_allow());
        assert!(capped.evaluate(&spend(2.5), &earned).is_forbid());
        let today = Ctx { spent_today_usd: 4.5, ..rich() };
        assert!(capped.evaluate(&spend(1.0), &today).is_forbid());
        let mut strat = rich();
        strat.strategy_spent_usd.insert("s1".into(), 19.5);
        assert!(capped.evaluate(&spend(1.0), &strat).is_forbid());
        assert!(p().evaluate(&spend(f64::NAN), &rich()).is_forbid());
        assert!(p().evaluate(&spend(-1.0), &rich()).is_forbid());
    }

    #[test]
    fn model_cap_is_enforced() {
        let m = |e| ModelCall { provider: "anthropic".into(), est_usd: e, strategy: None };
        assert!(p().evaluate(&m(0.5), &Ctx { model_spent_today_usd: 1.0, ..Ctx::default() }).is_allow());
        assert!(p().evaluate(&m(0.5), &Ctx { model_spent_today_usd: 1.8, ..Ctx::default() }).is_forbid());
        assert!(p().evaluate(&m(f64::NAN), &ctx()).is_forbid());
    }

    #[test]
    fn emergency_stop_allows_reads_only() {
        let stopped = Ctx { stopped: true, ..rich() };
        assert!(p().evaluate(&ReadAccount { platform: "stripe".into() }, &stopped).is_allow());
        assert!(p().evaluate(&LocalWork { description: "x".into() }, &stopped).is_forbid());
        assert!(p().evaluate(&spend(1.0), &stopped).is_forbid());
        assert!(p().evaluate(&msg(Channel::Email, "Hi"), &stopped).is_forbid());
    }

    #[test]
    fn reads_are_allowed() {
        assert!(p().evaluate(&ReadAccount { platform: "stripe".into() }, &ctx()).is_allow());
        assert!(p().evaluate(&FetchPublic { platform: "apify".into(), url: "https://api.apify.com/v2/store".into() }, &ctx()).is_allow());
        assert!(p().evaluate(&LocalWork { description: "draft an endpoint".into() }, &ctx()).is_allow());
    }
}
