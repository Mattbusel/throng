//! The earnings ledger: the node's only success metric.
//!
//! One JSON entry per line, append-only, hash-chained (`prev` is the blake3 of
//! the previous line). Amounts are signed micro-USD (`i64`, 1 USD =
//! 1_000_000): income is positive; refunds, fees and costs are negative.
//! USDC has 6 decimals, so on-chain amounts map exactly.
//!
//! Net = the sum of **settled** USD entries whose kind counts toward net.
//! Pending income is reported apart and never counted. Inbound transfers that
//! are not attributable revenue (`kind = inbound`) are kept for visibility and
//! never counted.
//!
//! Crash safety: each entry is one `write_all` of the line plus `\n`, then
//! `sync_data`. On open, a torn last line (no newline, or unparsable) is cut
//! off; any break in the hash chain before that is an error, and no net is
//! computed from a ledger that does not verify.

use crate::util::{blake3_hex, day, now};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

/// Signed micro-USD.
pub type Micros = i64;

pub const MICROS_PER_USD: i64 = 1_000_000;

pub fn usd(m: Micros) -> f64 {
    m as f64 / MICROS_PER_USD as f64
}

pub fn from_cents(c: i64) -> Micros {
    c.saturating_mul(10_000)
}

pub fn from_usd(x: f64) -> Micros {
    (x * MICROS_PER_USD as f64).round() as Micros
}

pub fn fmt_usd(m: Micros) -> String {
    let sign = if m < 0 { "-" } else { "" };
    let a = m.unsigned_abs();
    format!("{sign}${}.{:06}", a / 1_000_000, a % 1_000_000)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, PartialOrd, Ord)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// Money received for work or product (gross, before fees).
    Income,
    /// Refunds, disputes, chargebacks (negative).
    Refund,
    /// Processor fees (negative).
    Fee,
    /// Model, API, platform and hosting spend (negative).
    Cost,
    /// Money that arrived but is not attributable revenue (own-wallet
    /// sweeps, plain transfers). Never counted.
    Inbound,
    /// Owner money put in to spend (seed capital). Never earnings, never net.
    Contribution,
}

impl Kind {
    pub fn counts(self) -> bool {
        !matches!(self, Kind::Inbound | Kind::Contribution)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub seq: u64,
    /// Unix seconds of the event at its source.
    pub ts: u64,
    pub recorded_at: u64,
    /// e.g. `stripe:acct_..`, `x402:base`, `apify:usage`, `model:node`.
    pub source: String,
    /// Unique per source (and per settled state).
    pub external_id: String,
    pub kind: Kind,
    pub amount: Micros,
    pub currency: String,
    pub settled: bool,
    /// Attribution tag: the strategy or channel that earned or spent it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strategy: Option<String>,
    /// Where to re-read it (object id, tx hash, endpoint).
    pub evidence: String,
    /// blake3 of the previous line, "" for the first.
    pub prev: String,
}

/// An entry to append; `seq`, `recorded_at` and `prev` are filled in.
#[derive(Clone, Debug)]
pub struct NewEntry {
    pub ts: u64,
    pub source: String,
    pub external_id: String,
    pub kind: Kind,
    pub amount: Micros,
    pub currency: String,
    pub settled: bool,
    pub strategy: Option<String>,
    pub evidence: String,
}

impl NewEntry {
    pub fn usd(ts: u64, source: &str, external_id: &str, kind: Kind, amount: Micros, settled: bool, evidence: &str) -> NewEntry {
        NewEntry { ts, source: source.into(), external_id: external_id.into(), kind, amount, currency: "usd".into(), settled, strategy: None, evidence: evidence.into() }
    }
    pub fn tagged(mut self, strategy: Option<String>) -> NewEntry {
        self.strategy = strategy;
        self
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Totals {
    pub income: Micros,
    pub refunds: Micros,
    pub fees: Micros,
    pub costs: Micros,
    /// income + refunds + fees + costs, settled USD only.
    pub net: Micros,
    /// Income not yet settled (not in net).
    pub pending_income: Micros,
    /// Inbound transfers that are not revenue (not in net).
    pub inbound_unattributed: Micros,
    /// Owner contributions (seed capital): spendable, never earnings.
    #[serde(default)]
    pub contributions: Micros,
    pub entries: u64,
}

impl Totals {
    fn add(&mut self, e: &Entry) {
        self.entries += 1;
        if e.currency != "usd" {
            return;
        }
        if !e.settled {
            if e.kind == Kind::Income {
                self.pending_income += e.amount;
            }
            return;
        }
        match e.kind {
            Kind::Income => self.income += e.amount,
            Kind::Refund => self.refunds += e.amount,
            Kind::Fee => self.fees += e.amount,
            Kind::Cost => self.costs += e.amount,
            Kind::Inbound => {
                self.inbound_unattributed += e.amount;
                return;
            }
            Kind::Contribution => {
                self.contributions += e.amount;
                return;
            }
        }
        self.net += e.amount;
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Summary {
    pub all: Totals,
    pub by_source: BTreeMap<String, Totals>,
    /// Keyed by strategy tag; untagged entries are under "(overhead)".
    pub by_strategy: BTreeMap<String, Totals>,
    pub non_usd_entries: u64,
    pub since: Option<u64>,
}

pub struct Ledger {
    path: PathBuf,
    entries: Vec<Entry>,
    head: String,
    /// blake3 of each line, for anchoring (see [`Ledger::check_anchor`]).
    hashes: Vec<String>,
    keys: HashSet<(String, String, bool)>,
    /// Bytes cut from a torn tail on open (0 normally).
    pub repaired_bytes: u64,
}

impl Ledger {
    /// Open (or create) and verify a ledger file.
    pub fn open(path: &Path) -> Result<Ledger> {
        if let Some(d) = path.parent() {
            fs::create_dir_all(d)?;
        }
        let mut bytes = match fs::read(path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(e).with_context(|| format!("read {}", path.display())),
        };
        // Cut a torn tail: everything after the last newline, and a last
        // complete line that does not parse (a crash between write and sync).
        let mut repaired = 0u64;
        let keep = bytes.iter().rposition(|&b| b == b'\n').map(|i| i + 1).unwrap_or(0);
        if keep < bytes.len() {
            repaired += (bytes.len() - keep) as u64;
            bytes.truncate(keep);
        }
        loop {
            if bytes.is_empty() {
                break;
            }
            let start = bytes[..bytes.len() - 1].iter().rposition(|&b| b == b'\n').map(|i| i + 1).unwrap_or(0);
            if serde_json::from_slice::<Entry>(&bytes[start..bytes.len() - 1]).is_ok() {
                break;
            }
            repaired += (bytes.len() - start) as u64;
            bytes.truncate(start);
        }
        if repaired > 0 {
            let mut f = OpenOptions::new().write(true).open(path)?;
            f.set_len(bytes.len() as u64)?;
            f.sync_all()?;
            let _ = f.flush();
        }
        let mut entries = Vec::new();
        let mut head = String::new();
        let mut keys = HashSet::new();
        let mut hashes = Vec::new();
        for (i, line) in bytes.split(|&b| b == b'\n').filter(|l| !l.is_empty()).enumerate() {
            let e: Entry = serde_json::from_slice(line).with_context(|| format!("ledger line {} does not parse", i + 1))?;
            if e.prev != head {
                bail!("ledger hash chain broken at line {} (seq {}): the file was edited", i + 1, e.seq);
            }
            if e.seq != i as u64 {
                bail!("ledger seq out of order at line {}", i + 1);
            }
            head = blake3_hex(line);
            hashes.push(head.clone());
            keys.insert((e.source.clone(), e.external_id.clone(), e.settled));
            entries.push(e);
        }
        Ok(Ledger { path: path.to_path_buf(), entries, head, hashes, keys, repaired_bytes: repaired })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn head(&self) -> &str {
        &self.head
    }

    /// The chain only links lines to each other, so an edit of the newest
    /// line would go unseen. The node stores (length, head) after every tick
    /// and checks it here: the line at that length must still hash the same.
    pub fn check_anchor(&self, len: u64, head: &str) -> Result<()> {
        if len == 0 {
            return Ok(());
        }
        match self.hashes.get(len as usize - 1) {
            Some(h) if h == head => Ok(()),
            Some(_) => bail!("ledger line {len} changed since it was anchored: the file was edited"),
            None => bail!("ledger is shorter ({} lines) than its anchor ({len}): entries were removed", self.hashes.len()),
        }
    }

    pub fn has(&self, source: &str, external_id: &str, settled: bool) -> bool {
        self.keys.contains(&(source.to_string(), external_id.to_string(), settled))
    }

    /// Append one entry. Returns false (and writes nothing) when the same
    /// (source, external_id, settled) is already recorded, so a connector can
    /// re-read overlapping windows safely.
    pub fn append(&mut self, n: NewEntry) -> Result<bool> {
        if self.has(&n.source, &n.external_id, n.settled) {
            return Ok(false);
        }
        if n.currency.is_empty() || n.source.is_empty() || n.external_id.is_empty() {
            bail!("ledger entry needs a source, an external id and a currency");
        }
        let sign_ok = match n.kind {
            Kind::Income | Kind::Inbound | Kind::Contribution => n.amount >= 0,
            Kind::Fee => n.amount <= 0,
            // A spend is booked as a cost when its job is queued; if the
            // spend never happens, the executor releases it with a positive
            // `spend:node` entry `<job>:released` (and only that).
            Kind::Cost => n.amount <= 0 || (n.source == "spend:node" && n.external_id.ends_with(":released")),
            Kind::Refund => true,
        };
        if !sign_ok {
            bail!("{:?} entry with amount {} has the wrong sign", n.kind, n.amount);
        }
        let e = Entry {
            seq: self.entries.len() as u64,
            ts: n.ts,
            recorded_at: now(),
            source: n.source,
            external_id: n.external_id,
            kind: n.kind,
            amount: n.amount,
            currency: n.currency.to_ascii_lowercase(),
            settled: n.settled,
            strategy: n.strategy,
            evidence: n.evidence,
            prev: self.head.clone(),
        };
        let line = serde_json::to_string(&e)?;
        let mut f = OpenOptions::new().create(true).append(true).open(&self.path).with_context(|| format!("open {}", self.path.display()))?;
        let mut buf = line.clone().into_bytes();
        buf.push(b'\n');
        f.write_all(&buf)?;
        f.sync_data()?;
        self.head = blake3_hex(line.as_bytes());
        self.hashes.push(self.head.clone());
        self.keys.insert((e.source.clone(), e.external_id.clone(), e.settled));
        self.entries.push(e);
        Ok(true)
    }

    /// Settled entries supersede pending ones with the same id: a pending
    /// entry counts toward `pending_income` only while no settled twin exists.
    pub fn summary(&self, since: Option<u64>) -> Summary {
        let mut s = Summary { since, ..Default::default() };
        for e in &self.entries {
            if since.is_some_and(|t| e.ts < t) {
                continue;
            }
            if !e.settled && self.has(&e.source, &e.external_id, true) {
                continue;
            }
            if e.currency != "usd" {
                s.non_usd_entries += 1;
            }
            s.all.add(e);
            s.by_source.entry(e.source.clone()).or_default().add(e);
            s.by_strategy.entry(e.strategy.clone().unwrap_or_else(|| "(overhead)".into())).or_default().add(e);
        }
        s
    }

    /// Like [`Ledger::summary`], over the entries `keep` accepts.
    pub fn summary_where(&self, keep: impl Fn(&Entry) -> bool) -> Summary {
        let mut s = Summary::default();
        for e in &self.entries {
            if !keep(e) {
                continue;
            }
            if !e.settled && self.has(&e.source, &e.external_id, true) {
                continue;
            }
            if e.currency != "usd" {
                s.non_usd_entries += 1;
            }
            s.all.add(e);
            s.by_source.entry(e.source.clone()).or_default().add(e);
            s.by_strategy.entry(e.strategy.clone().unwrap_or_else(|| "(overhead)".into())).or_default().add(e);
        }
        s
    }

    /// Realized net of one strategy tag (settled USD, counted kinds only).
    pub fn strategy_net(&self, tag: &str) -> Micros {
        self.summary(None).by_strategy.get(tag).map(|t| t.net).unwrap_or(0)
    }

    /// Realized net per UTC day for one tag (for decide evidence).
    pub fn daily_net(&self, tag: Option<&str>) -> BTreeMap<String, Micros> {
        let mut m = BTreeMap::new();
        for e in &self.entries {
            if !e.settled || e.currency != "usd" || !e.kind.counts() {
                continue;
            }
            if tag.is_some_and(|t| e.strategy.as_deref() != Some(t)) {
                continue;
            }
            *m.entry(day(e.ts)).or_insert(0) += e.amount;
        }
        m
    }

    /// Total of cost entries from `source` on the UTC day of `ts`.
    pub fn spent_on_day(&self, source_prefix: &str, ts: u64) -> Micros {
        let d = day(ts);
        self.entries.iter().filter(|e| e.kind == Kind::Cost && e.source.starts_with(source_prefix) && day(e.ts) == d).map(|e| -e.amount).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn led() -> (tempfile::TempDir, Ledger) {
        let d = tempfile::tempdir().unwrap();
        let l = Ledger::open(&d.path().join("ledger.jsonl")).unwrap();
        (d, l)
    }

    #[test]
    fn net_is_settled_income_minus_refunds_fees_costs() {
        let (_d, mut l) = led();
        let t = 1_765_670_400;
        l.append(NewEntry::usd(t, "stripe:a", "ch1", Kind::Income, from_cents(2900), true, "txn_1").tagged(Some("s1".into()))).unwrap();
        l.append(NewEntry::usd(t, "stripe:a", "ch1:fee", Kind::Fee, -from_cents(114), true, "txn_1").tagged(Some("s1".into()))).unwrap();
        l.append(NewEntry::usd(t, "stripe:a", "re1", Kind::Refund, -from_cents(500), true, "txn_2").tagged(Some("s1".into()))).unwrap();
        l.append(NewEntry::usd(t, "model:node", "m1", Kind::Cost, -250_000, true, "call").tagged(Some("s1".into()))).unwrap();
        l.append(NewEntry::usd(t, "apify:usage", "c1", Kind::Cost, -1_000_000, true, "usage")).unwrap();
        // pending income is not net
        l.append(NewEntry::usd(t, "stripe:a", "ch2", Kind::Income, from_cents(1000), false, "txn_3")).unwrap();
        // inbound transfers are not net
        l.append(NewEntry::usd(t, "x402:base", "0xabc:1", Kind::Inbound, 7_000_000, true, "0xabc")).unwrap();
        let s = l.summary(None);
        assert_eq!(s.all.income, 29_000_000);
        assert_eq!(s.all.fees, -1_140_000);
        assert_eq!(s.all.refunds, -5_000_000);
        assert_eq!(s.all.costs, -1_250_000);
        assert_eq!(s.all.net, 29_000_000 - 1_140_000 - 5_000_000 - 1_250_000);
        assert_eq!(s.all.pending_income, 10_000_000);
        assert_eq!(s.all.inbound_unattributed, 7_000_000);
        assert_eq!(l.strategy_net("s1"), 29_000_000 - 1_140_000 - 5_000_000 - 250_000);
        assert_eq!(s.by_strategy["(overhead)"].net, -1_000_000);
    }

    #[test]
    fn seed_capital_is_never_profit() {
        let (_d, mut l) = led();
        l.append(NewEntry::usd(1, "owner:seed", "seed@50000000", Kind::Contribution, 50_000_000, true, "seed_capital_usd")).unwrap();
        l.append(NewEntry::usd(2, "spend:node", "j1", Kind::Cost, -10_000_000, true, "job")).unwrap();
        let s = l.summary(None);
        assert_eq!(s.all.contributions, 50_000_000);
        assert_eq!(s.all.income, 0);
        assert_eq!(s.all.net, -10_000_000, "seed is not earnings; spending it shows as a loss");
        assert!(l.daily_net(None).values().all(|v| *v == -10_000_000));
        assert!(l.append(NewEntry::usd(3, "owner:seed", "neg", Kind::Contribution, -1, true, "")).is_err());
    }

    #[test]
    fn pending_then_settled_counts_once() {
        let (_d, mut l) = led();
        assert!(l.append(NewEntry::usd(1, "stripe:a", "ch", Kind::Income, 5_000_000, false, "t")).unwrap());
        assert!(!l.append(NewEntry::usd(1, "stripe:a", "ch", Kind::Income, 5_000_000, false, "t")).unwrap());
        assert_eq!(l.summary(None).all.pending_income, 5_000_000);
        assert!(l.append(NewEntry::usd(1, "stripe:a", "ch", Kind::Income, 5_000_000, true, "t")).unwrap());
        let s = l.summary(None);
        assert_eq!(s.all.net, 5_000_000);
        assert_eq!(s.all.pending_income, 0);
    }

    #[test]
    fn wrong_signs_are_refused() {
        let (_d, mut l) = led();
        assert!(l.append(NewEntry::usd(1, "x", "a", Kind::Income, -1, true, "")).is_err());
        assert!(l.append(NewEntry::usd(1, "x", "b", Kind::Cost, 1, true, "")).is_err());
        assert!(l.append(NewEntry::usd(1, "x", "c", Kind::Fee, 1, true, "")).is_err());
    }

    #[test]
    fn non_usd_is_kept_but_not_counted() {
        let (_d, mut l) = led();
        let mut n = NewEntry::usd(1, "stripe:a", "eur1", Kind::Income, 9_000_000, true, "t");
        n.currency = "eur".into();
        l.append(n).unwrap();
        let s = l.summary(None);
        assert_eq!(s.all.net, 0);
        assert_eq!(s.non_usd_entries, 1);
    }

    #[test]
    fn reopen_verifies_chain_and_repairs_torn_tail() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("ledger.jsonl");
        {
            let mut l = Ledger::open(&p).unwrap();
            l.append(NewEntry::usd(1, "s", "a", Kind::Income, 1_000_000, true, "")).unwrap();
            l.append(NewEntry::usd(2, "s", "b", Kind::Income, 2_000_000, true, "")).unwrap();
        }
        // a crash mid-write leaves half a line
        let mut f = OpenOptions::new().append(true).open(&p).unwrap();
        f.write_all(b"{\"seq\":2,\"ts\":3,\"recor").unwrap();
        drop(f);
        let mut l = Ledger::open(&p).unwrap();
        assert!(l.repaired_bytes > 0);
        assert_eq!(l.entries().len(), 2);
        assert_eq!(l.summary(None).all.net, 3_000_000);
        l.append(NewEntry::usd(3, "s", "c", Kind::Income, 1, true, "")).unwrap();
        assert_eq!(Ledger::open(&p).unwrap().entries().len(), 3);
    }

    #[test]
    fn edited_ledger_is_refused() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("ledger.jsonl");
        {
            let mut l = Ledger::open(&p).unwrap();
            l.append(NewEntry::usd(1, "s", "a", Kind::Income, 1_000_000, true, "")).unwrap();
            l.append(NewEntry::usd(2, "s", "b", Kind::Income, 2_000_000, true, "")).unwrap();
        }
        let text = fs::read_to_string(&p).unwrap().replacen("1000000", "9000000", 1);
        fs::write(&p, text).unwrap();
        let err = Ledger::open(&p).err().unwrap().to_string();
        assert!(err.contains("hash chain broken"), "{err}");
    }

    #[test]
    fn anchor_catches_an_edit_of_the_last_line_and_truncation() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("ledger.jsonl");
        let (len, head) = {
            let mut l = Ledger::open(&p).unwrap();
            l.append(NewEntry::usd(1, "s", "a", Kind::Income, 1_000_000, true, "")).unwrap();
            (l.entries().len() as u64, l.head().to_string())
        };
        Ledger::open(&p).unwrap().check_anchor(len, &head).unwrap();
        let text = fs::read_to_string(&p).unwrap().replacen("1000000", "9000000", 1);
        fs::write(&p, text).unwrap();
        assert!(Ledger::open(&p).unwrap().check_anchor(len, &head).is_err());
        fs::write(&p, "").unwrap();
        assert!(Ledger::open(&p).unwrap().check_anchor(len, &head).is_err());
    }

    #[test]
    fn daily_net_and_day_spend() {
        let (_d, mut l) = led();
        let t = 1_765_670_400;
        l.append(NewEntry::usd(t, "model:node", "a", Kind::Cost, -400_000, true, "")).unwrap();
        l.append(NewEntry::usd(t + 100, "model:node", "b", Kind::Cost, -600_000, true, "")).unwrap();
        l.append(NewEntry::usd(t + 86_400, "model:node", "c", Kind::Cost, -1, true, "")).unwrap();
        assert_eq!(l.spent_on_day("model:", t + 5), 1_000_000);
        let dn = l.daily_net(None);
        assert_eq!(dn.len(), 2);
        assert_eq!(fmt_usd(-1_250_000), "-$1.250000");
    }
}
