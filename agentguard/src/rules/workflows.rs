//! AG1xx: risky AI-agent GitHub Actions workflows and composite actions.

use crate::finding::{Finding, Severity};
use crate::rules::paths;
use crate::scan::ScanContext;
use crate::text::{find_line_from, find_line_where};
use regex::Regex;
use serde_yaml::{Mapping, Value};
use std::collections::BTreeSet;
use std::sync::LazyLock;

/// Known AI agent actions: (substring of `owner/repo[/path]`, display name).
/// Matching is case-insensitive on the part before `@`.
pub const AGENT_ACTIONS: &[(&str, &str)] = &[
    ("anthropics/claude-code-action", "Claude Code"),
    ("anthropics/claude-code-base-action", "Claude Code"),
    ("openai/codex-action", "OpenAI Codex"),
    ("google-github-actions/run-gemini-cli", "Gemini CLI"),
    ("google-gemini/gemini-cli-action", "Gemini CLI"),
    ("sst/opencode", "opencode"),
    ("opencode", "opencode"),
    ("aider", "Aider"),
    ("cursor-agent", "Cursor agent"),
    ("cursor/", "Cursor agent"),
    ("claude-code", "Claude Code"),
    ("codex-action", "OpenAI Codex"),
    ("gemini-cli", "Gemini CLI"),
];

/// Agent CLIs recognised inside `run:` scripts.
pub const AGENT_CLIS: &[&str] = &[
    "claude",
    "codex",
    "gemini",
    "aider",
    "cursor-agent",
    "opencode",
];

/// Triggers whose event payload is controlled by people without write access.
pub const UNTRUSTED_TRIGGERS: &[&str] = &[
    "pull_request_target",
    "issue_comment",
    "issues",
    "pull_request_review_comment",
    "pull_request_review",
    "discussion",
    "discussion_comment",
];

static RUN_AGENT_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"(?:^|[\s;&|(/`])({})(?:\s|$|;)",
        AGENT_CLIS.join("|").replace('-', r"\-")
    ))
    .unwrap()
});
static EXPR_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\$\{\{([^}]*)\}\}").unwrap());
static UNTRUSTED_EXPR_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"github\.event\.(?:issue\.(?:title|body)|pull_request\.(?:title|body|head\.ref|head\.label)",
        r"|comment\.body|review\.body|review_comment\.body|discussion\.(?:title|body)",
        r"|head_commit\.(?:message|author\.(?:name|email))|commits\b|workflow_run\.head_branch|pages\b)",
        r"|github\.head_ref",
        r"|toJSON\(\s*github\.event(?:\.(?:issue|pull_request|comment|review|discussion))?\s*\)",
    ))
    .unwrap()
});
static SECRET_EXPR_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"\$\{\{[^}]*secrets(?:\.([A-Za-z0-9_\-]+)|\[\s*'([^']+)'\s*\])[^}]*\}\}"#).unwrap()
});
static DANGER_FLAG_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"--dangerously-skip-permissions|--dangerously-bypass-approvals-and-sandbox|--yolo\b",
        r"|bypassPermissions|--full-auto\b|danger-full-access|--approval-mode[=\s]+yolo",
        r"|--allow-all-tools\b|--trust-all-tools\b"
    ))
    .unwrap()
});
static ALLOWED_FLAG_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"--allowed[-_]?[Tt]ools[=\s]+("[^"]*"|'[^']*'|\S+)"#).unwrap());
static RUN_PR_CHECKOUT_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"gh\s+pr\s+checkout|git\s+(?:fetch|checkout|switch|pull)\b[^\n]*",
        r"(?:refs/pull/|pull_request\.head\.|head_ref|workflow_run\.head_)"
    ))
    .unwrap()
});

pub fn check(ctx: &ScanContext) -> Vec<Finding> {
    let mut out = Vec::new();
    for rel in &ctx.files {
        let is_wf = paths::is_workflow(rel);
        let is_action = paths::is_action_file(rel);
        if !is_wf && !is_action {
            continue;
        }
        let Some(text) = ctx.read(rel) else { continue };
        if is_wf {
            out.extend(check_workflow(rel, &text));
        } else {
            out.extend(check_composite_action(rel, &text));
        }
    }
    out
}

/// A parsed step with the bits the rules need.
struct Step<'a> {
    line: usize,
    uses: Option<String>,
    run: Option<String>,
    with: Vec<(String, String)>,
    env: Vec<(String, String)>,
    agent: Option<&'static str>,
    #[allow(dead_code)]
    raw: &'a Mapping,
}

struct Job<'a> {
    name: String,
    line: usize,
    steps: Vec<Step<'a>>,
    gated: bool,
    permissions: Option<&'a Value>,
    env: Vec<(String, String)>,
}

fn scalar(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::Null => String::new(),
        other => serde_yaml::to_string(other).unwrap_or_default(),
    }
}

fn get<'a>(m: &'a Mapping, k: &str) -> Option<&'a Value> {
    m.get(Value::String(k.to_string()))
}

fn pairs(v: Option<&Value>) -> Vec<(String, String)> {
    match v {
        Some(Value::Mapping(m)) => m.iter().map(|(k, v)| (scalar(k), scalar(v))).collect(),
        _ => Vec::new(),
    }
}

/// Identify an AI agent from a `uses:` reference.
pub fn agent_from_uses(uses: &str) -> Option<&'static str> {
    let target = uses.split('@').next().unwrap_or(uses).to_ascii_lowercase();
    if target.starts_with("./") || target.starts_with("docker://") {
        return None;
    }
    AGENT_ACTIONS
        .iter()
        .find(|(pat, _)| target.contains(pat))
        .map(|(_, n)| *n)
}

/// Identify an agent CLI invoked by a `run:` script.
pub fn agent_from_run(run: &str) -> Option<&'static str> {
    for line in run.lines() {
        let t = line.trim_start();
        if t.starts_with('#') {
            continue;
        }
        if let Some(c) = RUN_AGENT_RE.captures(line) {
            let cli = c.get(1).unwrap().as_str();
            return AGENT_CLIS.iter().find(|a| **a == cli).copied();
        }
    }
    None
}

fn parse_steps<'a>(seq: Option<&'a Value>, text: &str, from: usize) -> Vec<Step<'a>> {
    let mut steps = Vec::new();
    let Some(Value::Sequence(seq)) = seq else {
        return steps;
    };
    let mut cursor = find_line_from(text, from, "steps:").unwrap_or(from);
    for item in seq {
        let Value::Mapping(m) = item else { continue };
        let uses = get(m, "uses").map(scalar);
        let run = get(m, "run").map(scalar);
        let name = get(m, "name").map(scalar);
        let mut found = Vec::new();
        for needle in [
            uses.clone(),
            name.clone(),
            run.as_ref().and_then(|r| {
                r.lines()
                    .map(str::trim)
                    .find(|l| !l.is_empty())
                    .map(String::from)
            }),
        ]
        .into_iter()
        .flatten()
        {
            if let Some(l) = find_line_from(text, cursor, &needle) {
                found.push(l);
            }
        }
        let line = found.iter().copied().min().unwrap_or(cursor);
        cursor = found.iter().copied().max().map(|l| l + 1).unwrap_or(cursor);
        let agent = uses
            .as_deref()
            .and_then(agent_from_uses)
            .or_else(|| run.as_deref().and_then(agent_from_run));
        steps.push(Step {
            line,
            uses,
            run,
            with: pairs(get(m, "with")),
            env: pairs(get(m, "env")),
            agent,
            raw: m,
        });
    }
    steps
}

fn triggers(doc: &Mapping) -> BTreeSet<String> {
    let on = get(doc, "on").or_else(|| doc.get(Value::Bool(true)));
    let mut set = BTreeSet::new();
    match on {
        Some(Value::String(s)) => {
            set.insert(s.clone());
        }
        Some(Value::Sequence(v)) => set.extend(v.iter().map(scalar)),
        Some(Value::Mapping(m)) => set.extend(m.keys().map(scalar)),
        _ => {}
    }
    set
}

fn is_gate(cond: &str) -> bool {
    [
        "author_association",
        "github.actor",
        "triggering_actor",
        "sender.login",
    ]
    .iter()
    .any(|g| cond.contains(g))
}

/// Agent actions that refuse to run for users without write access unless
/// explicitly configured otherwise. Treated like an actor gate.
fn has_builtin_actor_check(step: &Step) -> bool {
    let Some(u) = step.uses.as_deref() else {
        return false;
    };
    let target = u.split('@').next().unwrap_or(u).to_ascii_lowercase();
    let checks = target == "anthropics/claude-code-action"
        || target == "anthropics/claude-code-action/base-action";
    checks
        && !step
            .with
            .iter()
            .any(|(k, v)| k == "allowed_non_write_users" && !v.trim().is_empty())
}

fn job_line(text: &str, name: &str) -> usize {
    let jobs = find_line_where(text, 1, |l| l.trim_start().starts_with("jobs:")).unwrap_or(1);
    let keys = [
        format!("{name}:"),
        format!("\"{name}\":"),
        format!("'{name}':"),
    ];
    find_line_where(text, jobs, |l| {
        let t = l.trim_start();
        keys.iter().any(|k| t.starts_with(k.as_str()))
    })
    .unwrap_or(jobs)
}

/// Severity helper: errors become warnings when the run is not reachable
/// from untrusted input or when the job is gated to trusted actors.
fn sev(untrusted: bool, gated: bool) -> Severity {
    if untrusted && !gated {
        Severity::Error
    } else {
        Severity::Warning
    }
}

fn untrusted_exprs(s: &str) -> Vec<String> {
    EXPR_RE
        .captures_iter(s)
        .filter(|c| UNTRUSTED_EXPR_RE.is_match(c.get(1).unwrap().as_str()))
        .map(|c| c.get(0).unwrap().as_str().to_string())
        .collect()
}

fn secret_names(s: &str) -> Vec<(String, String)> {
    SECRET_EXPR_RE
        .captures_iter(s)
        .filter_map(|c| {
            let name = c.get(1).or_else(|| c.get(2))?.as_str().to_string();
            Some((name, c.get(0).unwrap().as_str().to_string()))
        })
        .filter(|(n, _)| !n.eq_ignore_ascii_case("GITHUB_TOKEN"))
        .collect()
}

/// Split a tool list on commas/whitespace that are not inside parentheses.
pub fn tokenize_tools(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut depth = 0i32;
    for c in s.chars() {
        match c {
            '(' => {
                depth += 1;
                cur.push(c);
            }
            ')' => {
                depth -= 1;
                cur.push(c);
            }
            ',' | '\n' | ' ' | '\t' if depth <= 0 => {
                if !cur.trim().is_empty() {
                    out.push(cur.trim().to_string());
                }
                cur.clear();
            }
            _ => cur.push(c),
        }
    }
    if !cur.trim().is_empty() {
        out.push(cur.trim().to_string());
    }
    out.into_iter()
        .map(|t| {
            t.trim_matches(|c| c == '"' || c == '\'' || c == '[' || c == ']')
                .to_string()
        })
        .filter(|t| !t.is_empty())
        .collect()
}

/// True for tool-list entries that grant any shell command / any tool.
pub fn is_broad_tool(t: &str) -> bool {
    let compact: String = t.chars().filter(|c| !c.is_whitespace()).collect();
    matches!(
        compact.as_str(),
        "Bash"
            | "Bash(*)"
            | "Bash(*:*)"
            | "Bash(:*)"
            | "Bash(**)"
            | "*"
            | "shell"
            | "run_shell_command"
    )
}

/// Broad-permission problems in one agent step: (needle for line lookup, description).
fn broad_permissions(step: &Step) -> Vec<(String, String)> {
    let mut res: Vec<(String, String)> = Vec::new();
    for (k, v) in &step.with {
        let kl = k.to_ascii_lowercase().replace(['-', '_'], "");
        if kl == "allowedtools" {
            for t in tokenize_tools(v) {
                if is_broad_tool(&t) {
                    res.push((k.clone(), format!("`{k}` grants `{t}`")));
                }
            }
        }
    }
    let mut sources: Vec<&str> = step.with.iter().map(|(_, v)| v.as_str()).collect();
    if let Some(r) = &step.run {
        sources.push(r);
    }
    for src in sources {
        for m in DANGER_FLAG_RE.find_iter(src) {
            res.push((m.as_str().to_string(), format!("uses `{}`", m.as_str())));
        }
        for c in ALLOWED_FLAG_RE.captures_iter(src) {
            let list = c
                .get(1)
                .unwrap()
                .as_str()
                .trim_matches(|c| c == '"' || c == '\'');
            for t in tokenize_tools(list) {
                if is_broad_tool(&t) {
                    res.push(("allowed".into(), format!("`--allowedTools` grants `{t}`")));
                }
            }
        }
    }
    res.sort();
    res.dedup_by(|a, b| a.1 == b.1);
    res
}

fn has_write(perms: Option<&Value>) -> Option<String> {
    match perms {
        None => Some("no `permissions` block (default token permissions apply)".into()),
        Some(Value::String(s)) if s == "write-all" => Some("`permissions: write-all`".into()),
        Some(Value::Mapping(m)) => {
            let w: Vec<String> = m
                .iter()
                // id-token only mints OIDC tokens (used e.g. for app token
                // exchange); it grants no repository write access.
                .filter(|(k, v)| scalar(v) == "write" && scalar(k) != "id-token")
                .map(|(k, _)| format!("{}: write", scalar(k)))
                .collect();
            if w.is_empty() {
                None
            } else {
                Some(format!("`{}`", w.join(", ")))
            }
        }
        _ => None,
    }
}

fn check_workflow(rel: &str, text: &str) -> Vec<Finding> {
    let Ok(Value::Mapping(doc)) = serde_yaml::from_str::<Value>(text) else {
        return Vec::new();
    };
    let trig = triggers(&doc);
    let untrusted_trig: Vec<&str> = UNTRUSTED_TRIGGERS
        .iter()
        .copied()
        .filter(|t| trig.contains(*t))
        .collect();
    let untrusted = !untrusted_trig.is_empty();
    let trig_desc = if untrusted {
        untrusted_trig.join(", ")
    } else {
        String::new()
    };
    let wf_perms = get(&doc, "permissions");
    let wf_env = pairs(get(&doc, "env"));

    let mut jobs = Vec::new();
    if let Some(Value::Mapping(jm)) = get(&doc, "jobs") {
        for (k, v) in jm {
            let Value::Mapping(j) = v else { continue };
            let name = scalar(k);
            let line = job_line(text, &name);
            let gated = get(j, "if").map(scalar).is_some_and(|c| is_gate(&c));
            jobs.push(Job {
                steps: parse_steps(get(j, "steps"), text, line),
                name,
                line,
                gated,
                permissions: get(j, "permissions").or(wf_perms),
                env: pairs(get(j, "env")),
            });
        }
    }

    let mut out = Vec::new();

    // permissions: write-all (AG103)
    if let Some(Value::String(s)) = wf_perms {
        if s == "write-all" {
            let l = find_line_where(text, 1, |l| l.contains("write-all")).unwrap_or(1);
            out.push(Finding::new(
                "AG103",
                if untrusted { Severity::Error } else { Severity::Warning },
                rel,
                l,
                "Workflow grants `permissions: write-all`; every job gets a token that can push code, edit releases and change settings. Grant only the scopes each job needs.",
            ));
        }
    }

    // AG101
    let privileged = trig.contains("pull_request_target") || trig.contains("workflow_run");
    let priv_trig = if trig.contains("pull_request_target") {
        "pull_request_target"
    } else {
        "workflow_run"
    };
    for job in &jobs {
        if let Some(Value::String(s)) = job.permissions {
            if s == "write-all" && !matches!(wf_perms, Some(Value::String(w)) if w == "write-all") {
                let l = find_line_from(text, job.line, "write-all").unwrap_or(job.line);
                out.push(Finding::new(
                    "AG103",
                    if untrusted { Severity::Error } else { Severity::Warning },
                    rel,
                    l,
                    format!("Job `{}` grants `permissions: write-all`; grant only the scopes the job needs.", job.name),
                ));
            }
        }
        if !privileged {
            continue;
        }
        for (i, step) in job.steps.iter().enumerate() {
            let mut hit: Option<(usize, String)> = None;
            if step
                .uses
                .as_deref()
                .is_some_and(|u| u.to_ascii_lowercase().starts_with("actions/checkout"))
            {
                if let Some((_, r)) = step.with.iter().find(|(k, _)| k == "ref") {
                    if is_pr_head_ref(r) {
                        let l = find_line_from(text, step.line, "ref:").unwrap_or(step.line);
                        hit = Some((
                            l,
                            format!("checks out the pull request head (`ref: {}`)", r.trim()),
                        ));
                    }
                }
            }
            if hit.is_none() {
                if let Some(run) = &step.run {
                    if let Some(m) = RUN_PR_CHECKOUT_RE.find(run) {
                        let first = m.as_str().lines().next().unwrap_or("");
                        let l = find_line_from(text, step.line, first).unwrap_or(step.line);
                        hit = Some((
                            l,
                            format!("fetches pull request code in a script (`{}`)", first.trim()),
                        ));
                    }
                }
            }
            if let Some((line, what)) = hit {
                let agent_after = job.steps[i + 1..].iter().find_map(|s| s.agent);
                let msg = match agent_after {
                    Some(a) => format!(
                        "`{priv_trig}` job `{}` {what} and then runs an AI agent ({a}) on it. Text planted in the pull request can steer the agent while it holds repository secrets and a write-capable token. This is the highest-risk agent workflow pattern.",
                        job.name
                    ),
                    None => format!(
                        "`{priv_trig}` job `{}` {what}. Untrusted pull request code then runs with access to repository secrets and a write-capable token.",
                        job.name
                    ),
                };
                out.push(Finding::new("AG101", Severity::Error, rel, line, msg));
            }
        }
    }

    for job in &jobs {
        out.extend(check_steps(
            rel, text, &job.steps, untrusted, job.gated, &trig_desc,
        ));

        // AG103: secrets + write permissions reachable from untrusted input
        if untrusted {
            for step in job.steps.iter().filter(|s| s.agent.is_some()) {
                let mut secrets: Vec<(String, String)> = Vec::new();
                for (_, v) in step
                    .with
                    .iter()
                    .chain(&step.env)
                    .chain(&job.env)
                    .chain(&wf_env)
                {
                    secrets.extend(secret_names(v));
                }
                if secrets.is_empty() {
                    continue;
                }
                let Some(write) = has_write(job.permissions) else {
                    continue;
                };
                let gated = job.gated || has_builtin_actor_check(step);
                let mut names: Vec<String> = secrets.iter().map(|(n, _)| n.clone()).collect();
                names.sort();
                names.dedup();
                let line = find_line_from(text, step.line, &secrets[0].1)
                    .or_else(|| find_line_from(text, job.line, &secrets[0].1))
                    .unwrap_or(step.line);
                let gate_note = if gated {
                    " (the run is limited to trusted actors, which reduces but does not remove the risk: the agent still reads text written by others)"
                } else {
                    ""
                };
                out.push(Finding::new(
                    "AG103",
                    sev(true, gated),
                    rel,
                    line,
                    format!(
                        "Job `{}` runs {} on untrusted `{}` events with secrets ({}) and {}{}. A prompt-injected agent can exfiltrate the secrets or push changes.",
                        job.name,
                        step.agent.unwrap_or("an AI agent"),
                        trig_desc,
                        names.join(", "),
                        write,
                        gate_note
                    ),
                ));
            }
        }
    }
    out
}

fn is_pr_head_ref(r: &str) -> bool {
    [
        "github.event.pull_request.head.sha",
        "github.event.pull_request.head.ref",
        "github.event.pull_request.merge_commit_sha",
        "github.head_ref",
        "refs/pull/",
        "github.event.workflow_run.head_sha",
        "github.event.workflow_run.head_branch",
    ]
    .iter()
    .any(|p| r.contains(p))
}

/// AG102, AG104, AG105 over a list of steps (shared by workflows and
/// composite actions).
fn check_steps(
    rel: &str,
    text: &str,
    steps: &[Step],
    untrusted: bool,
    gated: bool,
    trig_desc: &str,
) -> Vec<Finding> {
    let mut out = Vec::new();
    for step in steps {
        let gated = gated || has_builtin_actor_check(step);
        let mut reported_exprs: BTreeSet<String> = BTreeSet::new();
        if let Some(agent) = step.agent {
            // AG102
            for (needle, what) in broad_permissions(step) {
                let line = find_line_from(text, step.line, &needle).unwrap_or(step.line);
                let ctx_desc = if untrusted {
                    format!(" in a workflow triggered by untrusted `{trig_desc}` events")
                } else {
                    String::new()
                };
                out.push(Finding::new(
                    "AG102",
                    sev(untrusted, gated),
                    rel,
                    line,
                    format!(
                        "{agent} step {what}{ctx_desc}. Any instruction that reaches the agent can run arbitrary commands; scope the tools (e.g. `Bash(npm test)`) instead."
                    ),
                ));
            }
            // AG104: prompt inputs
            for (k, v) in &step.with {
                let kl = k.to_ascii_lowercase();
                if !(kl.contains("prompt") || kl.contains("instructions")) {
                    continue;
                }
                for e in untrusted_exprs(v) {
                    if !reported_exprs.insert(e.clone()) {
                        continue;
                    }
                    let line = find_line_from(text, step.line, &e).unwrap_or(step.line);
                    out.push(Finding::new(
                        "AG104",
                        sev(true, gated),
                        rel,
                        line,
                        format!(
                            "Attacker-controlled `{}` is interpolated into the {agent} `{k}` input. Anyone who can open an issue or comment can inject instructions into the agent; pass the text as data (e.g. have the agent read it via `gh`) and restrict the agent's tools.",
                            e
                        ),
                    ));
                }
            }
            // AG104: run script launching the agent
            if let Some(run) = &step.run {
                if agent_from_run(run).is_some() {
                    for e in untrusted_exprs(run) {
                        if !reported_exprs.insert(e.clone()) {
                            continue;
                        }
                        let line = find_line_from(text, step.line, &e).unwrap_or(step.line);
                        out.push(Finding::new(
                            "AG104",
                            sev(true, gated),
                            rel,
                            line,
                            format!(
                                "Attacker-controlled `{e}` is expanded into a script that launches {agent}. It is both a prompt injection and a shell injection vector; pass it through an environment variable and treat it as untrusted data."
                            ),
                        ));
                    }
                }
            }
        }
        // AG105: classic script injection
        let mut scripts: Vec<&str> = Vec::new();
        if let Some(run) = &step.run {
            scripts.push(run);
        }
        if step
            .uses
            .as_deref()
            .is_some_and(|u| u.to_ascii_lowercase().starts_with("actions/github-script"))
        {
            if let Some((_, s)) = step.with.iter().find(|(k, _)| k == "script") {
                scripts.push(s);
            }
        }
        for s in scripts {
            for e in untrusted_exprs(s) {
                if !reported_exprs.insert(e.clone()) {
                    continue;
                }
                let line = find_line_from(text, step.line, &e).unwrap_or(step.line);
                out.push(Finding::new(
                    "AG105",
                    Severity::Warning,
                    rel,
                    line,
                    format!(
                        "Attacker-controlled `{e}` is expanded directly into a script. Move it into an `env:` variable and reference it as \"$VAR\" so it cannot inject commands."
                    ),
                ));
            }
        }
    }
    out
}

fn check_composite_action(rel: &str, text: &str) -> Vec<Finding> {
    let Ok(Value::Mapping(doc)) = serde_yaml::from_str::<Value>(text) else {
        return Vec::new();
    };
    let Some(Value::Mapping(runs)) = get(&doc, "runs") else {
        return Vec::new();
    };
    if get(runs, "using").map(scalar).as_deref() != Some("composite") {
        return Vec::new();
    }
    let start = find_line_where(text, 1, |l| l.trim_start().starts_with("runs:")).unwrap_or(1);
    let steps = parse_steps(get(runs, "steps"), text, start);
    check_steps(rel, text, &steps, false, false, "")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(fs: &[Finding]) -> Vec<(&'static str, Severity)> {
        fs.iter().map(|f| (f.rule_id, f.severity)).collect()
    }

    fn has(fs: &[Finding], id: &str, sev: Severity) -> bool {
        fs.iter().any(|f| f.rule_id == id && f.severity == sev)
    }

    #[test]
    fn agent_detection() {
        assert_eq!(
            agent_from_uses("anthropics/claude-code-action@v1"),
            Some("Claude Code")
        );
        assert_eq!(
            agent_from_uses("openai/codex-action@main"),
            Some("OpenAI Codex")
        );
        assert_eq!(agent_from_uses("actions/checkout@v4"), None);
        assert_eq!(agent_from_run("claude -p \"fix it\""), Some("claude"));
        assert_eq!(agent_from_run("npx @openai/codex exec x"), Some("codex"));
        assert_eq!(agent_from_run("npm i -g @anthropic-ai/claude-code"), None);
        assert_eq!(agent_from_run("# claude later\necho hi"), None);
    }

    #[test]
    fn tool_tokens() {
        assert_eq!(
            tokenize_tools("Bash(git diff:*),Read Edit"),
            vec!["Bash(git diff:*)", "Read", "Edit"]
        );
        assert!(is_broad_tool("Bash"));
        assert!(is_broad_tool("Bash( * )"));
        assert!(!is_broad_tool("Bash(npm test)"));
    }

    const PRT: &str = r#"
on:
  pull_request_target:
    types: [opened]
jobs:
  review:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
        with:
          ref: ${{ github.event.pull_request.head.sha }}
      - uses: anthropics/claude-code-action@v1
        with:
          anthropic_api_key: ${{ secrets.ANTHROPIC_API_KEY }}
          allowed_non_write_users: "*"
          allowed_tools: "Bash,Read"
          direct_prompt: |
            Review this PR titled ${{ github.event.pull_request.title }}
      - run: echo "${{ github.event.pull_request.body }}"
"#;

    #[test]
    fn vulnerable_prt_workflow() {
        let f = check_workflow("w.yml", PRT);
        assert!(has(&f, "AG101", Severity::Error), "{:?}", ids(&f));
        let ag101 = f.iter().find(|x| x.rule_id == "AG101").unwrap();
        assert!(ag101.message.contains("then runs an AI agent"));
        assert_eq!(ag101.line, 11);
        assert!(has(&f, "AG102", Severity::Error));
        assert!(has(&f, "AG103", Severity::Error));
        assert!(has(&f, "AG104", Severity::Error));
        let ag104 = f.iter().find(|x| x.rule_id == "AG104").unwrap();
        assert_eq!(ag104.line, 18);
        assert!(has(&f, "AG105", Severity::Warning));
        assert_eq!(f.iter().find(|x| x.rule_id == "AG105").unwrap().line, 19);

        // Without allowed_non_write_users, claude-code-action only runs for
        // users with write access: AG102-AG104 drop to warnings, AG101 stays.
        let builtin = PRT.replace("          allowed_non_write_users: \"*\"\n", "");
        let f = check_workflow("w.yml", &builtin);
        assert!(has(&f, "AG101", Severity::Error));
        for id in ["AG102", "AG103", "AG104"] {
            assert!(has(&f, id, Severity::Warning), "{id}");
            assert!(!has(&f, id, Severity::Error), "{id}");
        }
    }

    #[test]
    fn safe_workflow_is_clean() {
        let wf = r#"
on:
  pull_request:
permissions:
  contents: read
jobs:
  test:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - uses: anthropics/claude-code-action@v1
        with:
          anthropic_api_key: ${{ secrets.ANTHROPIC_API_KEY }}
          allowed_tools: "Bash(npm test),Read"
          prompt: "Review the diff"
      - env:
          TITLE: ${{ github.event.pull_request.title }}
        run: echo "$TITLE"
"#;
        let f = check_workflow("w.yml", wf);
        assert!(f.is_empty(), "{:?}", ids(&f));
    }

    #[test]
    fn broad_tools_trusted_trigger_is_warning() {
        let wf = r#"
on: push
permissions: {}
jobs:
  a:
    runs-on: ubuntu-latest
    steps:
      - run: claude -p "do it" --dangerously-skip-permissions
"#;
        let f = check_workflow("w.yml", wf);
        assert_eq!(ids(&f), vec![("AG102", Severity::Warning)]);
    }

    #[test]
    fn claude_args_allowed_tools() {
        let wf = r#"
on: issue_comment
jobs:
  a:
    permissions:
      contents: read
    runs-on: ubuntu-latest
    steps:
      - uses: openai/codex-action@v1
        with:
          codex_args: --allowedTools "Bash(*),Read" --model x
"#;
        let f = check_workflow("w.yml", wf);
        assert_eq!(ids(&f), vec![("AG102", Severity::Error)]);
        assert_eq!(f[0].line, 11);
    }

    #[test]
    fn ag103_variants() {
        let wf = r#"
on:
  issues:
    types: [opened]
permissions: write-all
jobs:
  triage:
    runs-on: ubuntu-latest
    steps:
      - uses: openai/codex-action@v1
        with:
          openai_api_key: ${{ secrets.OPENAI_API_KEY }}
          prompt: Triage the new issue using gh.
"#;
        let f = check_workflow("w.yml", wf);
        assert_eq!(
            f.iter().filter(|x| x.rule_id == "AG103").count(),
            2,
            "{:?}",
            ids(&f)
        );
        // read-only permissions: no AG103
        let ro = wf.replace("permissions: write-all", "permissions:\n  issues: read");
        assert!(check_workflow("w.yml", &ro).is_empty());
        // only GITHUB_TOKEN: no AG103
        let gt = wf
            .replace("permissions: write-all\n", "")
            .replace("secrets.OPENAI_API_KEY", "secrets.GITHUB_TOKEN");
        assert!(check_workflow("w.yml", &gt).is_empty());
    }

    #[test]
    fn gate_downgrades() {
        let wf = r#"
on: issue_comment
jobs:
  a:
    if: github.event.comment.author_association == 'OWNER'
    runs-on: ubuntu-latest
    steps:
      - uses: anthropics/claude-code-action@v1
        with:
          anthropic_api_key: ${{ secrets.ANTHROPIC_API_KEY }}
"#;
        let f = check_workflow("w.yml", wf);
        assert_eq!(ids(&f), vec![("AG103", Severity::Warning)]);
    }

    #[test]
    fn workflow_run_head_checkout_without_agent() {
        let wf = r#"
on:
  workflow_run:
    workflows: [ci]
jobs:
  a:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
        with:
          ref: ${{ github.event.workflow_run.head_sha }}
      - run: gh pr checkout 1
"#;
        let f = check_workflow("w.yml", wf);
        assert_eq!(f.iter().filter(|x| x.rule_id == "AG101").count(), 2);
        assert!(!f[0].message.contains("AI agent"));
    }

    #[test]
    fn composite_action() {
        let a = r#"
name: x
runs:
  using: composite
  steps:
    - shell: bash
      run: claude -p "summarize ${{ github.event.issue.body }}" --yolo
"#;
        let f = check_composite_action("action.yml", a);
        let mut got = ids(&f);
        got.sort();
        assert_eq!(
            got,
            vec![("AG102", Severity::Warning), ("AG104", Severity::Error)]
        );
        assert!(
            check_composite_action("action.yml", "runs:\n  using: node20\n  main: x.js\n")
                .is_empty()
        );
    }
}
