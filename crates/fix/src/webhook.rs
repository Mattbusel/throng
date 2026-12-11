//! GitHub webhook signature checks and the events that start a fix.

use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::Sha256;

/// Verify `X-Hub-Signature-256` (`sha256=<hex>`) over the raw body, in
/// constant time.
pub fn verify_signature(secret: &[u8], body: &[u8], header: Option<&str>) -> bool {
    let Some(h) = header else { return false };
    let Some(hex_sig) = h.strip_prefix("sha256=") else { return false };
    let Ok(sig) = hex::decode(hex_sig.trim()) else { return false };
    let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(secret) else { return false };
    mac.update(body);
    mac.verify_slice(&sig).is_ok()
}

/// Signature header value for a body (tests and local replay).
pub fn sign(secret: &[u8], body: &[u8]) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret).expect("hmac takes any key length");
    mac.update(body);
    format!("sha256={}", hex::encode(mac.finalize().into_bytes()))
}

/// One failed check on one pull request: the unit of work.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Job {
    pub installation_id: u64,
    pub owner: String,
    pub repo: String,
    pub pr_number: u64,
    pub head_sha: String,
    pub check_run_id: u64,
    pub check_name: String,
}

impl Job {
    pub fn key(&self) -> String {
        format!("{}/{}@{}", self.owner, self.repo, self.head_sha)
    }
}

const FAILED: &[&str] = &["failure", "timed_out"];

/// Turn a webhook delivery into jobs. Only completed, failed check runs on
/// pull requests are work; check runs made by this App are ignored so a
/// diagnosis or fix never triggers another round.
pub fn jobs_from_event(event: &str, payload: &Value, own_app_id: u64) -> Vec<Job> {
    if event != "check_run" || payload["action"] != "completed" {
        return vec![];
    }
    let cr = &payload["check_run"];
    let conclusion = cr["conclusion"].as_str().unwrap_or("");
    if !FAILED.contains(&conclusion) {
        return vec![];
    }
    if cr["app"]["id"].as_u64() == Some(own_app_id) {
        return vec![];
    }
    let (Some(inst), Some(owner), Some(repo), Some(sha), Some(id)) =
        (payload["installation"]["id"].as_u64(), payload["repository"]["owner"]["login"].as_str(), payload["repository"]["name"].as_str(), cr["head_sha"].as_str(), cr["id"].as_u64())
    else {
        return vec![];
    };
    let name = cr["name"].as_str().unwrap_or("check").to_string();
    // check_run.pull_requests lists only PRs whose head is in this repository.
    cr["pull_requests"]
        .as_array()
        .map(|a| a.as_slice())
        .unwrap_or_default()
        .iter()
        .filter_map(|pr| pr["number"].as_u64())
        .map(|n| Job { installation_id: inst, owner: owner.into(), repo: repo.into(), pr_number: n, head_sha: sha.into(), check_run_id: id, check_name: name.clone() })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn event(conclusion: &str, app: u64, prs: Value) -> Value {
        json!({
            "action": "completed",
            "installation": {"id": 42},
            "repository": {"name": "demo", "owner": {"login": "acme"}},
            "check_run": {"id": 7, "name": "test (ubuntu)", "head_sha": "abc123", "conclusion": conclusion,
                          "app": {"id": app}, "pull_requests": prs}
        })
    }

    #[test]
    fn signature_round_trip() {
        let body = br#"{"x":1}"#;
        let h = sign(b"s3cret", body);
        assert!(verify_signature(b"s3cret", body, Some(&h)));
        assert!(!verify_signature(b"other", body, Some(&h)));
        assert!(!verify_signature(b"s3cret", b"{\"x\":2}", Some(&h)));
        assert!(!verify_signature(b"s3cret", body, None));
        assert!(!verify_signature(b"s3cret", body, Some("sha1=00")));
        assert!(!verify_signature(b"s3cret", body, Some("sha256=zz")));
    }

    #[test]
    fn failed_check_on_pr_is_a_job() {
        let j = jobs_from_event("check_run", &event("failure", 15368, json!([{"number": 5}])), 999);
        assert_eq!(j.len(), 1);
        assert_eq!(j[0].pr_number, 5);
        assert_eq!(j[0].installation_id, 42);
        assert_eq!(j[0].key(), "acme/demo@abc123");
    }

    #[test]
    fn other_events_are_not_jobs() {
        assert!(jobs_from_event("check_run", &event("success", 1, json!([{"number": 5}])), 999).is_empty());
        assert!(jobs_from_event("check_run", &event("failure", 1, json!([])), 999).is_empty());
        assert!(jobs_from_event("push", &event("failure", 1, json!([{"number": 5}])), 999).is_empty());
        // Our own check runs never start a round.
        assert!(jobs_from_event("check_run", &event("failure", 999, json!([{"number": 5}])), 999).is_empty());
        let mut e = event("failure", 1, json!([{"number": 5}]));
        e["action"] = json!("created");
        assert!(jobs_from_event("check_run", &e, 999).is_empty());
    }
}
