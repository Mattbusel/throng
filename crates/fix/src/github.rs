//! The GitHub calls the service makes, behind a trait so the pipeline can be
//! tested without the network.

use anyhow::{anyhow, Context, Result};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PullRequest {
    pub number: u64,
    pub state: String,
    pub head_sha: String,
    pub head_ref: String,
    /// Clone URL of the repository the head branch lives in.
    pub head_clone_url: String,
    /// "owner/name" of the head repository.
    pub head_repo: String,
    pub base_repo: String,
}

impl PullRequest {
    pub fn is_fork(&self) -> bool {
        !self.head_repo.eq_ignore_ascii_case(&self.base_repo)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FailedCheck {
    pub id: u64,
    pub name: String,
    /// Set when the check is a GitHub Actions job (its logs can be read).
    pub actions_job: bool,
}

/// A short-lived installation token. Never logged or written to disk.
#[derive(Clone)]
pub struct Token(pub String);

impl std::fmt::Debug for Token {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Token(***)")
    }
}

#[async_trait]
pub trait GitHub: Send + Sync {
    async fn installation_token(&self, installation_id: u64) -> Result<Token>;
    async fn pull_request(&self, t: &Token, owner: &str, repo: &str, number: u64) -> Result<PullRequest>;
    async fn failed_checks(&self, t: &Token, owner: &str, repo: &str, sha: &str) -> Result<Vec<FailedCheck>>;
    async fn job_logs(&self, t: &Token, owner: &str, repo: &str, job_id: u64) -> Result<String>;
    async fn comment(&self, t: &Token, owner: &str, repo: &str, number: u64, body: &str) -> Result<()>;
}

/// The REST implementation, authenticating as the App.
pub struct GitHubApp {
    api: String,
    app_id: u64,
    key: jsonwebtoken::EncodingKey,
    http: reqwest::Client,
}

impl GitHubApp {
    pub fn new(api: &str, app_id: u64, pem: &[u8]) -> Result<GitHubApp> {
        let key = jsonwebtoken::EncodingKey::from_rsa_pem(pem).context("parsing the App private key")?;
        let http = reqwest::Client::builder().user_agent(concat!("throng-fix/", env!("CARGO_PKG_VERSION"))).timeout(Duration::from_secs(60)).build()?;
        Ok(GitHubApp { api: api.trim_end_matches('/').to_string(), app_id, key, http })
    }

    /// App JWT: issued a minute in the past for clock drift, valid 9 minutes.
    fn jwt(&self) -> Result<String> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
        let claims = json!({"iat": now - 60, "exp": now + 540, "iss": self.app_id.to_string()});
        Ok(jsonwebtoken::encode(&jsonwebtoken::Header::new(jsonwebtoken::Algorithm::RS256), &claims, &self.key)?)
    }

    fn req(&self, m: reqwest::Method, path: &str, bearer: &str) -> reqwest::RequestBuilder {
        self.http.request(m, format!("{}{}", self.api, path)).bearer_auth(bearer).header("Accept", "application/vnd.github+json").header("X-GitHub-Api-Version", "2022-11-28")
    }

    async fn get_json(&self, t: &Token, path: &str) -> Result<Value> {
        let r = self.req(reqwest::Method::GET, path, &t.0).send().await?;
        let s = r.status();
        if !s.is_success() {
            return Err(anyhow!("GET {path}: {s}"));
        }
        Ok(r.json().await?)
    }
}

#[async_trait]
impl GitHub for GitHubApp {
    async fn installation_token(&self, installation_id: u64) -> Result<Token> {
        let path = format!("/app/installations/{installation_id}/access_tokens");
        let r = self.req(reqwest::Method::POST, &path, &self.jwt()?).send().await?;
        let s = r.status();
        if !s.is_success() {
            return Err(anyhow!("installation token for {installation_id}: {s}"));
        }
        let v: Value = r.json().await?;
        v["token"].as_str().map(|t| Token(t.to_string())).ok_or_else(|| anyhow!("no token in response"))
    }

    async fn pull_request(&self, t: &Token, owner: &str, repo: &str, number: u64) -> Result<PullRequest> {
        let v = self.get_json(t, &format!("/repos/{owner}/{repo}/pulls/{number}")).await?;
        parse_pull(&v)
    }

    async fn failed_checks(&self, t: &Token, owner: &str, repo: &str, sha: &str) -> Result<Vec<FailedCheck>> {
        let mut out = Vec::new();
        for page in 1..=5 {
            let v = self.get_json(t, &format!("/repos/{owner}/{repo}/commits/{sha}/check-runs?filter=latest&per_page=100&page={page}")).await?;
            let runs = v["check_runs"].as_array().cloned().unwrap_or_default();
            out.extend(parse_failed(&runs));
            if runs.len() < 100 {
                break;
            }
        }
        Ok(out)
    }

    async fn job_logs(&self, t: &Token, owner: &str, repo: &str, job_id: u64) -> Result<String> {
        // Answers with a redirect to a short-lived download URL; reqwest
        // follows it (and drops the Authorization header across hosts).
        let path = format!("/repos/{owner}/{repo}/actions/jobs/{job_id}/logs");
        let r = self.req(reqwest::Method::GET, &path, &t.0).send().await?;
        let s = r.status();
        if !s.is_success() {
            return Err(anyhow!("GET {path}: {s}"));
        }
        Ok(r.text().await?)
    }

    async fn comment(&self, t: &Token, owner: &str, repo: &str, number: u64, body: &str) -> Result<()> {
        let path = format!("/repos/{owner}/{repo}/issues/{number}/comments");
        let r = self.req(reqwest::Method::POST, &path, &t.0).json(&json!({"body": body})).send().await?;
        let s = r.status();
        if !s.is_success() {
            return Err(anyhow!("POST {path}: {s}"));
        }
        Ok(())
    }
}

pub fn parse_pull(v: &Value) -> Result<PullRequest> {
    let s = |p: &str| v.pointer(p).and_then(|x| x.as_str()).map(String::from).ok_or_else(|| anyhow!("pull request field {p} missing"));
    Ok(PullRequest {
        number: v["number"].as_u64().ok_or_else(|| anyhow!("no number"))?,
        state: s("/state")?,
        head_sha: s("/head/sha")?,
        head_ref: s("/head/ref")?,
        // A deleted fork has head.repo = null.
        head_clone_url: s("/head/repo/clone_url")?,
        head_repo: s("/head/repo/full_name")?,
        base_repo: s("/base/repo/full_name")?,
    })
}

pub fn parse_failed(runs: &[Value]) -> Vec<FailedCheck> {
    runs.iter()
        .filter(|r| matches!(r["conclusion"].as_str(), Some("failure") | Some("timed_out")))
        .filter_map(|r| Some(FailedCheck { id: r["id"].as_u64()?, name: r["name"].as_str().unwrap_or("check").to_string(), actions_job: r["app"]["slug"].as_str() == Some("github-actions") }))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_pull_and_fork() {
        let v = json!({"number": 3, "state": "open",
            "head": {"sha": "s", "ref": "feat", "repo": {"clone_url": "https://github.com/me/demo.git", "full_name": "me/demo"}},
            "base": {"repo": {"full_name": "acme/demo"}}});
        let p = parse_pull(&v).unwrap();
        assert!(p.is_fork());
        assert_eq!(p.head_ref, "feat");
        let mut v2 = v.clone();
        v2["head"]["repo"] = Value::Null;
        assert!(parse_pull(&v2).is_err());
    }

    #[test]
    fn keeps_only_failures() {
        let runs = vec![
            json!({"id": 1, "name": "a", "conclusion": "success", "app": {"slug": "github-actions"}}),
            json!({"id": 2, "name": "b", "conclusion": "failure", "app": {"slug": "github-actions"}}),
            json!({"id": 3, "name": "c", "conclusion": "timed_out", "app": {"slug": "circleci"}}),
        ];
        let f = parse_failed(&runs);
        assert_eq!(f.iter().map(|c| c.id).collect::<Vec<_>>(), vec![2, 3]);
        assert!(f[0].actions_job && !f[1].actions_job);
    }

    #[test]
    fn token_debug_is_masked() {
        assert_eq!(format!("{:?}", Token("ghs_secret".into())), "Token(***)");
    }
}
