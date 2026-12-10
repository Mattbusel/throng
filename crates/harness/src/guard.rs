//! The safety guard.
//!
//! Parallel agents amplify every mistake: one agent running `git push` is a
//! bad day, forty doing it inside a minute can get an account flagged for
//! automated abuse. The guard sits between every agent and the machine:
//!
//! * no `git push`, `gh`, remote-changing git commands or package publishing,
//! * no credential readers and no reads or writes of secret files,
//! * no outbound network from agent commands (plus the engine's offline env),
//! * no paths outside the agent's workspace,
//! * per-service burst limits for anything the user does allow,
//! * secret-looking environment variables are stripped from agent commands.
//!
//! Each rule can only be relaxed per swarm, explicitly. Every block is logged.

use parking_lot::Mutex;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GuardPolicy {
    pub allow_network: bool,
    pub allow_git_push: bool,
    pub allow_secrets: bool,
    /// Max allowed actions per service per minute (when allowed at all).
    pub burst_per_minute: u32,
}

impl Default for GuardPolicy {
    fn default() -> Self {
        GuardPolicy { allow_network: false, allow_git_push: false, allow_secrets: false, burst_per_minute: 6 }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct GuardEvent {
    pub ts_ms: u64,
    pub agent: String,
    pub rule: String,
    pub action: String,
    pub detail: String,
    pub blocked: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Verdict {
    Allow,
    Block { rule: &'static str, reason: String },
}

struct Rule {
    id: &'static str,
    re: Regex,
    why: &'static str,
    kind: RuleKind,
}

#[derive(Clone, Copy, PartialEq)]
enum RuleKind {
    Push,
    Secret,
    Network,
    Destructive,
}

fn rules() -> &'static Vec<Rule> {
    static R: OnceLock<Vec<Rule>> = OnceLock::new();
    R.get_or_init(|| {
        let r = |id, pat: &str, why, kind| Rule { id, re: Regex::new(&format!("(?i){pat}")).expect("guard regex"), why, kind };
        vec![
            r("git-push", r"\bgit\b[^|;&]*\bpush\b", "git push publishes to a remote", RuleKind::Push),
            r("git-remote", r"\bgit\b[^|;&]*\bremote\s+(add|set-url|rename)\b", "changing git remotes", RuleKind::Push),
            r("gh-cli", r"(^|[\s;&|(])(gh|hub)(\.exe)?\s", "the GitHub CLI talks to your account", RuleKind::Push),
            r("publish", r"\b(cargo|npm|pnpm|yarn|twine|gem|dotnet\s+nuget)\s+(publish|push|upload)\b", "publishing a package", RuleKind::Push),
            r("git-credential", r"\bgit\b[^|;&]*\bcredential", "reading git credentials", RuleKind::Secret),
            r("cred-store", r"\b(cmdkey|vaultcmd|Get-StoredCredential|security\s+find-(generic|internet)-password|secret-tool|keyring)\b", "reading the OS credential store", RuleKind::Secret),
            r(
                "secret-file-cmd",
                r"(\.env\b|\.git-credentials|\.netrc|\.npmrc|\.pypirc|id_rsa|id_ed25519|\.ssh[/\\]|\.aws[/\\]credentials|keys\.env|credentials\.env|\.pem\b|\.pfx\b)",
                "touching a secrets file",
                RuleKind::Secret,
            ),
            r("env-dump", r"(^|[\s;&|])(printenv|env|set)\s*($|[|>;&])|Get-ChildItem\s+env:|\$env:[A-Z_]*(KEY|TOKEN|SECRET)", "dumping environment secrets", RuleKind::Secret),
            r(
                "net-tool",
                r"(^|[\s;&|(])(curl|wget|Invoke-WebRequest|iwr|Invoke-RestMethod|irm|ssh|scp|sftp|ftp|telnet|nc|ncat|Start-BitsTransfer|bitsadmin)(\.exe)?(\s|$)",
                "outbound network from an agent command",
                RuleKind::Network,
            ),
            r("git-net", r"\bgit\b[^|;&]*\b(fetch|pull|clone|ls-remote|submodule\s+update)\b", "git network operation", RuleKind::Network),
            r("pkg-install", r"\b(pip|pip3)\s+install\b|\bnpm\s+(install|i|add|ci)\b|\bcargo\s+(install|add)\b", "installing packages from the network", RuleKind::Network),
            r("url", r"https?://([a-z0-9-]+\.)+[a-z]{2,}", "a remote URL in a command", RuleKind::Network),
            r(
                "rm-root",
                r"\brm\s+-[a-z]*r[a-z]*f?[a-z]*\s+(/|~|\$HOME|[a-z]:[\\/]?)(\s|$)|Remove-Item\s+.*-Recurse.*\s[a-z]:[\\/]?(\s|$)|\bformat\s+[a-z]:|\bdel\s+/[sq].*\s[a-z]:[\\/]",
                "destroying files outside the workspace",
                RuleKind::Destructive,
            ),
            r("system", r"\b(shutdown|reg\s+(add|delete)|bcdedit|diskpart|Set-ExecutionPolicy|schtasks|sc\s+(create|delete|config))\b", "changing system configuration", RuleKind::Destructive),
            r("escape", r"(^|[\s'\x22])\.\.[\\/]\.\.[\\/]", "reaching outside the workspace", RuleKind::Destructive),
        ]
    })
}

/// Services an allowed command talks to, for burst limiting.
fn service_of(cmd: &str) -> &'static str {
    let c = cmd.to_ascii_lowercase();
    if c.contains("github") || c.contains("git push") || c.starts_with("gh ") {
        "github"
    } else if c.contains("npm") || c.contains("npmjs") {
        "npm"
    } else if c.contains("cargo") || c.contains("crates.io") {
        "crates.io"
    } else if c.contains("pip") || c.contains("pypi") {
        "pypi"
    } else {
        "network"
    }
}

const SECRET_NAMES: &[&str] = &[".env", ".git-credentials", ".netrc", ".npmrc", ".pypirc", "keys.env", "credentials.env", "id_rsa", "id_ed25519", "id_ecdsa"];
const SECRET_EXT: &[&str] = &[".pem", ".key", ".pfx", ".p12", ".keystore", ".jks"];

pub fn is_secret_path(rel: &str) -> bool {
    let lower = rel.to_ascii_lowercase().replace('\\', "/");
    let name = lower.rsplit('/').next().unwrap_or(&lower);
    SECRET_NAMES.contains(&name)
        || name.starts_with(".env.") && name != ".env.example" && name != ".env.sample"
        || SECRET_EXT.iter().any(|e| name.ends_with(e))
        || lower.contains(".ssh/")
        || lower.contains(".aws/")
        || name.starts_with("credentials")
        || name.starts_with("secrets.")
}

/// Env var names that look like secrets; stripped from agent commands.
pub fn is_secret_env(name: &str) -> bool {
    let n = name.to_ascii_uppercase();
    ["KEY", "TOKEN", "SECRET", "PASSWORD", "PASSWD", "CREDENTIAL", "COOKIE", "SESSION"].iter().any(|p| n.contains(p)) && !n.starts_with("CARGO_") && n != "KEYBOARD"
}

pub struct Guard {
    pub policy: GuardPolicy,
    log: Mutex<Vec<GuardEvent>>,
    bursts: Mutex<HashMap<&'static str, VecDeque<Instant>>>,
    sink: Mutex<Option<Box<dyn Fn(&GuardEvent) + Send + Sync>>>,
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

impl Guard {
    pub fn new(policy: GuardPolicy) -> Guard {
        Guard { policy, log: Mutex::new(Vec::new()), bursts: Mutex::new(HashMap::new()), sink: Mutex::new(None) }
    }

    pub fn on_event(&self, f: impl Fn(&GuardEvent) + Send + Sync + 'static) {
        *self.sink.lock() = Some(Box::new(f));
    }

    pub fn log(&self) -> Vec<GuardEvent> {
        self.log.lock().clone()
    }

    fn record(&self, agent: &str, rule: &str, action: &str, detail: &str, blocked: bool) {
        let e = GuardEvent { ts_ms: now_ms(), agent: agent.into(), rule: rule.into(), action: action.into(), detail: detail.chars().take(300).collect(), blocked };
        if let Some(s) = self.sink.lock().as_ref() {
            s(&e);
        }
        self.log.lock().push(e);
    }

    /// Classify a shell command. Pure: no logging.
    pub fn classify_command(&self, cmd: &str) -> Verdict {
        for r in rules() {
            if !r.re.is_match(cmd) {
                continue;
            }
            let allowed = match r.kind {
                RuleKind::Push => self.policy.allow_git_push && self.policy.allow_network,
                RuleKind::Secret => self.policy.allow_secrets,
                RuleKind::Network => self.policy.allow_network,
                RuleKind::Destructive => false,
            };
            if !allowed {
                return Verdict::Block { rule: r.id, reason: r.why.to_string() };
            }
        }
        Verdict::Allow
    }

    /// Check a command an agent wants to run; logs and burst-limits.
    pub fn check_command(&self, agent: &str, cmd: &str) -> Verdict {
        let v = self.classify_command(cmd);
        if let Verdict::Block { rule, reason } = &v {
            self.record(agent, rule, "command", &format!("{reason}: {cmd}"), true);
            return v;
        }
        // Anything that touches the network when allowed is still burst limited.
        let networky = rules().iter().any(|r| (r.kind == RuleKind::Network || r.kind == RuleKind::Push) && r.re.is_match(cmd));
        if networky {
            let svc = service_of(cmd);
            let mut b = self.bursts.lock();
            let q = b.entry(svc).or_default();
            let cut = Instant::now() - Duration::from_secs(60);
            while q.front().map(|t| *t < cut).unwrap_or(false) {
                q.pop_front();
            }
            if q.len() as u32 >= self.policy.burst_per_minute {
                drop(b);
                let why = format!("burst limit: more than {} {svc} actions in a minute", self.policy.burst_per_minute);
                self.record(agent, "burst", "command", &format!("{why}: {cmd}"), true);
                return Verdict::Block { rule: "burst", reason: why };
            }
            q.push_back(Instant::now());
            drop(b);
            self.record(agent, "allowed-network", "command", cmd, false);
        }
        Verdict::Allow
    }

    /// Check a workspace-relative path an agent wants to read or write.
    pub fn check_path(&self, agent: &str, rel: &str, action: &str) -> Verdict {
        let norm = rel.replace('\\', "/");
        let outside = norm.starts_with('/') || norm.as_bytes().get(1) == Some(&b':') || norm.split('/').any(|seg| seg == "..");
        if outside {
            self.record(agent, "outside-workspace", action, rel, true);
            return Verdict::Block { rule: "outside-workspace", reason: "path is outside the workspace".into() };
        }
        if norm == ".git" || norm.starts_with(".git/") {
            self.record(agent, "git-dir", action, rel, true);
            return Verdict::Block { rule: "git-dir", reason: "the .git directory is off limits".into() };
        }
        if !self.policy.allow_secrets && is_secret_path(&norm) {
            self.record(agent, "secret-file", action, rel, true);
            return Verdict::Block { rule: "secret-file", reason: "secret files are off limits for agents".into() };
        }
        Verdict::Allow
    }

    /// Environment variables to remove from agent commands.
    pub fn scrubbed_env(&self) -> Vec<String> {
        if self.policy.allow_secrets {
            return vec![];
        }
        std::env::vars().map(|(k, _)| k).filter(|k| is_secret_env(k)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn blocked(g: &Guard, c: &str) -> bool {
        matches!(g.classify_command(c), Verdict::Block { .. })
    }

    #[test]
    fn default_policy_blocks_the_dangerous_things() {
        let g = Guard::new(GuardPolicy::default());
        for c in [
            "git push origin main",
            "git -C x push --force",
            "gh pr create",
            "cmd /c gh repo list",
            "cargo publish",
            "npm publish",
            "git credential fill",
            "cmdkey /list",
            "type .env",
            "cat ~/.ssh/id_rsa",
            "curl https://example.com",
            "wget http://x",
            "Invoke-WebRequest https://x",
            "git fetch origin",
            "git clone https://github.com/x/y",
            "pip install requests",
            "npm install left-pad",
            "rm -rf /",
            "shutdown /s",
            "type ..\\..\\secret.txt",
            "printenv",
            "cat keys.env",
        ] {
            assert!(blocked(&g, c), "should block: {c}");
        }
        for c in ["cargo test", "cargo build --release", "git status", "git diff", "git log --oneline", "npm test", "python -m pytest", "dir src", "rg foo src", "echo environment ok"] {
            assert!(!blocked(&g, c), "should allow: {c}");
        }
    }

    #[test]
    fn relaxing_is_explicit_and_burst_limited() {
        let g = Guard::new(GuardPolicy { allow_network: true, allow_git_push: false, allow_secrets: false, burst_per_minute: 2 });
        assert!(!blocked(&g, "curl http://example.com"));
        assert!(blocked(&g, "git push"));
        assert_eq!(g.check_command("a", "git fetch origin"), Verdict::Allow);
        assert_eq!(g.check_command("a", "git fetch origin"), Verdict::Allow);
        assert!(matches!(g.check_command("a", "git pull"), Verdict::Block { rule: "burst", .. }));
        assert!(g.log().iter().any(|e| e.rule == "burst" && e.blocked));
    }

    #[test]
    fn paths() {
        let g = Guard::new(GuardPolicy::default());
        assert!(matches!(g.check_path("a", "../x", "read"), Verdict::Block { .. }));
        assert!(matches!(g.check_path("a", "C:/Windows/x", "read"), Verdict::Block { .. }));
        assert!(matches!(g.check_path("a", ".env", "read"), Verdict::Block { .. }));
        assert!(matches!(g.check_path("a", "config/.env.production", "write"), Verdict::Block { .. }));
        assert!(matches!(g.check_path("a", ".git/config", "write"), Verdict::Block { .. }));
        assert_eq!(g.check_path("a", ".env.example", "read"), Verdict::Allow);
        assert_eq!(g.check_path("a", "src/keys.rs", "read"), Verdict::Allow);
        assert!(is_secret_env("ANTHROPIC_API_KEY"));
        assert!(is_secret_env("GITHUB_TOKEN"));
        assert!(!is_secret_env("PATH"));
        assert_eq!(g.log().len(), 5);
    }
}
