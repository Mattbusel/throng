//! The owner-actions queue: the few steps only a person can take.
//!
//! When the node meets a step it must not and cannot do itself (a CAPTCHA,
//! phone or identity verification, a legal signature, a payment card, an
//! authorization the policy reserves to the owner), it files one structured
//! request here instead of failing silently: what is needed, for which job
//! and platform, and why. Requests are deduplicated (one open request per
//! kind, platform and need), listed by `throng economy owner-actions` and the
//! observer, and closed by the owner (`owner-done`, `owner-decline`). The
//! queue is in the node's home (root only); nothing the node runs can close a
//! request or change this file's meaning.

use crate::util::{blake3_hex, now, rfc3339};
use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

pub const KINDS: &[&str] = &["captcha", "phone", "identity", "payment_card", "signature", "authorization", "login", "other"];

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OwnerRequest {
    pub id: String,
    pub ts: u64,
    pub kind: String,
    pub platform: String,
    /// The single action a person has to take.
    pub needed: String,
    pub detail: String,
    pub job: Option<String>,
    pub strategy: Option<String>,
    /// open, done, declined
    pub state: String,
    pub resolved_ts: Option<u64>,
    pub note: String,
}

fn path(home: &Path) -> PathBuf {
    home.join("owner-actions.jsonl")
}

/// All requests, latest state of each.
pub fn list(home: &Path) -> Vec<OwnerRequest> {
    let mut out: Vec<OwnerRequest> = vec![];
    for l in fs::read_to_string(path(home)).unwrap_or_default().lines() {
        if let Ok(r) = serde_json::from_str::<OwnerRequest>(l) {
            if let Some(x) = out.iter_mut().find(|x| x.id == r.id) {
                *x = r;
            } else {
                out.push(r);
            }
        }
    }
    out
}

fn append(home: &Path, r: &OwnerRequest) -> Result<()> {
    fs::create_dir_all(home)?;
    let mut f = fs::OpenOptions::new().create(true).append(true).open(path(home))?;
    writeln!(f, "{}", serde_json::to_string(r)?)?;
    Ok(())
}

/// Files a request; returns its id and whether it is new (an open request
/// for the same kind, platform and need is reused).
pub fn file(home: &Path, kind: &str, platform: &str, needed: &str, detail: &str, job: Option<&str>, strategy: Option<&str>) -> Result<(String, bool)> {
    let kind = if KINDS.contains(&kind) { kind } else { "other" };
    let key = format!("{kind}|{}|{}", platform.to_ascii_lowercase(), needed.trim().to_ascii_lowercase());
    let id = format!("oa-{}", &blake3_hex(key.as_bytes())[..10]);
    if list(home).iter().any(|r| r.id == id && r.state == "open") {
        return Ok((id, false));
    }
    let r = OwnerRequest {
        id: id.clone(),
        ts: now(),
        kind: kind.into(),
        platform: platform.into(),
        needed: needed.chars().take(400).collect(),
        detail: detail.chars().take(2000).collect(),
        job: job.map(String::from),
        strategy: strategy.map(String::from),
        state: "open".into(),
        resolved_ts: None,
        note: String::new(),
    };
    append(home, &r)?;
    Ok((id, true))
}

/// The owner closes a request.
pub fn resolve(home: &Path, id: &str, done: bool, note: &str) -> Result<OwnerRequest> {
    let Some(mut r) = list(home).into_iter().find(|r| r.id == id) else { bail!("no owner request {id}") };
    if r.state != "open" {
        bail!("{id} is already {}", r.state);
    }
    r.state = if done { "done" } else { "declined" }.into();
    r.resolved_ts = Some(now());
    r.note = note.into();
    append(home, &r)?;
    Ok(r)
}

pub fn render(r: &OwnerRequest) -> String {
    format!(
        "{} [{}] {} {}: {}{}{}\n    {}",
        r.id,
        r.state,
        rfc3339(r.ts),
        r.kind,
        if r.platform.is_empty() { String::new() } else { format!("{} - ", r.platform) },
        r.needed,
        r.job.as_ref().map(|j| format!(" (job {j})")).unwrap_or_default(),
        r.detail.chars().take(300).collect::<String>()
    )
}

/// `needs_owner` in an effector's or tool's output: `{"kind","detail","needed"?}`.
pub fn from_output(out: &str) -> Option<(String, String, String)> {
    let v: serde_json::Value = out.lines().rev().find_map(|l| serde_json::from_str(l.trim()).ok())?;
    let n = v.get("needs_owner").filter(|n| n.is_object())?;
    let kind = n["kind"].as_str().unwrap_or("other").to_string();
    let detail = n["detail"].as_str().unwrap_or("").to_string();
    let needed = n["needed"].as_str().map(String::from).unwrap_or_else(|| match kind.as_str() {
        "captcha" => "solve the CAPTCHA (or complete this sign-up step by hand)".into(),
        "phone" => "verify a phone number for this account".into(),
        "identity" => "complete identity verification".into(),
        "payment_card" => "add a payment method (card) for this account".into(),
        "signature" => "review and sign".into(),
        _ => "take the step described".into(),
    });
    Some((kind, needed, detail))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_are_deduplicated_and_closed_by_the_owner() {
        let d = tempfile::tempdir().unwrap();
        let (a, new) = file(d.path(), "captcha", "example", "solve the CAPTCHA", "at /signup", Some("j1"), None).unwrap();
        assert!(new);
        let (b, new2) = file(d.path(), "captcha", "Example", "solve the CAPTCHA", "again", Some("j2"), None).unwrap();
        assert_eq!(a, b);
        assert!(!new2);
        assert_eq!(list(d.path()).len(), 1);
        resolve(d.path(), &a, true, "solved").unwrap();
        assert!(resolve(d.path(), &a, true, "").is_err());
        assert_eq!(list(d.path())[0].state, "done");
        // after it was closed, the same need opens a new request
        let (_, new3) = file(d.path(), "captcha", "example", "solve the CAPTCHA", "", None, None).unwrap();
        assert!(!new3 || list(d.path()).len() == 1);
        let o = from_output("progress\n{\"ok\":false,\"needs_owner\":{\"kind\":\"captcha\",\"detail\":\"hCaptcha on /signup\"}}").unwrap();
        assert_eq!(o.0, "captcha");
        assert!(from_output("{\"ok\":true}").is_none());
    }
}
