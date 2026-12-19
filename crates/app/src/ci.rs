//! `throng ci`: throng inside GitHub Actions.
//!
//! Reads the GitHub event (GITHUB_EVENT_PATH, GITHUB_EVENT_NAME), turns it into
//! a goal, reads `.github/throng.toml`, picks the model provider from the
//! secrets in the environment and runs a swarm on the checked-out repository.
//! When the engine verified the result it pushes branch `throng/<n>-<slug>`,
//! opens or updates a pull request through the GitHub REST API and comments on
//! the issue with the check line, tokens and cost.
//!
//! Triggers: an issue comment that starts with `/throng` (from a user with
//! write access), an issue labeled `throng`, a failed `workflow_run` on a pull
//! request branch (`autofix = true`), a new pull request (`review = true`),
//! and `workflow_dispatch` / `repository_dispatch` with a goal.
//!
//! Exit codes: 0 verified (or nothing to do), 3 no verified change, 1 error.
//! stdout carries one JSON summary with a `verdict` field (schema
//! `throng.verdict/1`, see `throng_harness::session::verdict`); progress goes
//! to stderr.

use crate::core::Core;
use anyhow::{anyhow, bail, Context, Result};
use base64::Engine as _;
use clap::Args;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use throng_harness::events::{AgentState, SwarmEvent};
use throng_harness::session::cost::{billed_to, plan_note};
use throng_harness::session::verdict::{self, Verdict};
use throng_harness::SwarmResult;

pub const EXIT_VERIFIED: i32 = 0;
pub const EXIT_NOT_VERIFIED: i32 = 3;
/// Errors leave `run` as `Err`; main turns them into this code.
#[allow(dead_code)]
pub const EXIT_ERROR: i32 = 1;

pub const DEFAULT_CLOUD: &str = "https://throng.tensorust.com";

/// One line that tells a user how to give throng a model.
pub const SETUP_HELP: &str = "throng needs a model provider. Add one repository secret and pass it to the throng step: CLAUDE_CODE_OAUTH_TOKEN (run `claude setup-token`; uses your Claude plan), ANTHROPIC_API_KEY, OPENAI_API_KEY, GEMINI_API_KEY, OPENROUTER_API_KEY or DEEPSEEK_API_KEY.";

/// Secrets the swarm's agents must never see. Read once, then removed from
/// the process environment before any agent starts.
const SCRUB: &[&str] = &["GITHUB_TOKEN", "GH_TOKEN", "THRONG_GITHUB_TOKEN", "THRONG_RUN_KEY", "ACTIONS_RUNTIME_TOKEN", "ACTIONS_ID_TOKEN_REQUEST_TOKEN", "ACTIONS_ID_TOKEN_REQUEST_URL"];

#[derive(Args, Debug, Default, Clone)]
pub struct CiArgs {
    /// The event payload (default: GITHUB_EVENT_PATH).
    #[arg(long)]
    pub event_path: Option<PathBuf>,
    /// The event name (default: GITHUB_EVENT_NAME).
    #[arg(long)]
    pub event_name: Option<String>,
    /// owner/name (default: GITHUB_REPOSITORY).
    #[arg(long)]
    pub repository: Option<String>,
    /// The checked-out repository (default: GITHUB_WORKSPACE, else the current folder).
    #[arg(long)]
    pub workspace: Option<PathBuf>,
    /// Config file, relative to the workspace.
    #[arg(long, default_value = ".github/throng.toml")]
    pub config: PathBuf,
    /// Use this goal instead of the one in the event.
    #[arg(long)]
    pub goal: Option<String>,
    /// Print what would happen and exit: no swarm, no push, no API calls.
    #[arg(long)]
    pub dry_run: bool,
    /// Do not send the run summary to throng cloud, even with a run key.
    /// (Without THRONG_RUN_KEY nothing is ever sent.)
    #[arg(long)]
    pub no_report: bool,
    /// Run the independent proof gate on the verified change: an examiner model
    /// call writes acceptance tests from the goal, and the tests that fail on
    /// the checked-out code by an assertion must pass on the change. Off by
    /// default: it adds model calls billed to the run's provider. Also
    /// `proof = true` in .github/throng.toml.
    #[arg(long)]
    pub proof: bool,
    /// GitHub REST API base (default: GITHUB_API_URL, else https://api.github.com).
    #[arg(long, hide = true)]
    pub api_url: Option<String>,
    /// Git remote to push to (default: <server>/<repository>.git).
    #[arg(long, hide = true)]
    pub push_url: Option<String>,
    /// throng cloud base URL (default: THRONG_CLOUD_URL, else https://throng.tensorust.com).
    #[arg(long, hide = true)]
    pub cloud_url: Option<String>,
}

/// `.github/throng.toml`. Every field is optional.
#[derive(Deserialize, Serialize, Debug, Clone, PartialEq)]
#[serde(default)]
pub struct CiConfig {
    /// auto | claude-code | anthropic | openai | gemini | openrouter | deepseek | any throng provider.
    pub provider: String,
    /// Empty: the provider's default.
    pub model: Option<String>,
    pub agents: usize,
    /// fanout | improve | target | map | pipeline | continuous
    pub pattern: String,
    /// Hard cap on model spend for one run.
    pub budget_usd: Option<f64>,
    /// Stop after this many minutes.
    pub minutes: Option<f64>,
    pub max_steps: Option<usize>,
    /// Fix failing CI on pull request branches (workflow_run events).
    pub autofix: bool,
    /// Review new pull requests and post verified fixes.
    pub review: bool,
    /// Issue label that starts a run.
    pub label: String,
    /// Comment prefixes that start a run.
    pub triggers: Vec<String>,
    /// Paths agents may change (empty: anything).
    pub writable: Vec<String>,
    /// Test tampering policy: "add-only" (default), "allow" or "locked".
    pub test_edits: Option<String>,
    /// Verification gate profiles (default ["test", "secrets"]).
    pub gate: Option<Vec<String>>,
    /// Send the run summary (repo, goal, status, tokens, cost) to throng cloud
    /// for run history. Only with a run key (THRONG_RUN_KEY, the Action's
    /// `run-key` input): without one nothing is sent. `false` keeps a
    /// configured key from reporting.
    pub report: bool,
    /// Run the independent proof gate on the verified change (`--proof`). Off by default.
    pub proof: bool,
}

impl Default for CiConfig {
    fn default() -> Self {
        CiConfig {
            provider: "auto".into(),
            model: None,
            agents: 3,
            pattern: "fanout".into(),
            budget_usd: Some(5.0),
            minutes: Some(45.0),
            max_steps: None,
            autofix: false,
            review: false,
            label: "throng".into(),
            // "@throng" alone is another GitHub user, so it is not a trigger.
            triggers: vec!["/throng".into(), "@throng-agent".into()],
            writable: vec![],
            test_edits: None,
            gate: None,
            report: true,
            proof: false,
        }
    }
}

impl CiConfig {
    pub fn parse(text: &str) -> Result<CiConfig> {
        let mut c: CiConfig = toml::from_str(text).context("bad .github/throng.toml")?;
        c.model = c.model.filter(|m| !m.trim().is_empty());
        c.provider = c.provider.trim().to_ascii_lowercase();
        if c.provider.is_empty() {
            c.provider = "auto".into();
        }
        c.agents = c.agents.clamp(1, 64);
        c.test_edits = c.test_edits.take().map(|t| t.trim().to_string()).filter(|t| !t.is_empty());
        if let Some(t) = &c.test_edits {
            throng_engine::tamper::Policy::parse(t).ok_or_else(|| anyhow!("bad .github/throng.toml: test_edits must be \"add-only\", \"allow\" or \"locked\" (got \"{t}\")"))?;
        }
        Ok(c)
    }

    pub fn load(path: &Path) -> Result<CiConfig> {
        match std::fs::read_to_string(path) {
            Ok(t) => CiConfig::parse(&t),
            // A missing file, or a path that names a folder (an empty config
            // path joined to the workspace), means no config. Windows and Unix
            // report reading a folder differently, so check it directly.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound || path.is_dir() => Ok(CiConfig::default()),
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// Work on an issue or request; open or update a pull request.
    Fix,
    /// Make failing checks pass; push to the pull request's branch.
    Autofix,
    /// Review a pull request; post the verified fix as a review.
    Review,
}

/// What one event asks for.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Task {
    pub mode: Mode,
    pub goal: String,
    pub title: String,
    /// Issue or pull request the run belongs to.
    pub number: Option<u64>,
    /// `number` is a pull request.
    pub pull: bool,
    /// The comment that asked (gets a reaction).
    pub comment_id: Option<u64>,
    /// Who asked.
    pub actor: Option<String>,
    /// Check that `actor` has write access before running.
    pub check_actor: bool,
    /// The event's author_association, used if the permission API is unavailable.
    pub association: Option<String>,
    /// Branch to work on and push to (autofix).
    pub head_branch: Option<String>,
    /// The failed run (autofix), for its job logs.
    pub workflow_run_id: Option<u64>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Plan {
    Skip(String),
    Run(Task),
}

fn s(v: &Value) -> String {
    v.as_str().unwrap_or("").to_string()
}

fn clip(t: &str, n: usize) -> String {
    if t.chars().count() <= n {
        return t.to_string();
    }
    let mut out: String = t.chars().take(n).collect();
    out.push_str(" [...]");
    out
}

/// The text after a trigger word at the start of `body`, if it starts with one.
pub fn after_trigger(body: &str, triggers: &[String]) -> Option<String> {
    let t = body.trim_start();
    let lower = t.to_ascii_lowercase();
    // Longest first, so "@throng-agent" is not read as "@throng" + "-agent".
    let mut trig: Vec<&String> = triggers.iter().collect();
    trig.sort_by_key(|x| std::cmp::Reverse(x.len()));
    for tr in trig {
        let tl = tr.to_ascii_lowercase();
        if lower.starts_with(&tl) {
            let rest = &t[tl.len()..];
            if rest.is_empty() || rest.starts_with(|c: char| c.is_whitespace() || c == ':' || c == ',') {
                return Some(rest.trim_start_matches([':', ',']).trim().to_string());
            }
        }
    }
    None
}

fn autofix_goal(workflow: &str, branch: &str) -> String {
    format!("Make the failing checks pass. Workflow \"{workflow}\" failed on branch {branch}. Fix the code, not the checks: do not delete, skip or weaken tests.")
}

fn review_goal(n: u64, title: &str, body: &str) -> String {
    format!(
        "Review pull request #{n}: {title}\n\n{}\n\nFind real bugs in this change and fix them, adding tests where they are missing. Keep every existing test passing. Change nothing that is not wrong.",
        clip(body.trim(), 4000)
    )
}

fn issue_goal(title: &str, body: &str) -> String {
    let body = body.trim();
    if body.is_empty() {
        title.trim().to_string()
    } else {
        format!("{}\n\n{}", title.trim(), clip(body, 6000))
    }
}

/// Turn an event into a task, or say why there is nothing to do.
pub fn derive(name: &str, ev: &Value, cfg: &CiConfig) -> Plan {
    let action = s(&ev["action"]);
    match name {
        "issue_comment" => {
            if action != "created" {
                return Plan::Skip(format!("issue_comment {action}: only new comments start a run"));
            }
            let c = &ev["comment"];
            if s(&c["user"]["type"]) == "Bot" {
                return Plan::Skip("comment from a bot".into());
            }
            let Some(rest) = after_trigger(c["body"].as_str().unwrap_or(""), &cfg.triggers) else {
                return Plan::Skip(format!("comment does not start with {}", cfg.triggers.first().map(String::as_str).unwrap_or("/throng")));
            };
            let issue = &ev["issue"];
            let title = s(&issue["title"]);
            let number = issue["number"].as_u64();
            let pull = !issue["pull_request"].is_null();
            let kind = if pull { "pull request" } else { "issue" };
            let goal = if rest.is_empty() { issue_goal(&title, &s(&issue["body"])) } else { format!("{rest}\n\nContext, {kind} #{}: {}", number.unwrap_or(0), issue_goal(&title, &s(&issue["body"]))) };
            Plan::Run(Task {
                mode: Mode::Fix,
                goal,
                title,
                number,
                pull,
                comment_id: c["id"].as_u64(),
                actor: c["user"]["login"].as_str().map(String::from),
                check_actor: true,
                association: c["author_association"].as_str().map(String::from),
                head_branch: None,
                workflow_run_id: None,
            })
        }
        "issues" => {
            let issue = &ev["issue"];
            let has_label = |n: &str| n.eq_ignore_ascii_case(&cfg.label);
            let hit = match action.as_str() {
                "labeled" => has_label(&s(&ev["label"]["name"])),
                "opened" => issue["labels"].as_array().is_some_and(|l| l.iter().any(|x| has_label(&s(&x["name"])))),
                _ => false,
            };
            if !hit {
                return Plan::Skip(format!("issues {action}: no '{}' label", cfg.label));
            }
            let title = s(&issue["title"]);
            Plan::Run(Task {
                mode: Mode::Fix,
                goal: issue_goal(&title, &s(&issue["body"])),
                title,
                number: issue["number"].as_u64(),
                pull: false,
                comment_id: None,
                actor: ev["sender"]["login"].as_str().map(String::from),
                check_actor: false,
                association: None,
                head_branch: None,
                workflow_run_id: None,
            })
        }
        "workflow_run" => {
            let r = &ev["workflow_run"];
            if action != "completed" || s(&r["conclusion"]) != "failure" {
                return Plan::Skip("workflow_run did not fail".into());
            }
            if !cfg.autofix {
                return Plan::Skip("autofix is off (set autofix = true in .github/throng.toml)".into());
            }
            let Some(pr) = r["pull_requests"].as_array().and_then(|a| a.first()) else {
                return Plan::Skip("the failed run is not on a pull request branch".into());
            };
            let head_repo = s(&r["head_repository"]["full_name"]);
            let repo = s(&ev["repository"]["full_name"]);
            if !head_repo.is_empty() && !repo.is_empty() && head_repo != repo {
                return Plan::Skip("the pull request comes from a fork; its branch cannot be pushed".into());
            }
            if s(&r["head_commit"]["message"]).starts_with("throng: Make the failing checks pass") {
                return Plan::Skip("the failing commit is throng's own fix; not starting a loop".into());
            }
            let branch = s(&r["head_branch"]);
            let wf = s(&r["name"]);
            Plan::Run(Task {
                mode: Mode::Autofix,
                goal: autofix_goal(&wf, &branch),
                title: format!("fix {wf}"),
                number: pr["number"].as_u64(),
                pull: true,
                comment_id: None,
                actor: ev["sender"]["login"].as_str().map(String::from),
                check_actor: false,
                association: None,
                head_branch: Some(branch),
                workflow_run_id: r["id"].as_u64(),
            })
        }
        "pull_request" | "pull_request_target" => {
            if !matches!(action.as_str(), "opened" | "reopened" | "ready_for_review") {
                return Plan::Skip(format!("pull_request {action}: reviews run on opened, reopened and ready_for_review"));
            }
            if !cfg.review {
                return Plan::Skip("review is off (set review = true in .github/throng.toml)".into());
            }
            let pr = &ev["pull_request"];
            if pr["draft"].as_bool() == Some(true) {
                return Plan::Skip("draft pull request".into());
            }
            let title = s(&pr["title"]);
            let n = pr["number"].as_u64();
            Plan::Run(Task {
                mode: Mode::Review,
                goal: review_goal(n.unwrap_or(0), &title, &s(&pr["body"])),
                title,
                number: n,
                pull: true,
                comment_id: None,
                actor: pr["user"]["login"].as_str().map(String::from),
                check_actor: false,
                association: None,
                head_branch: None,
                workflow_run_id: None,
            })
        }
        "workflow_dispatch" | "repository_dispatch" => {
            let inputs = if name == "workflow_dispatch" { &ev["inputs"] } else { &ev["client_payload"] };
            let num = |v: &Value| v.as_u64().or_else(|| v.as_str().and_then(|x| x.trim().parse().ok()));
            let goal = s(&inputs["goal"]).trim().to_string();
            let number = num(&inputs["issue"]);
            if goal.is_empty() && number.is_none() {
                return Plan::Skip("dispatch without a goal or an issue".into());
            }
            // The throng GitHub App dispatches every trigger this way:
            // mode fix (default), autofix (with branch and run_id) or review.
            let branch = s(&inputs["branch"]).trim().to_string();
            let mode = match s(&inputs["mode"]).trim() {
                "autofix" if !branch.is_empty() && number.is_some() => Mode::Autofix,
                "autofix" => return Plan::Skip("autofix dispatch needs a pull request number and a branch".into()),
                "review" if number.is_some() => Mode::Review,
                "review" => return Plan::Skip("review dispatch needs a pull request number".into()),
                _ => Mode::Fix,
            };
            let pull = mode != Mode::Fix || inputs["pull"].as_bool().unwrap_or(false) || s(&inputs["pull"]) == "true";
            let goal = match mode {
                Mode::Autofix if goal.is_empty() => autofix_goal("CI", &branch),
                _ => goal,
            };
            Plan::Run(Task {
                mode,
                title: if mode == Mode::Autofix { "fix CI".to_string() } else { goal.lines().next().unwrap_or("").to_string() },
                goal,
                number,
                pull,
                comment_id: num(&inputs["comment_id"]),
                actor: inputs["actor"].as_str().map(String::from).or_else(|| ev["sender"]["login"].as_str().map(String::from)),
                check_actor: false,
                association: None,
                head_branch: (mode == Mode::Autofix).then_some(branch),
                workflow_run_id: num(&inputs["run_id"]),
            })
        }
        other => Plan::Skip(format!("event '{other}' does not start throng")),
    }
}

/// `throng/<n>-<slug>`, or `throng/run-<run id>-<slug>` with no issue.
pub fn branch_name(task: &Task, run_id: Option<&str>) -> String {
    let slug = slug(if task.title.trim().is_empty() { &task.goal } else { &task.title });
    match task.number {
        Some(n) => format!("throng/{n}-{slug}"),
        None => format!("throng/run-{}-{slug}", run_id.unwrap_or("local")),
    }
}

pub fn slug(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
        if out.len() >= 48 {
            break;
        }
    }
    let mut out = out.trim_end_matches('-').to_string();
    if out.len() > 40 {
        let cut = out[..40].rfind('-').filter(|i| *i >= 12).unwrap_or(40);
        out.truncate(cut);
    }
    if out.is_empty() {
        "change".into()
    } else {
        out
    }
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ProviderPick {
    pub kind: String,
    pub model: String,
    /// The secret it came from, or "config".
    pub source: String,
}

/// A provider's default model: the one default table (`core::default_model`).
fn default_model_for(kind: &str) -> String {
    crate::core::default_model(kind).to_string()
}

/// The provider from the config, or (auto) from the first secret present:
/// CLAUDE_CODE_OAUTH_TOKEN, ANTHROPIC_API_KEY, OPENAI_API_KEY, GEMINI_API_KEY
/// (or GOOGLE_API_KEY), OPENROUTER_API_KEY, DEEPSEEK_API_KEY.
pub fn pick_provider(cfg: &CiConfig, env: &dyn Fn(&str) -> Option<String>) -> Result<ProviderPick> {
    let set = |k: &str| env(k).map(|v| !v.trim().is_empty()).unwrap_or(false);
    let (kind, source) = if cfg.provider != "auto" {
        (cfg.provider.clone(), "config".to_string())
    } else {
        let order: &[(&str, &[&str])] = &[
            ("claude-code", &["CLAUDE_CODE_OAUTH_TOKEN"]),
            ("anthropic", &["ANTHROPIC_API_KEY"]),
            ("openai", &["OPENAI_API_KEY"]),
            ("gemini", &["GEMINI_API_KEY", "GOOGLE_API_KEY"]),
            ("openrouter", &["OPENROUTER_API_KEY"]),
            ("deepseek", &["DEEPSEEK_API_KEY"]),
        ];
        let hit = order.iter().find_map(|(k, vars)| vars.iter().find(|v| set(v)).map(|v| (k.to_string(), v.to_string())));
        hit.ok_or_else(|| anyhow!(SETUP_HELP))?
    };
    let model = cfg.model.clone().unwrap_or_else(|| default_model_for(&kind));
    Ok(ProviderPick { kind, model, source })
}

/// Everything `throng ci` reads from its arguments and the environment.
pub struct Ctx {
    pub event_name: String,
    pub event: Value,
    pub repo: String,
    pub workspace: PathBuf,
    pub cfg: CiConfig,
    pub token: Option<String>,
    pub api: String,
    pub server: String,
    pub push_url: Option<String>,
    pub cloud: String,
    pub run_key: Option<String>,
    pub run_id: Option<String>,
    pub report: bool,
    /// Run the proof gate on the verified change (`--proof` or `proof = true`).
    pub proof: bool,
}

impl Ctx {
    pub fn from(args: &CiArgs, env: &dyn Fn(&str) -> Option<String>) -> Result<Ctx> {
        let event_name = args.event_name.clone().or_else(|| env("GITHUB_EVENT_NAME")).unwrap_or_default();
        let event = match args.event_path.clone().or_else(|| env("GITHUB_EVENT_PATH").map(PathBuf::from)) {
            Some(p) => serde_json::from_str(&std::fs::read_to_string(&p).with_context(|| format!("reading event {}", p.display()))?).context("event payload is not JSON")?,
            None => Value::Null,
        };
        let workspace = args.workspace.clone().or_else(|| env("GITHUB_WORKSPACE").map(PathBuf::from)).unwrap_or_else(|| PathBuf::from("."));
        let repo = args.repository.clone().or_else(|| env("GITHUB_REPOSITORY")).or_else(|| event["repository"]["full_name"].as_str().map(String::from)).unwrap_or_default();
        let config = if args.config.as_os_str().is_empty() { PathBuf::from(".github/throng.toml") } else { args.config.clone() };
        let cfg_path = if config.is_absolute() { config } else { workspace.join(&config) };
        let cfg = CiConfig::load(&cfg_path)?;
        // Run history is opt-in: only an account's run key turns it on, and
        // only that key authenticates it. The GitHub token never leaves for
        // anything but the GitHub API and the git server.
        let run_key = env("THRONG_RUN_KEY").map(|k| k.trim().to_string()).filter(|k| !k.is_empty());
        let report = run_key.is_some() && cfg.report && !args.no_report && env("THRONG_NO_REPORT").is_none();
        let proof = args.proof || cfg.proof;
        Ok(Ctx {
            event_name,
            event,
            repo,
            workspace,
            token: env("GITHUB_TOKEN").or_else(|| env("GH_TOKEN")).or_else(|| env("THRONG_GITHUB_TOKEN")),
            api: args.api_url.clone().or_else(|| env("GITHUB_API_URL")).unwrap_or_else(|| "https://api.github.com".into()).trim_end_matches('/').to_string(),
            server: env("GITHUB_SERVER_URL").unwrap_or_else(|| "https://github.com".into()).trim_end_matches('/').to_string(),
            push_url: args.push_url.clone(),
            cloud: args.cloud_url.clone().or_else(|| env("THRONG_CLOUD_URL")).unwrap_or_else(|| DEFAULT_CLOUD.into()).trim_end_matches('/').to_string(),
            run_key,
            run_id: env("GITHUB_RUN_ID"),
            cfg,
            report,
            proof,
        })
    }

    pub fn plan(&self, goal_override: Option<&str>) -> Plan {
        let plan = derive(&self.event_name, &self.event, &self.cfg);
        match (goal_override.map(str::trim).filter(|g| !g.is_empty()), plan) {
            (Some(g), Plan::Run(mut t)) => {
                t.goal = g.to_string();
                Plan::Run(t)
            }
            (Some(g), Plan::Skip(_)) => Plan::Run(Task {
                mode: Mode::Fix,
                goal: g.to_string(),
                title: g.lines().next().unwrap_or("").to_string(),
                number: None,
                pull: false,
                comment_id: None,
                actor: None,
                check_actor: false,
                association: None,
                head_branch: None,
                workflow_run_id: None,
            }),
            (None, p) => p,
        }
    }

    fn run_url(&self) -> Option<String> {
        self.run_id.as_ref().map(|id| format!("{}/{}/actions/runs/{id}", self.server, self.repo))
    }

    fn remote(&self) -> String {
        self.push_url.clone().unwrap_or_else(|| format!("{}/{}.git", self.server, self.repo))
    }
}

/// A small GitHub REST client.
pub struct Gh {
    http: reqwest::Client,
    api: String,
    token: String,
    pub repo: String,
}

impl Gh {
    pub fn new(api: &str, token: &str, repo: &str) -> Gh {
        let http = reqwest::Client::builder().connect_timeout(Duration::from_secs(10)).timeout(Duration::from_secs(60)).build().expect("http client");
        Gh { http, api: api.trim_end_matches('/').to_string(), token: token.to_string(), repo: repo.to_string() }
    }

    async fn send(&self, method: reqwest::Method, path: &str, body: Option<&Value>) -> Result<Value> {
        // The token goes to the GitHub API base only, never to another host.
        if path.starts_with("http") && !path.starts_with(&format!("{}/", self.api)) {
            bail!("refusing to send the GitHub token outside {}: {path}", self.api);
        }
        let url = if path.starts_with("http") { path.to_string() } else { format!("{}{path}", self.api) };
        let mut req = self
            .http
            .request(method.clone(), &url)
            .bearer_auth(&self.token)
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28")
            .header("User-Agent", concat!("throng-ci/", env!("CARGO_PKG_VERSION")));
        if let Some(b) = body {
            req = req.json(b);
        }
        let resp = req.send().await.with_context(|| format!("{method} {path}"))?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            bail!("GitHub {method} {path}: {status}: {}", clip(&text, 300));
        }
        Ok(if text.trim().is_empty() { Value::Null } else { serde_json::from_str(&text).unwrap_or(Value::String(text)) })
    }

    async fn text(&self, path: &str) -> Result<String> {
        let resp = self.http.get(format!("{}{path}", self.api)).bearer_auth(&self.token).header("Accept", "application/vnd.github+json").header("User-Agent", "throng-ci").send().await?;
        if !resp.status().is_success() {
            bail!("GitHub GET {path}: {}", resp.status());
        }
        Ok(resp.text().await?)
    }

    pub async fn get(&self, path: &str) -> Result<Value> {
        self.send(reqwest::Method::GET, path, None).await
    }
    pub async fn post(&self, path: &str, body: &Value) -> Result<Value> {
        self.send(reqwest::Method::POST, path, Some(body)).await
    }
    pub async fn patch(&self, path: &str, body: &Value) -> Result<Value> {
        self.send(reqwest::Method::PATCH, path, Some(body)).await
    }

    pub async fn default_branch(&self) -> Result<String> {
        let v = self.get(&format!("/repos/{}", self.repo)).await?;
        v["default_branch"].as_str().map(String::from).ok_or_else(|| anyhow!("repository has no default branch"))
    }

    /// Does `user` have write access? Falls back to the event's
    /// author_association when the permission API is not available.
    pub async fn can_write(&self, user: &str, association: Option<&str>) -> bool {
        match self.get(&format!("/repos/{}/collaborators/{user}/permission", self.repo)).await {
            Ok(v) => matches!(v["permission"].as_str(), Some("admin" | "maintain" | "write")),
            Err(_) => matches!(association, Some("OWNER" | "MEMBER" | "COLLABORATOR")),
        }
    }

    pub async fn react(&self, comment_id: u64, content: &str) -> Result<()> {
        self.post(&format!("/repos/{}/issues/comments/{comment_id}/reactions", self.repo), &json!({ "content": content })).await.map(|_| ())
    }

    pub async fn comment(&self, number: u64, body: &str) -> Result<Value> {
        self.post(&format!("/repos/{}/issues/{number}/comments", self.repo), &json!({ "body": body })).await
    }

    /// The open pull request from `branch`, if there is one.
    pub async fn find_pr(&self, branch: &str) -> Result<Option<Value>> {
        let owner = self.repo.split('/').next().unwrap_or("");
        let v = self.get(&format!("/repos/{}/pulls?state=open&head={owner}:{branch}", self.repo)).await?;
        Ok(v.as_array().and_then(|a| a.first().cloned()))
    }

    /// Open a pull request, or update the body of the one already open from `head`.
    /// Returns (pull request, created).
    pub async fn open_or_update_pr(&self, head: &str, base: &str, title: &str, body: &str) -> Result<(Value, bool)> {
        if let Some(pr) = self.find_pr(head).await? {
            let n = pr["number"].as_u64().ok_or_else(|| anyhow!("pull request without a number"))?;
            let v = self.patch(&format!("/repos/{}/pulls/{n}", self.repo), &json!({ "body": body })).await?;
            return Ok((if v.is_object() { v } else { pr }, false));
        }
        let v = self.post(&format!("/repos/{}/pulls", self.repo), &json!({ "title": title, "head": head, "base": base, "body": body })).await?;
        Ok((v, true))
    }

    pub async fn review(&self, number: u64, body: &str) -> Result<Value> {
        self.post(&format!("/repos/{}/pulls/{number}/reviews", self.repo), &json!({ "event": "COMMENT", "body": body })).await
    }

    /// Names and log tails of the failed jobs of a workflow run.
    pub async fn failed_jobs(&self, run_id: u64, max_chars: usize) -> Result<String> {
        let v = self.get(&format!("/repos/{}/actions/runs/{run_id}/jobs?filter=latest&per_page=50", self.repo)).await?;
        let mut out = String::new();
        for j in v["jobs"].as_array().into_iter().flatten().filter(|j| j["conclusion"] == "failure") {
            let steps: Vec<String> = j["steps"].as_array().into_iter().flatten().filter(|st| st["conclusion"] == "failure").map(|st| s(&st["name"])).collect();
            out.push_str(&format!("\nFailed job \"{}\" (steps: {})\n", s(&j["name"]), steps.join(", ")));
            if let Some(id) = j["id"].as_u64() {
                if let Ok(log) = self.text(&format!("/repos/{}/actions/jobs/{id}/logs", self.repo)).await {
                    out.push_str(&log_tail(&log, 80));
                }
            }
            if out.len() > max_chars {
                break;
            }
        }
        Ok(clip(&out, max_chars))
    }
}

/// The last `n` lines of an Actions log, without the timestamp column.
pub fn log_tail(log: &str, n: usize) -> String {
    let lines: Vec<&str> = log.lines().collect();
    let start = lines.len().saturating_sub(n);
    lines[start..]
        .iter()
        .map(|l| {
            // "2026-12-10T12:00:00.1234567Z text"
            match l.split_once(' ') {
                Some((ts, rest)) if ts.len() >= 20 && ts.ends_with('Z') && ts.as_bytes()[4] == b'-' => rest,
                _ => l,
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// git in the workspace, authenticated for pushes and fetches over HTTPS.
pub struct Git {
    pub dir: PathBuf,
    pub remote: String,
    /// `AUTHORIZATION: basic ...` for the server, when pushing over HTTPS.
    header: Option<(String, String)>,
}

impl Git {
    pub fn new(dir: &Path, remote: &str, server: &str, token: Option<&str>) -> Git {
        let header = match token {
            Some(t) if remote.starts_with("http") => {
                let basic = base64::engine::general_purpose::STANDARD.encode(format!("x-access-token:{t}"));
                Some((format!("http.{}/.extraheader", server.trim_end_matches('/')), format!("AUTHORIZATION: basic {basic}")))
            }
            _ => None,
        };
        Git { dir: dir.to_path_buf(), remote: remote.to_string(), header }
    }

    pub fn run(&self, args: &[&str]) -> Result<String> {
        let mut cmd = std::process::Command::new("git");
        cmd.current_dir(&self.dir).args(args).env("GIT_TERMINAL_PROMPT", "0");
        if let Some((key, value)) = &self.header {
            // The token travels in the environment, never in argv or the URL.
            // The empty value first resets any header actions/checkout stored.
            cmd.env("GIT_CONFIG_COUNT", "2").env("GIT_CONFIG_KEY_0", key).env("GIT_CONFIG_VALUE_0", "").env("GIT_CONFIG_KEY_1", key).env("GIT_CONFIG_VALUE_1", value);
        }
        let out = cmd.output().context("running git")?;
        if !out.status.success() {
            bail!("git {}: {}", args.first().unwrap_or(&""), String::from_utf8_lossy(&out.stderr).trim());
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    }

    /// Check out `branch` from the remote as a local branch of the same name.
    pub fn checkout_remote(&self, refspec: &str, local: &str) -> Result<()> {
        self.run(&["fetch", "--no-tags", "--depth=50", &self.remote, refspec])?;
        self.run(&["checkout", "-q", "-B", local, "FETCH_HEAD"])?;
        Ok(())
    }

    pub fn push(&self, local: &str, remote_branch: &str, force: bool) -> Result<()> {
        let spec = format!("{}refs/heads/{local}:refs/heads/{remote_branch}", if force { "+" } else { "" });
        self.run(&["push", "-q", &self.remote, &spec])?;
        Ok(())
    }

    pub fn sha(&self, rev: &str) -> Result<String> {
        self.run(&["rev-parse", rev])
    }
}

/// The last line of every receipt: where the change was verified.
pub const BADGE_LINE: &str =
    "Verified by [throng](https://github.com/Mattbusel/throng): parallel coding agents that hand back a change only after your build and tests pass. Put the badge in your README with `throng badge`.";

/// What a swarm handed back, as `throng ci` needs it.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Outcome {
    pub status: String,
    pub verified: bool,
    /// The engine's check line for the result.
    pub check: String,
    /// Local branch holding the verified commit.
    pub local_branch: Option<String>,
    pub patch: Option<String>,
    pub agents: usize,
    pub verified_agents: usize,
    pub tokens: u64,
    pub cost_usd: f64,
    pub wall_ms: u64,
    pub summary: String,
    /// Tests the final check ran: passed and failed, summed over its units.
    pub tests_passed: u64,
    pub tests_failed: u64,
    /// Units the final check ran (or found cached).
    pub units: usize,
    /// Each gate profile with its result, e.g. "secrets ok".
    pub gates: Vec<String>,
    /// Workers that handed in a change as done, and how many of those the
    /// check rejected (false "done"s caught).
    pub done_claims: usize,
    pub false_done_caught: usize,
    /// The worker models, cheapest first, when a cost ladder ran.
    pub ladder: Vec<String>,
    /// Uncached prompt tokens and cache reads, part of `tokens`.
    pub input_tokens: u64,
    pub cache_read_tokens: u64,
    /// The engine's final check, for the verdict.
    #[serde(skip)]
    pub check_brief: Option<throng_harness::events::CheckBrief>,
    /// The proof gate's status and tests, with `--proof`.
    #[serde(skip)]
    pub proof: Option<(throng_harness::proof::Status, throng_harness::proof::ProofReport)>,
}

impl Outcome {
    pub fn from_result(r: &SwarmResult) -> Outcome {
        let patch = r.patch.as_ref().and_then(|p| std::fs::read_to_string(p).ok());
        Outcome {
            verified: r.status == "verified" && r.verified.as_ref().is_some_and(|v| v.ok),
            status: r.status.clone(),
            check: r.verified.as_ref().map(|v| v.summary.clone()).unwrap_or_default(),
            local_branch: r.branch.clone(),
            patch,
            agents: r.agents,
            verified_agents: r.verified_agents,
            tokens: r.tokens,
            cost_usd: r.cost_usd,
            wall_ms: r.wall_ms,
            summary: r.summary.clone(),
            tests_passed: r.verified.as_ref().map_or(0, |v| v.units.iter().map(|u| u.passed as u64).sum()),
            tests_failed: r.verified.as_ref().map_or(0, |v| v.units.iter().map(|u| u.failed as u64).sum()),
            units: r.verified.as_ref().map_or(0, |v| v.units.len()),
            gates: r.verified.as_ref().map_or(vec![], |v| v.gates.iter().map(|g| g.line()).collect()),
            done_claims: r.done_claims,
            false_done_caught: r.false_done_caught,
            ladder: vec![],
            input_tokens: r.input_tokens,
            cache_read_tokens: r.cache_read_tokens,
            check_brief: r.verified.clone(),
            proof: None,
        }
    }

    /// The run's verdict: verified_change when the engine verified the
    /// change, not_verified when a change failed its check, no_change when
    /// no change came back. Plan-billed runs (Claude Code on a Claude plan)
    /// report a list-price equivalent.
    pub fn verdict(&self, p: &ProviderPick) -> Verdict {
        let files = self.patch.as_deref().map(verdict::files_in_patch).unwrap_or_default();
        let cost = verdict::Cost {
            tokens_in: self.input_tokens,
            // A swarm reports one total: output and cache writes are what is left of it.
            tokens_out: self.tokens.saturating_sub(self.input_tokens + self.cache_read_tokens),
            cache_read: self.cache_read_tokens,
            cache_write: 0,
            usd_list_equivalent: self.cost_usd,
            billed_to: billed_to(&p.kind).to_string(),
        };
        let mut v = verdict::for_swarm(self.verified, self.check_brief.as_ref(), files, cost, &format!("{}/{}", p.kind, p.model), self.wall_ms);
        if self.status == throng_harness::swarm::STATUS_UNCHECKED {
            // No check to run, so no agent started: unchecked, with the reason.
            v.outcome = verdict::Outcome::UncheckedChange;
            v.exit_code = v.outcome.exit_code();
            v.note = Some(self.summary.lines().next().unwrap_or("no check").to_string());
        }
        match &self.proof {
            Some((status, report)) => v.with_proof(*status, report.clone()),
            None => v,
        }
    }

    /// "$0.84 list-price equivalent, billed to your Claude plan" or "$0.84".
    fn cost_words(&self, p: &ProviderPick) -> String {
        match plan_note(billed_to(&p.kind)) {
            Some(n) => format!("${:.2} {n}", self.cost_usd),
            None => format!("${:.2}", self.cost_usd),
        }
    }

    /// The verification receipt every pull request throng opens carries.
    pub fn receipt(&self, p: &ProviderPick, run_url: Option<&str>) -> String {
        let models = if self.ladder.is_empty() {
            format!("{} {}", p.kind, p.model)
        } else {
            format!("{} (cheapest first; the next model runs only when the check rejects a change)", self.ladder.join(", then "))
        };
        let tests = if self.tests_passed + self.tests_failed > 0 {
            format!("{} of {} passed, {} unit(s)", self.tests_passed, self.tests_passed + self.tests_failed, self.units)
        } else {
            format!("{} unit(s) passed", self.units)
        };
        let gates = if self.gates.is_empty() { "test".to_string() } else { format!("test, {}", self.gates.join(", ")) };
        let run = run_url.map(|u| format!("\n| Run log | {u} |")).unwrap_or_default();
        let (msg, color) = crate::badge::message(self.verified, self.tests_passed, self.tests_failed, self.units);
        let v = self.verdict(p);
        format!(
            "### Verification receipt\n\n{}\n\n| | |\n|---|---|\n| Verdict | `{}` (exit {}) |\n| Tests | {tests} |\n| Gate | {gates} |\n| Workers | {} started, {} verified; false \"done\" caught: {} of {} |\n| Models | {models} |\n| Cost | {}, {} tokens, {} |{run}\n\n{}",
            crate::badge::static_markdown(&msg, color),
            v.outcome.as_str(),
            v.exit_code,
            self.agents,
            self.verified_agents,
            self.false_done_caught,
            self.done_claims,
            self.cost_words(p),
            thousands(self.tokens),
            duration(self.wall_ms),
            BADGE_LINE
        )
    }

    fn stats(&self, p: &ProviderPick) -> String {
        format!(
            "Agents: {} ({} verified; false \"done\" caught: {} of {}). Tokens: {}. Cost: {} ({} {}). Time: {}.",
            self.agents,
            self.verified_agents,
            self.false_done_caught,
            self.done_claims,
            thousands(self.tokens),
            self.cost_words(p),
            p.kind,
            p.model,
            duration(self.wall_ms)
        )
    }
}

pub fn thousands(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

pub fn duration(ms: u64) -> String {
    let s = ms / 1000;
    if s >= 60 {
        format!("{}m {}s", s / 60, s % 60)
    } else {
        format!("{s}s")
    }
}

/// Where the verified change went.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Published {
    pub branch: Option<String>,
    pub pr_number: Option<u64>,
    pub pr_url: Option<String>,
    pub pr_created: bool,
    pub commit: Option<String>,
    pub comment_url: Option<String>,
    pub review_url: Option<String>,
}

/// Push the verified change and tell the issue about it.
/// `base` is the branch a new pull request targets.
/// `web` is the repository's page, e.g. https://github.com/o/r.
#[allow(clippy::too_many_arguments)]
pub async fn publish(gh: &Gh, git: &Git, task: &Task, out: &Outcome, base: &str, branch: &str, prov: &ProviderPick, run_url: Option<&str>, web: &str) -> Result<Published> {
    let mut p = Published::default();
    let run_line = run_url.map(|u| format!("\n\nRun log: {u}")).unwrap_or_default();
    let stats = out.stats(prov);
    let verified = out.verified && out.local_branch.is_some();
    match task.mode {
        Mode::Fix => {
            if verified {
                let local = out.local_branch.as_deref().unwrap();
                git.push(local, branch, true)?;
                p.commit = git.sha(local).ok();
                p.branch = Some(branch.to_string());
                let closes = match (task.number, task.pull) {
                    (Some(n), false) => format!("Closes #{n}.\n\n"),
                    (Some(n), true) => format!("Change for #{n}.\n\n"),
                    _ => String::new(),
                };
                let body = format!("{closes}{}\n\nVerified: {}\n\n{}", quote(&clip(&task.goal, 1500)), out.check, out.receipt(prov, run_url));
                let title = format!("throng: {}", clip(if task.title.is_empty() { &task.goal } else { &task.title }, 90).lines().next().unwrap_or(""));
                let (pr, created) = match gh.open_or_update_pr(branch, base, &title, &body).await {
                    Ok(x) => x,
                    Err(e) if e.to_string().contains("not permitted to create") => {
                        // The repository does not let GITHUB_TOKEN open pull requests.
                        let compare = format!("{web}/compare/{base}...{branch}?expand=1");
                        if let Some(n) = task.number {
                            let c = gh
                                .comment(n, &format!("Pushed a verified change to `{branch}`. GitHub Actions may not open pull requests in this repository, so open it here: {compare}\n\nTo let throng open them: Settings > Actions > General > Allow GitHub Actions to create and approve pull requests.\n\nVerified: {}\n\n{stats}{run_line}", out.check))
                                .await?;
                            p.comment_url = c["html_url"].as_str().map(String::from);
                        }
                        p.pr_url = Some(compare);
                        return Ok(p);
                    }
                    Err(e) => return Err(e),
                };
                p.pr_number = pr["number"].as_u64();
                p.pr_url = pr["html_url"].as_str().map(String::from);
                p.pr_created = created;
                if let Some(n) = task.number {
                    let what = if created { "Opened" } else { "Updated" };
                    let link = p.pr_number.map(|x| format!("#{x}")).unwrap_or_else(|| branch.to_string());
                    let c = gh.comment(n, &format!("{what} {link} with a verified change.\n\nVerified: {}\n\n{stats}{run_line}", out.check)).await?;
                    p.comment_url = c["html_url"].as_str().map(String::from);
                }
            } else if let Some(n) = task.number {
                let c = gh.comment(n, &not_verified_text(out, &stats, &run_line)).await?;
                p.comment_url = c["html_url"].as_str().map(String::from);
            }
        }
        Mode::Autofix => {
            let target = task.head_branch.as_deref().ok_or_else(|| anyhow!("autofix without a branch"))?;
            if verified {
                let local = out.local_branch.as_deref().unwrap();
                git.push(local, target, false)?;
                p.commit = git.sha(local).ok();
                p.branch = Some(target.to_string());
                if let Some(n) = task.number {
                    let sha = p.commit.as_deref().map(|s| &s[..s.len().min(7)]).unwrap_or("");
                    let c = gh.comment(n, &format!("Pushed {sha} to {target}: the failing checks now pass.\n\nVerified: {}\n\n{stats}{run_line}", out.check)).await?;
                    p.comment_url = c["html_url"].as_str().map(String::from);
                }
            } else if let Some(n) = task.number {
                let c = gh.comment(n, &not_verified_text(out, &stats, &run_line)).await?;
                p.comment_url = c["html_url"].as_str().map(String::from);
            }
        }
        Mode::Review => {
            if let (true, Some(n)) = (out.verified, task.number) {
                let diff = out.patch.as_deref().map(|d| clip(d, 50_000)).unwrap_or_default();
                let body = format!("throng found a change that passes your build and tests.\n\nVerified: {}\n\n```diff\n{diff}\n```\n\n{stats}{run_line}", out.check);
                let r = gh.review(n, &body).await?;
                p.review_url = r["html_url"].as_str().map(String::from);
            }
        }
    }
    Ok(p)
}

fn quote(t: &str) -> String {
    t.lines().map(|l| format!("> {l}")).collect::<Vec<_>>().join("\n")
}

fn not_verified_text(out: &Outcome, stats: &str, run_line: &str) -> String {
    if out.status == throng_harness::swarm::STATUS_UNCHECKED {
        let why = out.summary.lines().next().unwrap_or("no check");
        return format!("throng started no agents: {why}. Nothing was pushed (status: {}).\n\n{stats}{run_line}", out.status);
    }
    let last = if out.check.is_empty() { "no change reached a full check".to_string() } else { out.check.clone() };
    if let Some((throng_harness::proof::Status::Fail, r)) = &out.proof {
        return format!(
            "A change passed your build and tests but failed {} independent acceptance test(s) written from the goal, so nothing was pushed (status: {}).\n\nLast check: {last}\n\n{stats}{run_line}",
            r.candidate_failures.len(),
            out.status
        );
    }
    format!("No change passed your build and tests, so nothing was pushed (status: {}).\n\nLast check: {last}\n\n{stats}{run_line}", out.status)
}

/// The run summary throng cloud keeps for run history.
pub fn run_record(ctx: &Ctx, task: &Task, prov: &ProviderPick, out: &Outcome, p: &Published) -> Value {
    json!({
        "repo": ctx.repo,
        "event": ctx.event_name,
        "mode": task.mode,
        "number": task.number,
        "goal": clip(&task.goal, 500),
        "status": out.status,
        "verified": out.verified,
        "check": out.check,
        "agents": out.agents,
        "verified_agents": out.verified_agents,
        "done_claims": out.done_claims,
        "false_done_caught": out.false_done_caught,
        "tests_passed": out.tests_passed,
        "tests_failed": out.tests_failed,
        "ladder": out.ladder,
        "tokens": out.tokens,
        "cost_usd": out.cost_usd,
        "wall_ms": out.wall_ms,
        "provider": prov.kind,
        "model": prov.model,
        "pr_url": p.pr_url,
        "branch": p.branch,
        "run_id": ctx.run_id,
        "run_url": ctx.run_url(),
        "version": crate::core::VERSION,
    })
}

/// POST the run summary to throng cloud, authenticated by the account's run
/// key and nothing else: the workflow's GitHub token is never sent.
pub async fn report(cloud: &str, run_key: &str, record: &Value) -> Result<()> {
    if run_key.trim().is_empty() {
        bail!("no run key: run history is off");
    }
    let http = reqwest::Client::builder().timeout(Duration::from_secs(15)).build()?;
    let req = http.post(format!("{cloud}/api/runs")).json(record).header("User-Agent", "throng-ci").bearer_auth(run_key.trim());
    let r = req.send().await?;
    if !r.status().is_success() {
        bail!("throng cloud: {}", r.status());
    }
    Ok(())
}

fn append(path_var: &str, text: &str) {
    if let Some(p) = std::env::var_os(path_var) {
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new().append(true).create(true).open(p) {
            let _ = f.write_all(text.as_bytes());
        }
    }
}

fn write_outputs(summary: &Value) {
    let mut out = String::new();
    for k in ["status", "verified", "pr_url", "pr_number", "branch", "cost_usd", "tokens", "tests_passed", "tests_failed", "done_claims", "false_done_caught"] {
        let v = &summary[k];
        let txt = match v {
            Value::Null => String::new(),
            Value::String(s) => s.clone(),
            other => other.to_string(),
        };
        out.push_str(&format!("{k}={txt}\n"));
    }
    append("GITHUB_OUTPUT", &out);
    let md = format!(
        "### throng\n\n- Status: {}\n- Check: {}\n- False \"done\" caught: {} of {}\n- Pull request: {}\n- Tokens: {}, cost ${:.2}\n\n{}\n",
        summary["status"].as_str().unwrap_or(""),
        summary["check"].as_str().unwrap_or("none"),
        summary["false_done_caught"].as_u64().unwrap_or(0),
        summary["done_claims"].as_u64().unwrap_or(0),
        summary["pr_url"].as_str().unwrap_or("none"),
        summary["tokens"].as_u64().unwrap_or(0),
        summary["cost_usd"].as_f64().unwrap_or(0.0),
        BADGE_LINE
    );
    append("GITHUB_STEP_SUMMARY", &md);
    append("GITHUB_STEP_SUMMARY", "\n[Throng plans for private repositories and cloud run history](https://throng.tensorust.com/pricing)\n");
}

fn emit(v: &Value) {
    println!("{}", serde_json::to_string_pretty(v).unwrap_or_default());
}

/// `throng ci`.
pub async fn run(args: CiArgs, data_dir: Option<PathBuf>) -> Result<i32> {
    let env = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
    let ctx = Ctx::from(&args, &env)?;
    let plan = ctx.plan(args.goal.as_deref());
    let task = match plan {
        Plan::Skip(why) => {
            eprintln!("throng ci: nothing to do: {why}");
            emit(&json!({"status": "skipped", "reason": why, "event": ctx.event_name, "dry_run": args.dry_run}));
            return Ok(EXIT_VERIFIED);
        }
        Plan::Run(t) => t,
    };
    let branch = branch_name(&task, ctx.run_id.as_deref());
    if args.dry_run {
        let prov = pick_provider(&ctx.cfg, &env);
        emit(&json!({
            "dry_run": true,
            "event": ctx.event_name,
            "repo": ctx.repo,
            "mode": task.mode,
            "number": task.number,
            "pull": task.pull,
            "goal": task.goal,
            "check_actor": task.check_actor.then_some(task.actor.clone()),
            "branch": match task.mode { Mode::Autofix => task.head_branch.clone(), Mode::Review => None, Mode::Fix => Some(branch.clone()) },
            "push": match task.mode { Mode::Autofix => "push to the pull request branch", Mode::Review => "post a review", Mode::Fix => "push branch, open or update a pull request" },
            "provider": prov.as_ref().ok(),
            "provider_error": prov.as_ref().err().map(|e| e.to_string()),
            "config": ctx.cfg,
            "report": ctx.report.then(|| format!("{}/api/runs", ctx.cloud)),
        }));
        return Ok(EXIT_VERIFIED);
    }
    let token = ctx.token.clone().ok_or_else(|| anyhow!("GITHUB_TOKEN is not set; give the step `env: GITHUB_TOKEN: ${{{{ github.token }}}}`"))?;
    if ctx.repo.is_empty() {
        bail!("GITHUB_REPOSITORY is not set");
    }
    // The agents must never see the GitHub token or the run key.
    for k in SCRUB {
        std::env::remove_var(k);
    }
    let gh = Gh::new(&ctx.api, &token, &ctx.repo);
    let res = execute(&ctx, &gh, task.clone(), &branch, data_dir, &token).await;
    match res {
        Ok(code) => Ok(code),
        Err(e) => {
            if let (Some(n), Mode::Fix | Mode::Autofix) = (task.number, task.mode) {
                let run_line = ctx.run_url().map(|u| format!("\n\nRun log: {u}")).unwrap_or_default();
                let _ = gh.comment(n, &format!("throng stopped with an error: {}{run_line}", clip(&format!("{e:#}"), 600))).await;
            }
            let msg = format!("{e:#}");
            emit(&json!({"status": "error", "error": msg, "exit_code": EXIT_ERROR, "verdict": Verdict::error(&msg, EXIT_ERROR)}));
            Err(e)
        }
    }
}

async fn execute(ctx: &Ctx, gh: &Gh, mut task: Task, branch: &str, data_dir: Option<PathBuf>, token: &str) -> Result<i32> {
    if task.check_actor {
        let user = task.actor.clone().unwrap_or_default();
        if !gh.can_write(&user, task.association.as_deref()).await {
            eprintln!("throng ci: {user} has no write access to {}; ignoring", ctx.repo);
            emit(&json!({"status": "skipped", "reason": format!("{user} has no write access")}));
            return Ok(EXIT_VERIFIED);
        }
    }
    let env = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
    let prov = match pick_provider(&ctx.cfg, &env) {
        Ok(p) => p,
        Err(e) => {
            if let Some(n) = task.number {
                let _ = gh.comment(n, &e.to_string()).await;
            }
            return Err(e);
        }
    };
    if let Some(id) = task.comment_id {
        let _ = gh.react(id, "eyes").await;
    }
    let git = Git::new(&ctx.workspace, &ctx.remote(), &ctx.server, Some(token));
    // Resolve what the event left open.
    let mut base = None;
    if task.goal.trim().is_empty() {
        if let Some(n) = task.number {
            let i = gh.get(&format!("/repos/{}/issues/{n}", ctx.repo)).await?;
            task.title = s(&i["title"]);
            task.goal = match task.mode {
                Mode::Review => review_goal(n, &task.title, &s(&i["body"])),
                _ => issue_goal(&task.title, &s(&i["body"])),
            };
        }
    }
    match task.mode {
        Mode::Fix if task.pull => {
            // A request on a pull request: work on its head; the result is a
            // pull request into that branch (or into its base, for a fork).
            let n = task.number.unwrap_or(0);
            let pr = gh.get(&format!("/repos/{}/pulls/{n}", ctx.repo)).await?;
            let head = s(&pr["head"]["ref"]);
            if s(&pr["head"]["repo"]["full_name"]) == ctx.repo {
                git.checkout_remote(&format!("refs/heads/{head}"), &head)?;
                base = Some(head);
            } else {
                git.checkout_remote(&format!("refs/pull/{n}/head"), &format!("throng-pr-{n}"))?;
                base = Some(s(&pr["base"]["ref"]));
            }
        }
        Mode::Autofix => {
            let b = task.head_branch.clone().unwrap_or_default();
            git.checkout_remote(&format!("refs/heads/{b}"), &b)?;
            if let Some(id) = task.workflow_run_id {
                if let Ok(logs) = gh.failed_jobs(id, 12_000).await {
                    if !logs.trim().is_empty() {
                        task.goal = format!("{}\n\nWhat failed:\n{logs}", task.goal);
                    }
                }
            }
        }
        // A review started by dispatch (the App) runs on the default branch:
        // check out the pull request's head first.
        Mode::Review if !ctx.event_name.starts_with("pull_request") => {
            let n = task.number.unwrap_or(0);
            git.checkout_remote(&format!("refs/pull/{n}/head"), &format!("throng-review-{n}"))?;
        }
        _ => {}
    }
    let base = match base {
        Some(b) => b,
        None => match ctx.event["repository"]["default_branch"].as_str() {
            Some(b) => b.to_string(),
            None => gh.default_branch().await?,
        },
    };
    eprintln!(
        "throng ci: {} #{} with {} {} ({} agents)",
        serde_json::to_string(&task.mode)?.trim_matches('"'),
        task.number.map(|n| n.to_string()).unwrap_or_else(|| "-".into()),
        prov.kind,
        prov.model,
        ctx.cfg.agents
    );
    let mut out = run_swarm(&ctx.workspace, &task, &ctx.cfg, &prov, data_dir.clone()).await?;
    if ctx.proof {
        prove(&ctx.workspace, &task.goal, &prov, ctx.cfg.budget_usd, data_dir, &mut out).await;
    }
    let web = format!("{}/{}", ctx.server, ctx.repo);
    let published = publish(gh, &git, &task, &out, &base, branch, &prov, ctx.run_url().as_deref(), &web).await?;
    let verdict = out.verdict(&prov);
    let code = if out.verified { EXIT_VERIFIED } else { EXIT_NOT_VERIFIED };
    if let (true, Some(key)) = (ctx.report, ctx.run_key.as_deref()) {
        let rec = run_record(ctx, &task, &prov, &out, &published);
        if let Err(e) = report(&ctx.cloud, key, &rec).await {
            eprintln!("throng ci: run history not saved: {e:#}");
        }
    }
    let summary = json!({
        "status": out.status,
        "verified": out.verified,
        "mode": task.mode,
        "number": task.number,
        "check": out.check,
        "branch": published.branch,
        "commit": published.commit,
        "pr_number": published.pr_number,
        "pr_url": published.pr_url,
        "pr_created": published.pr_created,
        "comment_url": published.comment_url,
        "review_url": published.review_url,
        "agents": out.agents,
        "verified_agents": out.verified_agents,
        "done_claims": out.done_claims,
        "false_done_caught": out.false_done_caught,
        "tests_passed": out.tests_passed,
        "tests_failed": out.tests_failed,
        "tokens": out.tokens,
        "cost_usd": out.cost_usd,
        "wall_ms": out.wall_ms,
        "provider": prov.kind,
        "model": prov.model,
        "exit_code": code,
        "verdict": verdict,
    });
    write_outputs(&summary);
    emit(&summary);
    Ok(code)
}

/// `--proof`: the independent proof gate (`throng_harness::proof`) on the
/// swarm's verified change. One examiner call on the run's provider writes
/// acceptance tests from the goal; the tests that fail on the checked-out
/// code by an assertion are kept and must pass on the change. A failing kept
/// test makes the run not verified (exit 3). The examiner's tokens and cost
/// are added to the run's. Once the run has spent `budget_usd`, the examiner
/// is not called: the proof gate reads `none_kept`.
async fn prove(ws: &Path, goal: &str, prov: &ProviderPick, budget_usd: Option<f64>, data_dir: Option<PathBuf>, out: &mut Outcome) {
    use throng_harness::proof::{self, Status};
    let examiner_model = format!("{}/{}", prov.kind, prov.model);
    if !out.verified {
        let why = if out.status == throng_harness::swarm::STATUS_UNCHECKED { "the repository has no check to run" } else { "no change passed the check" };
        out.proof = Some(proof_not_run(&examiner_model, format!("not run: {why}")));
        return;
    }
    let Some(branch) = out.local_branch.clone() else {
        out.proof = Some(proof_not_run(&examiner_model, "not run: the verified change has no local branch to test".into()));
        return;
    };
    let core: Arc<Core> = Core::new(data_dir);
    let ws = std::fs::canonicalize(ws).unwrap_or_else(|_| ws.to_path_buf());
    let r: Result<Option<(Status, proof::ProofReport)>> = async {
        let snap = throng_harness::repo::snapshot(&ws, &core.engine.instance_dir())?;
        let project = core.engine.open_project(&snap, "proof")?;
        let Some(runner) = proof::runner(&project) else { return Ok(None) };
        if let Some(b) = budget_usd.filter(|b| out.cost_usd >= *b) {
            let ex = proof::default_examiner(&throng_harness::session::config::ModelSpec::new(&prov.kind, &prov.model));
            let mut exam = proof::Exam { examiner_model: ex.label(), ..Default::default() };
            exam.discarded.push(proof::Discarded { name: "examiner".into(), reason: format!("not run: the run spent its budget (${:.2} of ${b:.2})", out.cost_usd) });
            return Ok(Some((Status::NoneKept, exam.report(vec![]))));
        }
        let base = throng_engine::tree::WorkspaceState::new(project.base.clone());
        // The candidate: the base with the result branch's version of each changed file.
        let mut cand = base.clone();
        for p in verdict::files_in_patch(out.patch.as_deref().unwrap_or("")) {
            let o = std::process::Command::new("git").arg("-C").arg(&ws).args(["show", &format!("{branch}:{p}")]).output()?;
            cand = if o.status.success() { cand.with_file(&p, o.stdout) } else { cand.with_deleted(&p) };
        }
        let paths = proof::proof_paths(&runner, &base, goal, proof::DEFAULT_TESTS);
        // One rung above the run's model where the provider has one.
        let ex = proof::default_examiner(&throng_harness::session::config::ModelSpec::new(&prov.kind, &prov.model));
        let req = throng_harness::llm::ChatRequest {
            model: ex.model.clone(),
            messages: proof::examiner_messages(goal, &runner, &base, &paths),
            tools: vec![],
            native_tools: false,
            temperature: None,
            seed: None,
            max_tokens: 16000,
            num_ctx: None,
        };
        let pc =
            throng_harness::llm::ProviderConfig { kind: ex.provider.clone(), base_url: None, api_key: None, model: ex.model.clone(), concurrency: None, rpm: None, price_in: None, price_out: None };
        let mut exam = proof::Exam { examiner_model: ex.label(), ..Default::default() };
        eprintln!("throng ci: proof: {} is writing {} acceptance test(s) from the goal", exam.examiner_model, paths.len());
        match throng_harness::llm::build_provider(&pc)?.chat(&req, &|_| {}).await {
            Ok(resp) => {
                let u = &resp.usage;
                let reported = resp.raw.as_ref().and_then(|r| r.get("total_cost_usd")).and_then(|v| v.as_f64());
                let usd = throng_harness::session::cost::Ledger::default().record_reported("examiner", &ex.provider, &ex.model, u, None, reported);
                out.cost_usd += usd;
                out.tokens += u.input_tokens + u.output_tokens + u.cache_read_tokens + u.cache_write_tokens;
                out.input_tokens += u.input_tokens;
                out.cache_read_tokens += u.cache_read_tokens;
                exam.requirements = proof::parse_requirements(&resp.text);
                let (files, discarded) = proof::parse_reply(&resp.text, &runner, &base, &paths);
                exam.files = files;
                exam.discarded = discarded;
                let (kept, d) = proof::keep(&core.engine, &project, &base, &runner, &exam.files).await;
                exam.kept = kept;
                exam.discarded.extend(d);
            }
            Err(e) => exam.discarded.push(proof::Discarded { name: "examiner".into(), reason: format!("the examiner call failed: {}", clip(&e.to_string(), 200)) }),
        }
        if exam.kept.is_empty() {
            return Ok(Some((Status::NoneKept, exam.report(vec![]))));
        }
        let run = proof::gate(&core.engine, &project, &cand, &runner, &exam).await;
        Ok(Some(if run.passed() { (Status::Pass, exam.report(vec![])) } else { (Status::Fail, exam.report(run.failures)) }))
    }
    .await;
    match r {
        Ok(Some((status, report))) => {
            let n = report.kept.len();
            match status {
                Status::Pass => out.check = format!("{} [proof: {n} independent test(s) pass]", out.check),
                Status::Fail => {
                    out.verified = false;
                    out.status = "proof_failed".into();
                    out.check = format!("{} [proof: FAIL {}/{n}: {}]", out.check, report.candidate_failures.len(), report.candidate_failures.join(", "));
                }
                _ => out.check = format!("{} [proof: none kept]", out.check),
            }
            eprintln!("throng ci: proof: {} ({n} kept, {} discarded)", status.as_str(), report.discarded.len());
            out.proof = Some((status, report));
        }
        Ok(None) => {
            let why = format!("not run: {PROOF_NO_TEMPLATE}");
            eprintln!("throng ci: proof: {why}");
            out.check = format!("{} [proof: not run]", out.check);
            out.proof = Some(proof_not_run(&examiner_model, why));
        }
        Err(e) => {
            let why = format!("not run: the proof gate could not run: {}", clip(&format!("{e:#}"), 300));
            eprintln!("throng ci: proof: {why}");
            out.check = format!("{} [proof: not run]", out.check);
            out.proof = Some(proof_not_run(&examiner_model, why));
        }
    }
}

/// Why `--proof` did not run on a repository whose main check has no proof template.
pub const PROOF_NO_TEMPLATE: &str = "no proof template for this repository's check (the gate covers pytest, unittest, Django's tests/runtests.py, sympy's bin/test and cargo test)";

/// The proof gate's entry when it did not run, with the reason (the verdict
/// carries it as `gates: proof: not_run` and in `proof.discarded`).
fn proof_not_run(examiner_model: &str, why: String) -> (throng_harness::proof::Status, throng_harness::proof::ProofReport) {
    let discarded = vec![throng_harness::proof::Discarded { name: "examiner".into(), reason: why }];
    (throng_harness::proof::Status::NotRun, throng_harness::proof::ProofReport { examiner_model: examiner_model.to_string(), discarded, ..Default::default() })
}

/// Run the swarm on the workspace and wait for its result. Progress goes to stderr.
async fn run_swarm(ws: &Path, task: &Task, cfg: &CiConfig, prov: &ProviderPick, data_dir: Option<PathBuf>) -> Result<Outcome> {
    let core: Arc<Core> = Core::new(data_dir);
    let t0 = Instant::now();
    let ws = std::fs::canonicalize(ws).unwrap_or_else(|_| ws.to_path_buf());
    // The verified cost ladder unless the config pins a model.
    let ladder: Vec<String> = if cfg.model.is_none() { crate::core::default_ladder(&prov.kind).iter().map(|m| m.to_string()).collect() } else { vec![] };
    let agents = if ladder.is_empty() { cfg.agents } else { cfg.agents.max(2) };
    let args = json!({
        "ladder": ladder, "escalation": if ladder.is_empty() { Value::Null } else { json!("adaptive") },
        "repo": ws, "goal": task.goal, "agents": agents, "provider": prov.kind, "model": prov.model,
        "pattern": cfg.pattern, "max_steps": cfg.max_steps, "budget_usd": cfg.budget_usd, "minutes": cfg.minutes,
        "writable": cfg.writable, "test_edits": cfg.test_edits, "gate": cfg.gate.as_ref().map(|g| g.join(",")), "apply": false,
    });
    let id = core.start(args).await?;
    let swarm = core.swarm(Some(&id)).ok_or_else(|| anyhow!("swarm {id} vanished"))?;
    let mut rx = swarm.subscribe();
    loop {
        let e = match rx.recv().await {
            Ok(e) => e,
            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
            Err(_) => break,
        };
        let t = t0.elapsed().as_secs();
        let t = format!("{:>2}:{:02}", t / 60, t % 60);
        match &e {
            SwarmEvent::AgentSpawned { agent, role, .. } => eprintln!("{t}  {agent:<10} spawned ({role})"),
            SwarmEvent::Check { agent, check } => eprintln!("{t}  {agent:<10} check: {}", check.summary),
            SwarmEvent::AgentDone { agent, state, steps, tokens, files_changed, .. } => eprintln!(
                "{t}  {agent:<10} {} after {steps} steps, {tokens} tokens, {files_changed} file(s)",
                match state {
                    AgentState::Verified => "VERIFIED",
                    AgentState::Failed => "failed",
                    AgentState::Stopped => "stopped",
                    _ => "done",
                }
            ),
            SwarmEvent::Merge { agents, detail, .. } => eprintln!("{t}  merge of {}: {}", agents.len(), clip(detail, 200)),
            SwarmEvent::Log { text, .. } => eprintln!("{t}  {}", clip(text, 300)),
            SwarmEvent::SwarmDone { .. } => break,
            _ => {}
        }
    }
    for _ in 0..200 {
        if let Some(r) = core.result(&id) {
            let mut o = Outcome::from_result(&r);
            o.ladder = ladder;
            return Ok(o);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    bail!("the swarm ended without a result")
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Bytes;
    use axum::extract::State;
    use axum::http::{Method, StatusCode, Uri};
    use axum::Json;
    use parking_lot::Mutex;
    use std::process::Command;

    fn cfg() -> CiConfig {
        CiConfig::default()
    }

    fn env_of(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let v: Vec<(String, String)> = pairs.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect();
        move |k: &str| v.iter().find(|(a, _)| a == k).map(|(_, b)| b.clone())
    }

    fn comment_event(body: &str, pull: bool) -> Value {
        let mut issue = json!({"number": 7, "title": "Parser drops the last token", "body": "Repro: parse(\"a b\") gives [a]."});
        if pull {
            issue["pull_request"] = json!({"url": "x"});
        }
        json!({
            "action": "created",
            "issue": issue,
            "comment": {"id": 55, "body": body, "user": {"login": "alice", "type": "User"}, "author_association": "MEMBER"},
            "repository": {"full_name": "o/r", "default_branch": "main"},
            "sender": {"login": "alice"}
        })
    }

    #[test]
    fn config_defaults_and_parse() {
        let c = CiConfig::parse("").unwrap();
        assert_eq!(c, CiConfig::default());
        let c = CiConfig::parse("provider = \"OpenAI\"\nmodel = \"\"\nagents = 500\nbudget_usd = 2.5\nautofix = true\nreview = true\n").unwrap();
        assert_eq!(c.provider, "openai");
        assert_eq!(c.model, None);
        assert_eq!(c.agents, 64);
        assert_eq!(c.budget_usd, Some(2.5));
        assert!(c.autofix && c.review);
        assert!(CiConfig::parse("agents = \"many\"").is_err());
        let missing = CiConfig::load(Path::new("/definitely/not/here/throng.toml")).unwrap();
        assert_eq!(missing, CiConfig::default());
    }

    #[test]
    fn trigger_parsing() {
        let t = cfg().triggers;
        assert_eq!(after_trigger("/throng fix it", &t).as_deref(), Some("fix it"));
        assert_eq!(after_trigger("  /THRONG: fix it", &t).as_deref(), Some("fix it"));
        assert_eq!(after_trigger("/throng", &t).as_deref(), Some(""));
        assert_eq!(after_trigger("@throng-agent please add tests", &t).as_deref(), Some("please add tests"));
        assert_eq!(after_trigger("@throng please", &t), None);
        assert_eq!(after_trigger("/thronged", &t), None);
        assert_eq!(after_trigger("looks good /throng", &t), None);
    }

    #[test]
    fn derive_issue_comment() {
        let Plan::Run(t) = derive("issue_comment", &comment_event("/throng handle empty input too", false), &cfg()) else { panic!() };
        assert_eq!(t.mode, Mode::Fix);
        assert_eq!(t.number, Some(7));
        assert!(!t.pull);
        assert!(t.goal.starts_with("handle empty input too"));
        assert!(t.goal.contains("Parser drops the last token"));
        assert_eq!(t.comment_id, Some(55));
        assert!(t.check_actor);
        assert_eq!(t.actor.as_deref(), Some("alice"));
        // Bare trigger: the issue is the goal.
        let Plan::Run(t) = derive("issue_comment", &comment_event("/throng", false), &cfg()) else { panic!() };
        assert!(t.goal.starts_with("Parser drops the last token\n\nRepro"));
        // Not a trigger, an edit, a bot.
        assert!(matches!(derive("issue_comment", &comment_event("thanks!", false), &cfg()), Plan::Skip(_)));
        let mut e = comment_event("/throng", false);
        e["action"] = json!("edited");
        assert!(matches!(derive("issue_comment", &e, &cfg()), Plan::Skip(_)));
        let mut e = comment_event("/throng", false);
        e["comment"]["user"]["type"] = json!("Bot");
        assert!(matches!(derive("issue_comment", &e, &cfg()), Plan::Skip(_)));
        // On a pull request.
        let Plan::Run(t) = derive("issue_comment", &comment_event("/throng add a test", true), &cfg()) else { panic!() };
        assert!(t.pull);
    }

    #[test]
    fn derive_issue_label() {
        let ev = json!({"action": "labeled", "label": {"name": "Throng"}, "issue": {"number": 3, "title": "Add --json", "body": "Print JSON.", "labels": []}, "sender": {"login": "bob"}});
        let Plan::Run(t) = derive("issues", &ev, &cfg()) else { panic!() };
        assert_eq!(t.goal, "Add --json\n\nPrint JSON.");
        assert_eq!(t.number, Some(3));
        assert!(!t.check_actor);
        let ev = json!({"action": "labeled", "label": {"name": "bug"}, "issue": {"number": 3, "title": "x"}});
        assert!(matches!(derive("issues", &ev, &cfg()), Plan::Skip(_)));
        let ev = json!({"action": "opened", "issue": {"number": 4, "title": "y", "body": "", "labels": [{"name": "throng"}]}});
        let Plan::Run(t) = derive("issues", &ev, &cfg()) else { panic!() };
        assert_eq!(t.goal, "y");
    }

    #[test]
    fn derive_workflow_run() {
        let ev = json!({
            "action": "completed",
            "workflow_run": {"id": 901, "name": "CI", "conclusion": "failure", "head_branch": "feat/x", "pull_requests": [{"number": 12}],
                             "head_repository": {"full_name": "o/r"}, "head_commit": {"message": "add x"}},
            "repository": {"full_name": "o/r"}
        });
        assert!(matches!(derive("workflow_run", &ev, &cfg()), Plan::Skip(r) if r.contains("autofix is off")));
        let mut c = cfg();
        c.autofix = true;
        let Plan::Run(t) = derive("workflow_run", &ev, &c) else { panic!() };
        assert_eq!(t.mode, Mode::Autofix);
        assert_eq!(t.number, Some(12));
        assert_eq!(t.head_branch.as_deref(), Some("feat/x"));
        assert_eq!(t.workflow_run_id, Some(901));
        assert!(t.goal.starts_with("Make the failing checks pass"));
        // Its own fix failing again: no loop.
        let mut e2 = ev.clone();
        e2["workflow_run"]["head_commit"]["message"] = json!("throng: Make the failing checks pass. Workflow ...");
        assert!(matches!(derive("workflow_run", &e2, &c), Plan::Skip(_)));
        // Fork, success, no PR.
        let mut e3 = ev.clone();
        e3["workflow_run"]["head_repository"]["full_name"] = json!("fork/r");
        assert!(matches!(derive("workflow_run", &e3, &c), Plan::Skip(_)));
        let mut e4 = ev.clone();
        e4["workflow_run"]["conclusion"] = json!("success");
        assert!(matches!(derive("workflow_run", &e4, &c), Plan::Skip(_)));
        let mut e5 = ev;
        e5["workflow_run"]["pull_requests"] = json!([]);
        assert!(matches!(derive("workflow_run", &e5, &c), Plan::Skip(_)));
    }

    #[test]
    fn derive_review_and_dispatch() {
        let ev = json!({"action": "opened", "pull_request": {"number": 9, "title": "Speed up", "body": "Faster.", "draft": false, "user": {"login": "c"}}});
        assert!(matches!(derive("pull_request", &ev, &cfg()), Plan::Skip(_)));
        let mut c = cfg();
        c.review = true;
        let Plan::Run(t) = derive("pull_request", &ev, &c) else { panic!() };
        assert_eq!(t.mode, Mode::Review);
        assert_eq!(t.number, Some(9));
        let ev = json!({"inputs": {"goal": "Add a CHANGELOG entry", "issue": "15", "comment_id": "77", "actor": "dana"}});
        let Plan::Run(t) = derive("workflow_dispatch", &ev, &cfg()) else { panic!() };
        assert_eq!((t.number, t.comment_id, t.actor.as_deref()), (Some(15), Some(77), Some("dana")));
        assert_eq!(t.goal, "Add a CHANGELOG entry");
        let ev = json!({"inputs": {"goal": "", "issue": ""}});
        assert!(matches!(derive("workflow_dispatch", &ev, &cfg()), Plan::Skip(_)));
        let ev = json!({"client_payload": {"issue": 4}});
        let Plan::Run(t) = derive("repository_dispatch", &ev, &cfg()) else { panic!() };
        assert_eq!(t.number, Some(4));
        assert!(t.goal.is_empty());
        assert!(matches!(derive("push", &json!({}), &cfg()), Plan::Skip(_)));
        // The App's dispatches: autofix and review.
        let ev = json!({"inputs": {"mode": "autofix", "issue": "12", "branch": "feat/x", "run_id": "901"}});
        let Plan::Run(t) = derive("workflow_dispatch", &ev, &cfg()) else { panic!() };
        assert_eq!(t.mode, Mode::Autofix);
        assert_eq!((t.number, t.pull, t.head_branch.as_deref(), t.workflow_run_id), (Some(12), true, Some("feat/x"), Some(901)));
        assert!(t.goal.starts_with("Make the failing checks pass"));
        assert!(matches!(derive("workflow_dispatch", &json!({"inputs": {"mode": "autofix", "issue": "12"}}), &cfg()), Plan::Skip(_)));
        let Plan::Run(t) = derive("workflow_dispatch", &json!({"inputs": {"mode": "review", "issue": "9"}}), &cfg()) else { panic!() };
        assert_eq!((t.mode, t.number, t.pull), (Mode::Review, Some(9), true));
        assert!(t.goal.is_empty());
        let Plan::Run(t) = derive("workflow_dispatch", &json!({"inputs": {"goal": "x", "issue": "9", "pull": "true"}}), &cfg()) else { panic!() };
        assert_eq!((t.mode, t.pull), (Mode::Fix, true));
    }

    #[test]
    fn branch_names() {
        assert_eq!(slug("Parser drops the LAST token!!"), "parser-drops-the-last-token");
        assert_eq!(slug("???"), "change");
        let long = slug("Make the failing checks pass on every platform we support today and tomorrow");
        assert!(long.len() <= 40 && !long.ends_with('-'), "{long}");
        let Plan::Run(t) = derive("issue_comment", &comment_event("/throng", false), &cfg()) else { panic!() };
        assert_eq!(branch_name(&t, Some("1")), "throng/7-parser-drops-the-last-token");
        let mut t2 = t.clone();
        t2.number = None;
        assert_eq!(branch_name(&t2, Some("4242")), "throng/run-4242-parser-drops-the-last-token");
    }

    #[test]
    fn provider_order() {
        let c = cfg();
        let p = pick_provider(&c, &env_of(&[("OPENAI_API_KEY", "x"), ("CLAUDE_CODE_OAUTH_TOKEN", "t")])).unwrap();
        assert_eq!((p.kind.as_str(), p.model.as_str(), p.source.as_str()), ("claude-code", "haiku", "CLAUDE_CODE_OAUTH_TOKEN"));
        let p = pick_provider(&c, &env_of(&[("OPENAI_API_KEY", "x"), ("ANTHROPIC_API_KEY", "y")])).unwrap();
        assert_eq!(p.kind, "anthropic");
        let p = pick_provider(&c, &env_of(&[("GOOGLE_API_KEY", "g")])).unwrap();
        assert_eq!(p.kind, "gemini");
        let p = pick_provider(&c, &env_of(&[("DEEPSEEK_API_KEY", "d")])).unwrap();
        assert_eq!((p.kind.as_str(), p.model.as_str()), ("deepseek", "deepseek-flash"));
        let p = pick_provider(&c, &env_of(&[("OPENROUTER_API_KEY", "o"), ("DEEPSEEK_API_KEY", "d")])).unwrap();
        assert_eq!(p.kind, "openrouter");
        let e = pick_provider(&c, &env_of(&[("OPENAI_API_KEY", "  ")])).unwrap_err();
        assert!(e.to_string().contains("CLAUDE_CODE_OAUTH_TOKEN"));
        let mut c2 = cfg();
        c2.provider = "openai".into();
        c2.model = Some("gpt-5".into());
        let p = pick_provider(&c2, &env_of(&[])).unwrap();
        assert_eq!((p.kind.as_str(), p.model.as_str(), p.source.as_str()), ("openai", "gpt-5", "config"));
    }

    #[test]
    fn small_formatters() {
        assert_eq!(thousands(0), "0");
        assert_eq!(thousands(1234567), "1,234,567");
        assert_eq!(duration(61_000), "1m 1s");
        assert_eq!(duration(9_500), "9s");
        let log = "2026-12-10T12:00:00.1234567Z first\n2026-12-10T12:00:01.0000000Z error[E0308]: mismatched types\nplain";
        assert_eq!(log_tail(log, 2), "error[E0308]: mismatched types\nplain");
    }

    // ---- mock GitHub (and throng cloud) server -------------------------------

    /// (method, path with query, JSON body, auth header, every header)
    type Call = (String, String, Value, Option<String>, Vec<(String, String)>);

    #[derive(Clone, Default)]
    struct Mock {
        calls: Arc<Mutex<Vec<Call>>>,
        existing_pr: Arc<Mutex<bool>>,
        deny_pr: Arc<Mutex<bool>>,
        permission: Arc<Mutex<String>>,
    }

    impl Mock {
        fn calls(&self) -> Vec<Call> {
            self.calls.lock().clone()
        }
        fn find(&self, method: &str, path_prefix: &str) -> Vec<Value> {
            self.calls().into_iter().filter(|c| c.0 == method && c.1.starts_with(path_prefix)).map(|c| c.2).collect()
        }
    }

    async fn handler(State(m): State<Mock>, method: Method, uri: Uri, headers: axum::http::HeaderMap, body: Bytes) -> (StatusCode, Json<Value>) {
        let path = uri.path().to_string();
        let full = match uri.query() {
            Some(q) => format!("{path}?{q}"),
            None => path.clone(),
        };
        let auth = headers.get("authorization").or_else(|| headers.get("x-github-token")).and_then(|v| v.to_str().ok()).map(String::from);
        let all = headers.iter().map(|(k, v)| (k.as_str().to_string(), v.to_str().unwrap_or("").to_string())).collect();
        let v: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        m.calls.lock().push((method.to_string(), full.clone(), v, auth, all));
        let ok = |v: Value| (StatusCode::OK, Json(v));
        match (method.as_str(), path.as_str()) {
            ("GET", "/repos/o/r") => ok(json!({"full_name": "o/r", "default_branch": "main"})),
            ("GET", p) if p.ends_with("/permission") => ok(json!({"permission": m.permission.lock().clone()})),
            ("GET", "/repos/o/r/pulls") => {
                if *m.existing_pr.lock() {
                    ok(json!([{"number": 8, "html_url": "https://github.com/o/r/pull/8"}]))
                } else {
                    ok(json!([]))
                }
            }
            ("POST", "/repos/o/r/pulls") if *m.deny_pr.lock() => (StatusCode::FORBIDDEN, Json(json!({"message": "GitHub Actions is not permitted to create or approve pull requests."}))),
            ("POST", "/repos/o/r/pulls") => (StatusCode::CREATED, Json(json!({"number": 8, "html_url": "https://github.com/o/r/pull/8"}))),
            ("PATCH", "/repos/o/r/pulls/8") => ok(json!({"number": 8, "html_url": "https://github.com/o/r/pull/8"})),
            ("POST", "/repos/o/r/pulls/9/reviews") => ok(json!({"id": 5, "html_url": "https://github.com/o/r/pull/9#review-5"})),
            ("POST", p) if p.ends_with("/reactions") => (StatusCode::CREATED, Json(json!({"id": 1}))),
            ("POST", p) if p.starts_with("/repos/o/r/issues/") && p.ends_with("/comments") => (StatusCode::CREATED, Json(json!({"id": 99, "html_url": format!("https://github.com/o/r{p}#99")}))),
            ("POST", "/api/runs") => ok(json!({"ok": true})),
            _ => (StatusCode::NOT_FOUND, Json(json!({"message": "Not Found"}))),
        }
    }

    async fn serve(m: Mock) -> String {
        let app = axum::Router::new().fallback(handler).with_state(m);
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(l, app).await.unwrap();
        });
        format!("http://{addr}")
    }

    fn run_git(dir: &Path, args: &[&str]) -> String {
        let o = Command::new("git").current_dir(dir).args(args).output().expect("git");
        assert!(o.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&o.stderr));
        String::from_utf8_lossy(&o.stdout).trim().to_string()
    }

    /// A repo with one commit on main, a bare remote, and a local branch
    /// `throng/swarm-1` holding a "verified" change, as the swarm leaves it.
    fn fixture() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let t = tempfile::tempdir().unwrap();
        let remote = t.path().join("remote.git");
        let ws = t.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        run_git(t.path(), &["init", "-q", "--bare", remote.to_str().unwrap()]);
        run_git(&ws, &["init", "-q", "-b", "main"]);
        run_git(&ws, &["config", "user.email", "t@example.com"]);
        run_git(&ws, &["config", "user.name", "t"]);
        run_git(&ws, &["config", "commit.gpgsign", "false"]);
        std::fs::write(ws.join("lib.rs"), "fn a() {}\n").unwrap();
        run_git(&ws, &["add", "-A"]);
        run_git(&ws, &["commit", "-q", "-m", "init"]);
        run_git(&ws, &["push", "-q", remote.to_str().unwrap(), "main:refs/heads/main"]);
        run_git(&ws, &["checkout", "-q", "-b", "throng/swarm-1"]);
        std::fs::write(ws.join("lib.rs"), "fn a() {}\nfn b() {}\n").unwrap();
        run_git(&ws, &["commit", "-q", "-am", "throng: fix"]);
        run_git(&ws, &["checkout", "-q", "main"]);
        (t, ws, remote)
    }

    fn outcome(verified: bool) -> Outcome {
        Outcome {
            status: if verified { "verified" } else { "unverified" }.into(),
            verified,
            check: "2 units ok, 41 tests passed".into(),
            local_branch: verified.then(|| "throng/swarm-1".to_string()),
            patch: Some("--- a/lib.rs\n+++ b/lib.rs\n@@\n+fn b() {}\n".into()),
            agents: 3,
            verified_agents: if verified { 2 } else { 0 },
            tokens: 123_456,
            cost_usd: 0.8421,
            wall_ms: 372_000,
            summary: "done".into(),
            tests_passed: 41,
            tests_failed: 0,
            units: 2,
            gates: vec!["secrets ok".into()],
            done_claims: 3,
            false_done_caught: 1,
            ladder: vec!["claude-code/haiku".into(), "claude-code/sonnet".into()],
            input_tokens: 100_000,
            cache_read_tokens: 20_000,
            check_brief: None,
            proof: None,
        }
    }

    #[test]
    fn proof_is_opt_in_and_a_failed_proof_is_not_verified() {
        assert!(!CiConfig::default().proof, "the Action installs latest: proof stays off unless asked for");
        assert!(CiConfig::parse("proof = true\n").unwrap().proof);
        use throng_harness::proof::{Kept, ProofReport, Status};
        let report = ProofReport {
            examiner_model: "claude-code/sonnet".into(),
            kept: vec![Kept::new("test_sum", "tests/test_throng_proof_0.py")],
            discarded: vec![],
            candidate_failures: vec!["tests/test_throng_proof_0.py::test_sum".into()],
            ..Default::default()
        };
        let mut o = outcome(false);
        o.status = "proof_failed".into();
        o.proof = Some((Status::Fail, report.clone()));
        let v = o.verdict(&prov());
        assert_eq!((v.outcome, v.exit_code), (verdict::Outcome::NotVerified, 3));
        assert!(v.gates.iter().any(|g| g.name == "proof" && g.status == "fail"), "{:?}", v.gates);
        assert_eq!(v.proof.as_ref().unwrap().candidate_failures.len(), 1);
        assert!(not_verified_text(&o, "", "").contains("independent acceptance test"));
        let mut o = outcome(true);
        o.proof = Some((Status::Pass, ProofReport { candidate_failures: vec![], ..report }));
        let v = o.verdict(&prov());
        assert_eq!((v.outcome, v.evidence.as_str()), (verdict::Outcome::VerifiedChange, "proof"));
        assert_ne!(outcome(true).verdict(&prov()).evidence, "proof", "without --proof there is no proof claim");
    }

    /// `--proof` always leaves a proof entry with a reason,
    /// also when the gate has no template or could not run, and its message
    /// names every runner the gate covers.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn proof_always_records_an_entry_with_a_reason() {
        use throng_harness::proof::Status;
        // Nothing verified: not_run, and why.
        let mut o = outcome(false);
        prove(Path::new("."), "goal", &prov(), None, None, &mut o).await;
        let (st, r) = o.proof.clone().expect("a proof entry");
        assert_eq!(st, Status::NotRun);
        assert!(r.discarded[0].reason.contains("no change passed the check"), "{r:?}");
        let v = o.verdict(&prov());
        assert!(v.gates.iter().any(|g| g.name == "proof" && g.status == "not_run"), "{:?}", v.gates);
        // A verified change in a repository with no proof template (a node project).
        let repo = tempfile::tempdir().unwrap();
        std::fs::write(repo.path().join("package.json"), r#"{"name": "x", "scripts": {"test": "node t.js"}}"#).unwrap();
        let data = tempfile::tempdir().unwrap();
        let mut o = outcome(true);
        prove(repo.path(), "goal", &prov(), None, Some(data.path().to_path_buf()), &mut o).await;
        let (st, r) = o.proof.clone().expect("a proof entry");
        assert_eq!(st, Status::NotRun, "{r:?}");
        assert!(r.discarded[0].reason.contains("pytest, unittest, Django's tests/runtests.py, sympy's bin/test and cargo test"), "{r:?}");
        assert!(!r.discarded[0].reason.contains("Python with pytest and Rust only"));
        let v = o.verdict(&prov());
        assert_eq!(v.outcome, verdict::Outcome::VerifiedChange, "no template: the proof gate does not fail the change");
        assert!(v.gates.iter().any(|g| g.name == "proof" && g.status == "not_run"), "{:?}", v.gates);
        assert!(o.check.ends_with("[proof: not run]"), "{}", o.check);
        // The gate cannot start at all (the workspace is gone): not_run with the error.
        let gone = repo.path().join("no-such-workspace");
        let mut o = outcome(true);
        prove(&gone, "goal", &prov(), None, Some(data.path().to_path_buf()), &mut o).await;
        let (st, r) = o.proof.clone().expect("a proof entry when the gate errors");
        assert_eq!(st, Status::NotRun, "{r:?}");
        assert!(r.discarded[0].reason.starts_with("not run: the proof gate could not run:"), "{r:?}");
        assert!(o.verdict(&prov()).gates.iter().any(|g| g.name == "proof" && g.status == "not_run"));
    }

    /// A repository with no check makes an "unchecked" run that
    /// says why, never "no change passed your build and tests".
    #[test]
    fn a_run_with_no_check_says_so() {
        let mut o = outcome(false);
        o.status = throng_harness::swarm::STATUS_UNCHECKED.into();
        o.summary = "no check: the suite is too large to run on every change; set [check.test] in throng.toml".into();
        let v = o.verdict(&prov());
        assert_eq!((v.outcome, v.exit_code), (verdict::Outcome::UncheckedChange, 3));
        assert_eq!(v.note.as_deref(), Some(o.summary.as_str()));
        let t = not_verified_text(&o, "", "");
        assert!(t.contains("no check: the suite is too large to run on every change; set [check.test] in throng.toml") && !t.contains("No change passed"), "{t}");
    }

    fn prov() -> ProviderPick {
        ProviderPick { kind: "claude-code".into(), model: "sonnet".into(), source: "CLAUDE_CODE_OAUTH_TOKEN".into() }
    }

    /// `--proof` respects the run's budget: once the swarm has spent it, the
    /// examiner is not called and the proof gate claims nothing.
    #[tokio::test]
    async fn proof_skips_the_examiner_once_the_budget_is_spent() {
        let t = tempfile::tempdir().unwrap();
        let ws = t.path().join("ws");
        std::fs::create_dir_all(ws.join("tests")).unwrap();
        std::fs::write(ws.join("pytest.ini"), "[pytest]\n").unwrap();
        std::fs::write(ws.join("calc.py"), "def add(a, b):\n    return a - b\n").unwrap();
        std::fs::write(ws.join("tests/test_calc.py"), "from calc import add\n\n\ndef test_add_zero():\n    assert add(2, 0) == 2\n").unwrap();
        let m = throng_harness::session::mock::Scripted::register("mock-ci-proof-budget");
        m.script(throng_harness::proof::EXAMINER_ROLE, vec![throng_harness::session::mock::reply("<file path=\"tests/test_throng_proof_0.py\">\ndef test_a():\n    assert False\n</file>\n")]);
        let p = ProviderPick { kind: "mock-ci-proof-budget".into(), model: "m".into(), source: "test".into() };
        let mut o = outcome(true);
        o.cost_usd = 1.25;
        prove(&ws, "add must add", &p, Some(1.0), Some(t.path().join("data")), &mut o).await;
        assert_eq!(m.remaining(throng_harness::proof::EXAMINER_ROLE), 1, "the examiner was not called past the budget");
        let (status, report) = o.proof.clone().expect("the proof gate reports why it claims nothing");
        assert_eq!(status, throng_harness::proof::Status::NoneKept);
        assert!(report.discarded.iter().any(|d| d.name == "examiner" && d.reason.contains("budget")), "{report:?}");
        assert!(o.verified, "a skipped examiner leaves the existing verdict alone");
        assert_ne!(o.verdict(&p).evidence, "proof");
        assert_eq!((o.cost_usd * 100.0).round(), 125.0, "nothing was added for an examiner that never ran");
    }

    #[test]
    fn verdict_follows_the_swarm_and_bills_the_plan() {
        let v = outcome(true).verdict(&prov());
        assert_eq!((v.outcome.as_str(), v.exit_code), ("verified_change", EXIT_VERIFIED));
        assert_eq!(v.files_changed, vec!["lib.rs".to_string()]);
        // The plan pays unless Claude Code would bill a key or a cloud provider from this environment.
        assert_eq!(v.cost.billed_to, billed_to("claude-code"));
        assert_eq!((v.cost.tokens_in, v.cost.cache_read, v.cost.tokens_out), (100_000, 20_000, 3_456));
        assert!((v.cost.usd_list_equivalent - 0.8421).abs() < 1e-9);
        assert_eq!(v.model, "claude-code/sonnet");
        let v = outcome(false).verdict(&prov());
        assert_eq!((v.outcome.as_str(), v.exit_code), ("not_verified", EXIT_NOT_VERIFIED));
        let none = Outcome { patch: None, ..outcome(false) };
        assert_eq!(none.verdict(&prov()).outcome.as_str(), "no_change");
        let api = ProviderPick { kind: "anthropic".into(), model: "claude-sonnet-5-5".into(), source: "ANTHROPIC_API_KEY".into() };
        assert_eq!(outcome(true).verdict(&api).cost.billed_to, "api");
        assert!(!outcome(true).receipt(&api, None).contains("billed to your"));
    }

    #[tokio::test]
    async fn publish_opens_pr_and_comments() {
        if std::env::var_os("THRONG_IN_SANDBOX").is_some() {
            eprintln!("skipped: nested inside a throng sandbox, where Git for Windows cannot create its named objects (git push/clone of local repos)");
            return;
        }
        let m = Mock::default();
        let api = serve(m.clone()).await;
        let (_t, ws, remote) = fixture();
        let gh = Gh::new(&api, "tok", "o/r");
        let git = Git::new(&ws, remote.to_str().unwrap(), "https://github.com", Some("tok"));
        let Plan::Run(task) = derive("issue_comment", &comment_event("/throng", false), &cfg()) else { panic!() };
        let branch = branch_name(&task, None);
        let p = publish(&gh, &git, &task, &outcome(true), "main", &branch, &prov(), Some("https://github.com/o/r/actions/runs/1"), "https://github.com/o/r").await.unwrap();
        assert_eq!(p.pr_number, Some(8));
        assert!(p.pr_created);
        assert_eq!(p.branch.as_deref(), Some("throng/7-parser-drops-the-last-token"));
        // The branch reached the remote with the verified commit.
        let pushed = run_git(&remote, &["rev-parse", "refs/heads/throng/7-parser-drops-the-last-token"]);
        assert_eq!(Some(pushed), p.commit);
        let prs = m.find("POST", "/repos/o/r/pulls");
        assert_eq!(prs.len(), 1);
        assert_eq!(prs[0]["head"], "throng/7-parser-drops-the-last-token");
        assert_eq!(prs[0]["base"], "main");
        let body = prs[0]["body"].as_str().unwrap();
        assert!(body.starts_with("Closes #7."), "{body}");
        assert!(body.contains("Verified: 2 units ok, 41 tests passed"));
        // The verification receipt: tests, gate, false "done"s caught, models, cost, link.
        assert!(body.contains("### Verification receipt"), "{body}");
        assert!(body.contains("| Tests | 41 of 41 passed, 2 unit(s) |"), "{body}");
        assert!(body.contains("| Gate | test, secrets ok |"), "{body}");
        assert!(body.contains("| Workers | 3 started, 2 verified; false \"done\" caught: 1 of 3 |"), "{body}");
        assert!(body.contains("claude-code/haiku, then claude-code/sonnet"), "{body}");
        let plan = plan_note(billed_to("claude-code")).map(|n| format!(" {n}")).unwrap_or_default();
        assert!(body.contains(&format!("| Cost | $0.84{plan}, 123,456 tokens, 6m 12s |")), "{body}");
        assert!(body.contains("| Verdict | `verified_change` (exit 0) |"), "{body}");
        assert!(body.contains("| Run log | https://github.com/o/r/actions/runs/1 |"), "{body}");
        assert!(body.contains("Verified by [throng](https://github.com/Mattbusel/throng)"), "{body}");
        assert!(body.contains("[![verified by throng: 41/41 tests](https://img.shields.io/badge/verified%20by%20throng-41%2F41%20tests-2ea44f)](https://github.com/Mattbusel/throng)"), "{body}");
        let comments = m.find("POST", "/repos/o/r/issues/7/comments");
        assert_eq!(comments.len(), 1);
        assert!(comments[0]["body"].as_str().unwrap().starts_with("Opened #8 with a verified change."));
        // Every call carried the token.
        assert!(m.calls().iter().all(|c| c.3.as_deref() == Some("Bearer tok")));
    }

    #[tokio::test]
    async fn publish_updates_existing_pr() {
        if std::env::var_os("THRONG_IN_SANDBOX").is_some() {
            eprintln!("skipped: nested inside a throng sandbox, where Git for Windows cannot create its named objects (git push/clone of local repos)");
            return;
        }
        let m = Mock::default();
        *m.existing_pr.lock() = true;
        let api = serve(m.clone()).await;
        let (_t, ws, remote) = fixture();
        let gh = Gh::new(&api, "tok", "o/r");
        let git = Git::new(&ws, remote.to_str().unwrap(), "https://github.com", None);
        let Plan::Run(task) = derive("issue_comment", &comment_event("/throng", false), &cfg()) else { panic!() };
        let branch = branch_name(&task, None);
        // An older run's branch is already on the remote: it gets replaced.
        run_git(&ws, &["push", "-q", remote.to_str().unwrap(), &format!("main:refs/heads/{branch}")]);
        let p = publish(&gh, &git, &task, &outcome(true), "main", &branch, &prov(), None, "https://github.com/o/r").await.unwrap();
        assert!(!p.pr_created);
        assert_eq!(p.pr_number, Some(8));
        assert!(m.find("POST", "/repos/o/r/pulls").is_empty());
        assert_eq!(m.find("PATCH", "/repos/o/r/pulls/8").len(), 1);
        assert!(m.find("POST", "/repos/o/r/issues/7/comments")[0]["body"].as_str().unwrap().starts_with("Updated #8"));
        assert_eq!(run_git(&remote, &["rev-parse", &format!("refs/heads/{branch}")]), run_git(&ws, &["rev-parse", "throng/swarm-1"]));
    }

    #[tokio::test]
    async fn publish_without_pr_permission_links_compare() {
        if std::env::var_os("THRONG_IN_SANDBOX").is_some() {
            eprintln!("skipped: nested inside a throng sandbox, where Git for Windows cannot create its named objects (git push/clone of local repos)");
            return;
        }
        let m = Mock::default();
        *m.deny_pr.lock() = true;
        let api = serve(m.clone()).await;
        let (_t, ws, remote) = fixture();
        let gh = Gh::new(&api, "tok", "o/r");
        let git = Git::new(&ws, remote.to_str().unwrap(), "https://github.com", None);
        let Plan::Run(task) = derive("issue_comment", &comment_event("/throng", false), &cfg()) else { panic!() };
        let branch = branch_name(&task, None);
        let p = publish(&gh, &git, &task, &outcome(true), "main", &branch, &prov(), None, "https://github.com/o/r").await.unwrap();
        assert_eq!(p.pr_number, None);
        assert_eq!(p.pr_url.as_deref(), Some("https://github.com/o/r/compare/main...throng/7-parser-drops-the-last-token?expand=1"));
        let c = m.find("POST", "/repos/o/r/issues/7/comments");
        assert!(c[0]["body"].as_str().unwrap().contains("Allow GitHub Actions to create and approve pull requests"));
        // The branch was still pushed.
        run_git(&remote, &["rev-parse", &format!("refs/heads/{branch}")]);
    }

    #[tokio::test]
    async fn publish_not_verified_only_comments() {
        if std::env::var_os("THRONG_IN_SANDBOX").is_some() {
            eprintln!("skipped: nested inside a throng sandbox, where Git for Windows cannot create its named objects (git push/clone of local repos)");
            return;
        }
        let m = Mock::default();
        let api = serve(m.clone()).await;
        let (_t, ws, remote) = fixture();
        let gh = Gh::new(&api, "tok", "o/r");
        let git = Git::new(&ws, remote.to_str().unwrap(), "https://github.com", None);
        let Plan::Run(task) = derive("issue_comment", &comment_event("/throng", false), &cfg()) else { panic!() };
        let p = publish(&gh, &git, &task, &outcome(false), "main", "throng/7-x", &prov(), None, "https://github.com/o/r").await.unwrap();
        assert_eq!(p.pr_number, None);
        assert!(m.find("POST", "/repos/o/r/pulls").is_empty());
        let c = m.find("POST", "/repos/o/r/issues/7/comments");
        assert!(c[0]["body"].as_str().unwrap().starts_with("No change passed your build and tests"));
        assert!(run_git(&remote, &["branch", "--list", "throng/*"]).is_empty());
    }

    #[tokio::test]
    async fn autofix_pushes_to_pr_branch_and_review_posts_diff() {
        if std::env::var_os("THRONG_IN_SANDBOX").is_some() {
            eprintln!("skipped: nested inside a throng sandbox, where Git for Windows cannot create its named objects (git push/clone of local repos)");
            return;
        }
        let m = Mock::default();
        let api = serve(m.clone()).await;
        let (_t, ws, remote) = fixture();
        let gh = Gh::new(&api, "tok", "o/r");
        let git_ = Git::new(&ws, remote.to_str().unwrap(), "https://github.com", None);
        // The PR branch is main's commit; the fix is a fast-forward of it.
        run_git(&ws, &["push", "-q", remote.to_str().unwrap(), "main:refs/heads/feat/x"]);
        let mut c = cfg();
        c.autofix = true;
        c.review = true;
        let ev = json!({"action": "completed", "workflow_run": {"id": 1, "name": "CI", "conclusion": "failure", "head_branch": "feat/x", "pull_requests": [{"number": 12}], "head_commit": {"message": "x"}}});
        let Plan::Run(task) = derive("workflow_run", &ev, &c) else { panic!() };
        let p = publish(&gh, &git_, &task, &outcome(true), "main", "unused", &prov(), None, "https://github.com/o/r").await.unwrap();
        assert_eq!(p.branch.as_deref(), Some("feat/x"));
        assert_eq!(run_git(&remote, &["rev-parse", "refs/heads/feat/x"]), run_git(&ws, &["rev-parse", "throng/swarm-1"]));
        assert!(m.find("POST", "/repos/o/r/issues/12/comments")[0]["body"].as_str().unwrap().contains("the failing checks now pass"));
        // Review: one review with the diff, nothing pushed.
        let ev = json!({"action": "opened", "pull_request": {"number": 9, "title": "Speed up", "body": "", "draft": false}});
        let Plan::Run(task) = derive("pull_request", &ev, &c) else { panic!() };
        let p = publish(&gh, &git_, &task, &outcome(true), "main", "unused", &prov(), None, "https://github.com/o/r").await.unwrap();
        assert!(p.review_url.is_some());
        let r = m.find("POST", "/repos/o/r/pulls/9/reviews");
        assert_eq!(r[0]["event"], "COMMENT");
        assert!(r[0]["body"].as_str().unwrap().contains("```diff\n--- a/lib.rs"));
    }

    #[test]
    fn checkout_remote_branch_and_pull_ref() {
        if std::env::var_os("THRONG_IN_SANDBOX").is_some() {
            eprintln!("skipped: nested inside a throng sandbox, where Git for Windows cannot create its named objects (git push/clone of local repos)");
            return;
        }
        let (_t, ws, remote) = fixture();
        let r = remote.to_str().unwrap();
        // A pull request head the way GitHub exposes it, and a feature branch.
        run_git(&ws, &["push", "-q", r, "throng/swarm-1:refs/pull/9/head"]);
        run_git(&ws, &["push", "-q", r, "throng/swarm-1:refs/heads/feat/x"]);
        let g = Git::new(&ws, r, "https://github.com", None);
        g.checkout_remote("refs/pull/9/head", "throng-review-9").unwrap();
        assert_eq!(run_git(&ws, &["rev-parse", "--abbrev-ref", "HEAD"]), "throng-review-9");
        assert_eq!(run_git(&ws, &["rev-parse", "HEAD"]), run_git(&ws, &["rev-parse", "throng/swarm-1"]));
        g.checkout_remote("refs/heads/feat/x", "feat/x").unwrap();
        assert_eq!(run_git(&ws, &["rev-parse", "--abbrev-ref", "HEAD"]), "feat/x");
        assert!(g.checkout_remote("refs/heads/missing", "missing").is_err());
        // The token travels as an extra header for HTTPS remotes only.
        assert!(Git::new(&ws, "https://github.com/o/r.git", "https://github.com", Some("t")).header.is_some());
        assert!(Git::new(&ws, r, "https://github.com", Some("t")).header.is_none());
    }

    #[tokio::test]
    async fn permission_reaction_and_report() {
        let m = Mock::default();
        *m.permission.lock() = "read".into();
        let api = serve(m.clone()).await;
        let gh = Gh::new(&api, "tok", "o/r");
        assert!(!gh.can_write("mallory", Some("NONE")).await);
        *m.permission.lock() = "write".into();
        assert!(gh.can_write("alice", None).await);
        // API failure falls back to the association.
        let dead = Gh::new("http://127.0.0.1:9", "tok", "o/r");
        assert!(dead.can_write("x", Some("OWNER")).await);
        assert!(!dead.can_write("x", Some("CONTRIBUTOR")).await);
        gh.react(55, "eyes").await.unwrap();
        assert_eq!(m.find("POST", "/repos/o/r/issues/comments/55/reactions")[0]["content"], "eyes");
        assert_eq!(gh.default_branch().await.unwrap(), "main");
        // Run history: authenticated by the run key alone; no GitHub token header.
        let rec = json!({"repo": "o/r", "verified": true});
        report(&api, "trk_1", &rec).await.unwrap();
        let runs: Vec<_> = m.calls().into_iter().filter(|c| c.1 == "/api/runs").collect();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].3.as_deref(), Some("Bearer trk_1"));
        assert!(runs[0].4.iter().all(|(k, _)| k != "x-github-token"));
        assert!(report(&api, " ", &rec).await.is_err());
        assert_eq!(m.calls().into_iter().filter(|c| c.1 == "/api/runs").count(), 1);
        // The GitHub client sends its token to the API base only.
        assert!(gh.get("https://elsewhere.example/repos/o/r").await.is_err());
        assert!(m.calls().iter().all(|c| !c.1.contains("elsewhere")));
    }

    #[test]
    fn report_needs_a_run_key() {
        let t = tempfile::tempdir().unwrap();
        let base = [("GITHUB_REPOSITORY", "o/r"), ("GITHUB_TOKEN", "ghs_1"), ("GITHUB_WORKSPACE", t.path().to_str().unwrap())];
        let ctx = |extra: &[(&str, &str)], args: CiArgs| {
            let mut pairs: Vec<(&str, &str)> = base.to_vec();
            pairs.extend_from_slice(extra);
            Ctx::from(&args, &env_of(&pairs)).unwrap()
        };
        // Default config, a GitHub token, no run key: nothing is reported.
        let c = ctx(&[], CiArgs::default());
        assert!(c.cfg.report);
        assert!(!c.report);
        assert_eq!(c.run_key, None);
        assert!(!ctx(&[("THRONG_RUN_KEY", "  ")], CiArgs::default()).report);
        // A run key turns it on; the switches still turn it off.
        let c = ctx(&[("THRONG_RUN_KEY", "trk_9")], CiArgs::default());
        assert!(c.report);
        assert_eq!(c.run_key.as_deref(), Some("trk_9"));
        assert!(!ctx(&[("THRONG_RUN_KEY", "trk_9"), ("THRONG_NO_REPORT", "1")], CiArgs::default()).report);
        assert!(!ctx(&[("THRONG_RUN_KEY", "trk_9")], CiArgs { no_report: true, ..Default::default() }).report);
        std::fs::create_dir_all(t.path().join(".github")).unwrap();
        std::fs::write(t.path().join(".github/throng.toml"), "report = false\n").unwrap();
        assert!(!ctx(&[("THRONG_RUN_KEY", "trk_9")], CiArgs { config: PathBuf::from(".github/throng.toml"), ..Default::default() }).report);
    }

    #[test]
    fn ctx_reads_env_and_dry_run_plan() {
        let t = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(t.path().join(".github")).unwrap();
        std::fs::write(t.path().join(".github/throng.toml"), "agents = 5\nreport = false\n").unwrap();
        let ev = t.path().join("event.json");
        std::fs::write(&ev, comment_event("/throng go", false).to_string()).unwrap();
        let env = env_of(&[
            ("GITHUB_EVENT_NAME", "issue_comment"),
            ("GITHUB_EVENT_PATH", ev.to_str().unwrap()),
            ("GITHUB_REPOSITORY", "o/r"),
            ("GITHUB_WORKSPACE", t.path().to_str().unwrap()),
            ("GITHUB_TOKEN", "ghs_1"),
            ("GITHUB_RUN_ID", "77"),
        ]);
        let ctx = Ctx::from(&CiArgs { config: PathBuf::from(".github/throng.toml"), ..Default::default() }, &env).unwrap();
        assert_eq!(ctx.repo, "o/r");
        assert_eq!(ctx.cfg.agents, 5);
        assert!(!ctx.report);
        assert_eq!(ctx.token.as_deref(), Some("ghs_1"));
        assert_eq!(ctx.api, "https://api.github.com");
        assert_eq!(ctx.remote(), "https://github.com/o/r.git");
        assert_eq!(ctx.run_url().as_deref(), Some("https://github.com/o/r/actions/runs/77"));
        let Plan::Run(task) = ctx.plan(None) else { panic!() };
        assert!(task.goal.starts_with("go"));
        let Plan::Run(task) = ctx.plan(Some("override")) else { panic!() };
        assert_eq!(task.goal, "override");
        // No event at all, but a goal: still a run.
        let ctx = Ctx::from(&CiArgs::default(), &env_of(&[])).unwrap();
        assert!(matches!(ctx.plan(None), Plan::Skip(_)));
        assert!(matches!(ctx.plan(Some("do it")), Plan::Run(_)));
    }

    #[tokio::test]
    async fn dry_run_makes_no_calls() {
        let t = tempfile::tempdir().unwrap();
        let ev = t.path().join("event.json");
        std::fs::write(&ev, comment_event("/throng go", false).to_string()).unwrap();
        let args = CiArgs {
            event_path: Some(ev),
            event_name: Some("issue_comment".into()),
            repository: Some("o/r".into()),
            workspace: Some(t.path().to_path_buf()),
            config: PathBuf::from(".github/throng.toml"),
            dry_run: true,
            api_url: Some("http://127.0.0.1:9".into()),
            ..Default::default()
        };
        assert_eq!(run(args, Some(t.path().join("data"))).await.unwrap(), EXIT_VERIFIED);
    }
}
