//! The actions log, [`Cleared`], contacts and the emergency stop.
//!
//! Nothing waits on a person. [`authorize`] runs the policy; an allowed
//! action comes back as a [`Cleared`] (the only thing a coordinator accepts,
//! with private fields so no other path can make one), and every decision,
//! allowed or forbidden, is appended to `actions.jsonl` with the full action,
//! the verdict, the limits it was checked against and the job it became.
//! The log is hash-chained like the ledger, with the same torn-tail repair
//! and tail anchor.
//!
//! The emergency stop is a `STOP` file in the node home. `throng economy
//! stop` sets it (anyone may stop); `throng economy resume` clears it only on
//! an interactive terminal with a typed confirmation, so an agent driving the
//! CLI through pipes cannot restart the node.

use crate::policy::{Action, Contact, Ctx, Policy, Verdict};
use crate::util::{blake3_hex, now, read_json_or_default, write_json_atomic};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};

/// An action the policy allowed. Only [`authorize`] makes one.
#[derive(Clone, Debug)]
pub struct Cleared {
    action: Action,
    limits: Value,
}

impl Cleared {
    pub fn action(&self) -> &Action {
        &self.action
    }
    /// The limits it was checked against (logged with the job).
    pub fn limits(&self) -> &Value {
        &self.limits
    }
}

pub fn limits_of(policy: &Policy, ctx: &Ctx) -> Value {
    serde_json::json!({
        "stopped": ctx.stopped,
        "model_spent_today_usd": ctx.model_spent_today_usd,
        "model_daily_cap_usd": policy.cfg.model_daily_cap_usd,
        "realized_net_usd": ctx.realized_net_usd,
        "reinvested_usd": ctx.reinvested_usd,
        "reinvest_room_usd": ctx.reinvest_room(policy.cfg.reinvest_share),
        "spent_today_usd": ctx.spent_today_usd,
        "spend_daily_cap_usd": policy.cfg.spend_daily_cap_usd,
        "spend_per_strategy_cap_usd": policy.cfg.spend_per_strategy_cap_usd,
        "messages_today": ctx.messages_today,
        "messages_per_day": policy.cfg.messages_per_day,
    })
}

/// Run the policy. Allowed actions come back cleared; forbidden ones as the reason.
pub fn authorize(policy: &Policy, action: Action, ctx: &Ctx) -> std::result::Result<Cleared, String> {
    match policy.evaluate(&action, ctx) {
        Verdict::Allow => Ok(Cleared { limits: limits_of(policy, ctx), action }),
        Verdict::Forbid(r) => Err(r),
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Record {
    pub seq: u64,
    pub ts: u64,
    pub strategy: Option<String>,
    pub action: Action,
    pub verdict: Verdict,
    /// Why the node took it.
    pub why: String,
    pub limits: Value,
    /// The job it became (allowed actions).
    pub job: Option<String>,
    pub prev: String,
    /// `execute`: the execution-time check of a job's side effect by the
    /// policy gate (the record of the decision to queue it has none).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage: Option<String>,
}

pub struct ActionLog {
    path: PathBuf,
    recs: Vec<Record>,
    hashes: Vec<String>,
    pub repaired_bytes: u64,
}

impl ActionLog {
    pub fn open(path: &Path) -> Result<ActionLog> {
        if let Some(d) = path.parent() {
            fs::create_dir_all(d)?;
        }
        let mut bytes = match fs::read(path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(e).with_context(|| format!("read {}", path.display())),
        };
        let mut repaired = 0u64;
        let keep = bytes.iter().rposition(|&b| b == b'\n').map(|i| i + 1).unwrap_or(0);
        if keep < bytes.len() {
            repaired = (bytes.len() - keep) as u64;
            bytes.truncate(keep);
            let f = OpenOptions::new().write(true).open(path)?;
            f.set_len(keep as u64)?;
            f.sync_all()?;
        }
        let (mut recs, mut hashes, mut head) = (Vec::new(), Vec::new(), String::new());
        for (i, line) in bytes.split(|&b| b == b'\n').filter(|l| !l.is_empty()).enumerate() {
            let r: Record = serde_json::from_slice(line).with_context(|| format!("actions log line {} does not parse", i + 1))?;
            if r.prev != head || r.seq != i as u64 {
                bail!("actions log hash chain broken at line {}: the file was edited", i + 1);
            }
            head = blake3_hex(line);
            hashes.push(head.clone());
            recs.push(r);
        }
        Ok(ActionLog { path: path.to_path_buf(), recs, hashes, repaired_bytes: repaired })
    }

    pub fn records(&self) -> &[Record] {
        &self.recs
    }

    pub fn head(&self) -> &str {
        self.hashes.last().map(|s| s.as_str()).unwrap_or("")
    }

    pub fn check_anchor(&self, len: u64, head: &str) -> Result<()> {
        if len == 0 {
            return Ok(());
        }
        match self.hashes.get(len as usize - 1) {
            Some(h) if h == head => Ok(()),
            Some(_) => bail!("actions log line {len} changed since it was anchored"),
            None => bail!("actions log is shorter than its anchor ({len}): entries were removed"),
        }
    }

    pub fn append(&mut self, strategy: Option<&str>, action: Action, verdict: Verdict, why: &str, limits: Value, job: Option<String>) -> Result<&Record> {
        self.append_stage(strategy, action, verdict, why, limits, job, None)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn append_stage(&mut self, strategy: Option<&str>, action: Action, verdict: Verdict, why: &str, limits: Value, job: Option<String>, stage: Option<&str>) -> Result<&Record> {
        let r = Record {
            seq: self.recs.len() as u64,
            ts: now(),
            strategy: strategy.map(String::from),
            action,
            verdict,
            why: why.into(),
            limits,
            job,
            prev: self.head().to_string(),
            stage: stage.map(String::from),
        };
        let line = serde_json::to_string(&r)?;
        let mut f = OpenOptions::new().create(true).append(true).open(&self.path)?;
        f.write_all(format!("{line}\n").as_bytes())?;
        f.sync_data()?;
        self.hashes.push(blake3_hex(line.as_bytes()));
        self.recs.push(r);
        Ok(self.recs.last().unwrap())
    }

    /// Allowed messages sent on the UTC day of `ts`.
    pub fn messages_on_day(&self, ts: u64) -> u64 {
        let d = crate::util::day(ts);
        self.recs.iter().filter(|r| r.stage.is_none() && r.verdict.is_allow() && matches!(r.action, Action::SendMessage { .. }) && crate::util::day(r.ts) == d).count() as u64
    }
}

/// `contacts.json`: recipient history. Opt-outs are permanent.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Contacts(pub BTreeMap<String, Contact>);

impl Contacts {
    pub fn load(home: &Path) -> Result<Contacts> {
        read_json_or_default(&home.join("contacts.json"))
    }
    pub fn save(&self, home: &Path) -> Result<()> {
        write_json_atomic(&home.join("contacts.json"), self)
    }
    fn key(who: &str) -> String {
        who.trim().to_ascii_lowercase()
    }
    pub fn sent(&mut self, who: &str, ts: u64) {
        let c = self.0.entry(Self::key(who)).or_default();
        c.first_contacted.get_or_insert(ts);
        c.last_contacted = Some(ts);
        c.messages += 1;
        // a new message waits for a new reply
        c.replied = false;
    }
    pub fn replied(&mut self, who: &str) {
        self.0.entry(Self::key(who)).or_default().replied = true;
    }
    pub fn opt_out(&mut self, who: &str) {
        self.0.entry(Self::key(who)).or_default().opted_out = true;
    }
}

pub fn stop_path(home: &Path) -> PathBuf {
    home.join("STOP")
}

pub fn is_stopped(home: &Path) -> bool {
    stop_path(home).exists()
}

pub fn stop(home: &Path, reason: &str) -> Result<()> {
    fs::create_dir_all(home)?;
    fs::write(stop_path(home), format!("{} {reason}\n", crate::util::rfc3339(now())))?;
    Ok(())
}

/// Clear the stop. Needs a person at a terminal typing RESUME.
pub fn resume(home: &Path) -> Result<()> {
    if !std::io::stdin().is_terminal() || !std::io::stderr().is_terminal() {
        bail!("resume needs an interactive terminal; the node stays stopped");
    }
    eprint!("Type RESUME to let the node act again: ");
    std::io::stderr().flush()?;
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line)?;
    if line.trim() != "RESUME" {
        bail!("not confirmed; the node stays stopped");
    }
    match fs::remove_file(stop_path(home)) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::{test_config, Channel};

    #[test]
    fn allowed_and_forbidden_actions_are_logged_in_a_chain() {
        let d = tempfile::tempdir().unwrap();
        let p = Policy::new(test_config());
        let mut log = ActionLog::open(&d.path().join("actions.jsonl")).unwrap();
        let ok = authorize(&p, Action::PublishListing { platform: "x402".into(), title: "geo API".into(), body: "Pay per call.".into(), price_usd: Some(0.005) }, &Ctx::default()).unwrap();
        log.append(Some("s1"), ok.action().clone(), Verdict::Allow, "list it", ok.limits().clone(), Some("job-1".into())).unwrap();
        let bad = Action::Deliver { buyer: "b".into(), item: "i".into(), paid: false };
        let why = authorize(&p, bad.clone(), &Ctx::default()).unwrap_err();
        log.append(Some("s1"), bad, Verdict::Forbid(why), "", Value::Null, None).unwrap();
        let (len, head) = (log.records().len() as u64, log.head().to_string());
        let l2 = ActionLog::open(&d.path().join("actions.jsonl")).unwrap();
        assert_eq!(l2.records().len(), 2);
        l2.check_anchor(len, &head).unwrap();
        let t = fs::read_to_string(d.path().join("actions.jsonl")).unwrap().replacen("geo API", "geo APX", 1);
        fs::write(d.path().join("actions.jsonl"), t).unwrap();
        assert!(ActionLog::open(&d.path().join("actions.jsonl")).is_err());
    }

    #[test]
    fn contacts_opt_out_is_permanent_and_messages_are_counted() {
        let d = tempfile::tempdir().unwrap();
        let mut c = Contacts::default();
        c.sent("A@x.com", 10);
        c.replied("a@x.com");
        c.opt_out("a@x.com");
        c.save(d.path()).unwrap();
        let c = Contacts::load(d.path()).unwrap();
        let ctx = Ctx { contacts: c.0.clone(), ..Ctx::default() };
        let m = Action::SendMessage {
            channel: Channel::Email,
            platform: "email".into(),
            to: vec!["a@x.com".into()],
            body: "Hi. 1 Test St, Testville. Reply STOP to opt out.".into(),
            as_identity: "Tensorust LLC".into(),
        };
        assert!(Policy::new(test_config()).evaluate(&m, &ctx).is_forbid());
    }

    #[test]
    fn stop_and_resume() {
        let d = tempfile::tempdir().unwrap();
        stop(d.path(), "test").unwrap();
        assert!(is_stopped(d.path()));
        if !(std::io::stdin().is_terminal() && std::io::stderr().is_terminal()) {
            assert!(resume(d.path()).is_err());
            assert!(is_stopped(d.path()));
        }
    }
}
