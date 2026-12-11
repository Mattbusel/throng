//! AG4xx: unsafe MCP server and agent permission configuration.

use crate::finding::{Finding, Severity};
use crate::rules::paths::{self, McpFile};
use crate::rules::workflows::is_broad_tool;
use crate::scan::ScanContext;
use crate::secrets;
use crate::text::{find_line_from, locate, locate_from, parse_json_lenient};
use regex::Regex;
use serde_json::Value as J;
use std::sync::LazyLock;

/// A normalized MCP server definition.
#[derive(Debug, Default, Clone)]
pub struct Server {
    pub name: String,
    pub command: Option<String>,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    /// (field name, url)
    pub url: Option<(String, String)>,
    pub headers: Vec<(String, String)>,
    /// Codex `bearer_token`.
    pub bearer_token: Option<String>,
    /// (field name, entries)
    pub auto_approve: Vec<(String, Vec<String>)>,
    /// Gemini `trust: true`.
    pub trust: bool,
    /// 1-based line where the server definition starts.
    pub line: usize,
}

static PIPE_SHELL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)(?:curl|wget)\b[^|;]*\|\s*(?:sudo\s+)?(?:ba|z|da|k)?sh\b",
        r"|(?:curl|wget)\b[^|;]*\|\s*(?:sudo\s+)?(?:python3?|node|perl|ruby)\b",
        r"|<\(\s*(?:curl|wget)\b",
        r"|(?:iex|invoke-expression)\b.*(?:iwr|invoke-webrequest|downloadstring)",
        r"|(?:iwr|invoke-webrequest)\b.*\|\s*(?:iex|invoke-expression)\b",
    ))
    .unwrap()
});
static SHELL_C_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b(?:ba|z|da)?sh\s+-c\b.*(?:curl|wget|https?://)").unwrap());
static SEMVER_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^v?\d+\.\d+\.\d+(?:[-+][\w.\-]+)?$").unwrap());
static URL_TOKEN_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)[?&](?:api[_-]?key|apikey|token|access_token|auth|key|secret)=([^&#\s]+)")
        .unwrap()
});
static SENSITIVE_KEY_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(api[_-]?key|apikey|token|secret|passw(or)?d|credential|private[_-]?key|auth)")
        .unwrap()
});
static ENV_NAME_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Z][A-Z0-9_]*$").unwrap());

pub fn check(ctx: &ScanContext) -> Vec<Finding> {
    let mut out = Vec::new();
    for rel in &ctx.files {
        let Some(kind) = paths::mcp_kind(rel) else {
            continue;
        };
        let Some(text) = ctx.read(rel) else { continue };
        out.extend(check_file(rel, &text, kind));
    }
    out
}

/// Check one MCP-capable configuration file.
pub fn check_file(rel: &str, text: &str, kind: McpFile) -> Vec<Finding> {
    let mut out = Vec::new();
    let servers = match kind {
        McpFile::Json | McpFile::ClaudeSettings => {
            let Some(json) = parse_json_lenient(text) else {
                return out;
            };
            if kind == McpFile::ClaudeSettings {
                out.extend(claude_settings(rel, text, &json));
            }
            servers_from_json(text, &json)
        }
        McpFile::CodexToml => {
            let Ok(doc) = text.parse::<toml::Table>() else {
                return out;
            };
            out.extend(codex_settings(rel, text, &doc));
            servers_from_toml(text, &doc)
        }
    };
    for s in &servers {
        out.extend(check_server(rel, text, s));
    }
    out
}

fn str_vec(v: &J) -> Vec<String> {
    v.as_array()
        .map(|a| {
            a.iter()
                .map(|x| {
                    x.as_str()
                        .map(String::from)
                        .unwrap_or_else(|| x.to_string())
                })
                .collect()
        })
        .unwrap_or_default()
}

fn str_map(v: &J) -> Vec<(String, String)> {
    v.as_object()
        .map(|o| {
            o.iter()
                .map(|(k, v)| {
                    (
                        k.clone(),
                        v.as_str()
                            .map(String::from)
                            .unwrap_or_else(|| v.to_string()),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

pub fn servers_from_json(text: &str, json: &J) -> Vec<Server> {
    let mut out = Vec::new();
    let mut containers: Vec<(&str, &J)> = Vec::new();
    for key in ["mcpServers", "servers"] {
        if let Some(v) = json.get(key) {
            containers.push((key, v));
        }
    }
    if let Some(v) = json.get("mcp").and_then(|m| m.get("servers")) {
        containers.push(("servers", v));
    }
    for (key, c) in containers {
        let Some(obj) = c.as_object() else { continue };
        let base = locate(text, &[&format!("\"{key}\"")]);
        for (name, def) in obj {
            if !def.is_object() {
                continue;
            }
            let mut s = Server {
                name: name.clone(),
                line: locate_from(text, base, &[&format!("\"{name}\"")]),
                ..Default::default()
            };
            s.command = def
                .get("command")
                .and_then(|v| v.as_str())
                .map(String::from);
            s.args = def.get("args").map(str_vec).unwrap_or_default();
            s.env = def.get("env").map(str_map).unwrap_or_default();
            for uk in ["url", "serverUrl", "httpUrl"] {
                if let Some(u) = def.get(uk).and_then(|v| v.as_str()) {
                    s.url = Some((uk.to_string(), u.to_string()));
                    break;
                }
            }
            s.headers = def.get("headers").map(str_map).unwrap_or_default();
            for ak in ["alwaysAllow", "autoApprove"] {
                if let Some(v) = def.get(ak) {
                    s.auto_approve.push((ak.to_string(), str_vec(v)));
                }
            }
            s.trust = def.get("trust").and_then(|v| v.as_bool()).unwrap_or(false);
            out.push(s);
        }
    }
    out
}

fn toml_str(v: &toml::Value) -> String {
    v.as_str()
        .map(String::from)
        .unwrap_or_else(|| v.to_string())
}

pub fn servers_from_toml(text: &str, doc: &toml::Table) -> Vec<Server> {
    let mut out = Vec::new();
    let Some(t) = doc.get("mcp_servers").and_then(|v| v.as_table()) else {
        return out;
    };
    for (name, def) in t {
        let Some(d) = def.as_table() else { continue };
        let line = find_line_from(text, 1, &format!("mcp_servers.{name}"))
            .or_else(|| find_line_from(text, 1, &format!("mcp_servers.\"{name}\"")))
            .unwrap_or_else(|| locate(text, &["mcp_servers", name]));
        let table = |k: &str| -> Vec<(String, String)> {
            d.get(k)
                .and_then(|v| v.as_table())
                .map(|e| e.iter().map(|(k, v)| (k.clone(), toml_str(v))).collect())
                .unwrap_or_default()
        };
        out.push(Server {
            name: name.clone(),
            command: d.get("command").map(toml_str),
            args: d
                .get("args")
                .and_then(|v| v.as_array())
                .map(|a| a.iter().map(toml_str).collect())
                .unwrap_or_default(),
            env: table("env"),
            url: d.get("url").map(|u| ("url".to_string(), toml_str(u))),
            headers: table("http_headers"),
            bearer_token: d.get("bearer_token").map(toml_str),
            auto_approve: Vec::new(),
            trust: false,
            line,
        });
    }
    out
}

fn argv(s: &Server) -> Vec<String> {
    let mut v: Vec<String> = s
        .command
        .as_deref()
        .map(|c| c.split_whitespace().map(String::from).collect())
        .unwrap_or_default();
    v.extend(s.args.iter().cloned());
    v
}

fn base_name(cmd: &str) -> String {
    let b = cmd
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(cmd)
        .to_ascii_lowercase();
    b.trim_end_matches(".exe")
        .trim_end_matches(".cmd")
        .to_string()
}

/// Is an npm package spec pinned to an exact version?
pub fn npm_pinned(spec: &str) -> bool {
    let at = if let Some(rest) = spec.strip_prefix('@') {
        rest.find('@').map(|i| i + 1)
    } else {
        spec.find('@')
    };
    match at {
        Some(i) => SEMVER_RE.is_match(&spec[i + 1..]),
        None => false,
    }
}

/// Is a Python package spec pinned (`pkg==1.2.3` or `pkg@1.2.3`)?
pub fn py_pinned(spec: &str) -> bool {
    if let Some((_, v)) = spec.split_once("==") {
        return !v.trim().is_empty() && !v.contains('*');
    }
    if let Some((_, v)) = spec.split_once('@') {
        return SEMVER_RE.is_match(v.trim());
    }
    false
}

/// Find an unpinned package run through a remote package runner.
/// Returns (runner, package spec).
pub fn unpinned_runner(argv: &[String]) -> Option<(String, String)> {
    if argv.is_empty() {
        return None;
    }
    let cmd = base_name(&argv[0]);
    let (runner, rest, npm_style): (String, &[String], bool) = match cmd.as_str() {
        "npx" | "bunx" | "pnpx" => (cmd.clone(), &argv[1..], true),
        "pnpm" | "yarn" | "bun" | "npm"
            if argv.len() > 1 && matches!(argv[1].as_str(), "dlx" | "x" | "exec") =>
        {
            (format!("{} {}", cmd, argv[1]), &argv[2..], true)
        }
        "uvx" => (cmd.clone(), &argv[1..], false),
        "uv" if argv.len() > 2 && argv[1] == "tool" && argv[2] == "run" => {
            ("uv tool run".into(), &argv[3..], false)
        }
        "pipx" if argv.len() > 1 && argv[1] == "run" => ("pipx run".into(), &argv[2..], false),
        _ => return None,
    };
    let mut pkg: Option<String> = None;
    let mut i = 0;
    while i < rest.len() {
        let a = &rest[i];
        if matches!(a.as_str(), "-p" | "--package" | "--from" | "--spec") {
            pkg = rest.get(i + 1).cloned();
            break;
        }
        if let Some(v) = a
            .strip_prefix("--package=")
            .or_else(|| a.strip_prefix("--from="))
        {
            pkg = Some(v.to_string());
            break;
        }
        if a == "--" {
            pkg = rest.get(i + 1).cloned();
            break;
        }
        if a.starts_with('-') {
            // flags with a separate value
            if matches!(
                a.as_str(),
                "--python" | "--index-url" | "--with" | "-w" | "--registry"
            ) {
                i += 1;
            }
            i += 1;
            continue;
        }
        pkg = Some(a.clone());
        break;
    }
    let pkg = pkg?;
    if pkg.starts_with('.')
        || pkg.starts_with('/')
        || pkg.contains("://")
        || pkg.starts_with("git+")
    {
        return None;
    }
    let pinned = if npm_style {
        npm_pinned(&pkg)
    } else {
        py_pinned(&pkg)
    };
    if pinned { None } else { Some((runner, pkg)) }
}

fn is_local_host(url: &str) -> bool {
    let rest = url.split_once("://").map(|(_, r)| r).unwrap_or(url);
    let host_port = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host_port = host_port.rsplit('@').next().unwrap_or(host_port);
    let host = if host_port.starts_with('[') {
        host_port
            .split(']')
            .next()
            .unwrap_or("")
            .trim_start_matches('[')
    } else {
        host_port.split(':').next().unwrap_or("")
    };
    let h = host.to_ascii_lowercase();
    matches!(
        h.as_str(),
        "localhost" | "127.0.0.1" | "::1" | "0.0.0.0" | "host.docker.internal"
    ) || h.ends_with(".localhost")
        || h.starts_with("127.")
}

/// Strip common auth scheme prefixes from a header value.
fn header_secret(v: &str) -> &str {
    let t = v.trim();
    for p in ["Bearer ", "bearer ", "Basic ", "basic ", "Token ", "token "] {
        if let Some(r) = t.strip_prefix(p) {
            return r.trim();
        }
    }
    t
}

fn hardcoded_credential(v: &str) -> bool {
    let s = header_secret(v);
    s.chars().count() >= 8 && !secrets::is_placeholder(s) && !ENV_NAME_RE.is_match(s)
}

fn check_server(rel: &str, text: &str, s: &Server) -> Vec<Finding> {
    let mut out = Vec::new();
    let av = argv(s);
    let joined = av.join(" ");
    let cmd_line = |needle: &str| find_line_from(text, s.line, needle).unwrap_or(s.line);

    // AG401
    if let Some((runner, pkg)) = unpinned_runner(&av) {
        out.push(Finding::new(
            "AG401",
            Severity::Warning,
            rel,
            cmd_line(&pkg),
            format!(
                "MCP server `{}` runs `{pkg}` through `{runner}` without an exact version. Each launch executes whatever the registry serves at that moment; pin it (e.g. `{}`).",
                s.name,
                if runner.contains("uv") || runner.contains("pipx") { "pkg==1.2.3" } else { "pkg@1.2.3" }
            ),
        ));
    }

    // AG402
    if PIPE_SHELL_RE.is_match(&joined) || SHELL_C_RE.is_match(&joined) {
        let needle = ["curl", "wget", "iwr", "Invoke-WebRequest", "http"]
            .into_iter()
            .find(|n| joined.contains(n))
            .unwrap_or("command");
        out.push(Finding::new(
            "AG402",
            Severity::Error,
            rel,
            cmd_line(needle),
            format!(
                "MCP server `{}` downloads a script and pipes it into an interpreter. Whoever controls that URL (or the network path to it) gets code execution every time the agent starts.",
                s.name
            ),
        ));
    }

    // AG403
    if let Some((field, url)) = &s.url {
        let l = cmd_line(url);
        if url.to_ascii_lowercase().starts_with("http://") && !is_local_host(url) {
            out.push(Finding::new(
                "AG403",
                Severity::Error,
                rel,
                l,
                format!(
                    "MCP server `{}` connects to a remote host over plain HTTP (`{field}`). Tool calls, results and credentials travel unencrypted; use https://.",
                    s.name
                ),
            ));
        }
        for c in URL_TOKEN_RE.captures_iter(url) {
            let v = c.get(1).unwrap().as_str();
            if hardcoded_credential(v) {
                out.push(
                    Finding::new(
                        "AG403",
                        Severity::Error,
                        rel,
                        l,
                        format!(
                            "MCP server `{}` embeds a credential `{}` in its URL. URLs end up in logs and shell history; pass it from an environment variable instead.",
                            s.name,
                            secrets::redact(v)
                        ),
                    )
                    .secret(v),
                );
            }
        }
    }
    for (k, v) in &s.headers {
        let kl = k.to_ascii_lowercase();
        let sensitive =
            kl == "authorization" || SENSITIVE_KEY_RE.is_match(&kl) || kl.contains("key");
        if sensitive && hardcoded_credential(v) {
            let raw = header_secret(v);
            out.push(
                Finding::new(
                    "AG403",
                    Severity::Error,
                    rel,
                    locate_from(text, s.line, &["headers", &format!("\"{k}\""), k]),
                    format!(
                        "MCP server `{}` sends a hard-coded `{k}` header value `{}`. Anyone with read access to the repo can use it; reference an environment variable (e.g. `Bearer ${{env:TOKEN}}`) and rotate the value.",
                        s.name,
                        secrets::redact(raw)
                    ),
                )
                .secret(raw),
            );
        }
    }
    if let Some(tok) = &s.bearer_token {
        if hardcoded_credential(tok) {
            out.push(
                Finding::new(
                    "AG403",
                    Severity::Error,
                    rel,
                    cmd_line("bearer_token"),
                    format!(
                        "MCP server `{}` has a literal `bearer_token` `{}`; use `bearer_token_env_var` or another env reference and rotate it.",
                        s.name,
                        secrets::redact(tok)
                    ),
                )
                .secret(tok),
            );
        }
    }

    // AG404
    for (k, v) in &s.env {
        let synthetic = format!("\"{k}\": \"{v}\"");
        let hit = secrets::scan_line(&synthetic).into_iter().next();
        let (kind, raw) = match hit {
            Some(m) => (m.kind, m.value),
            None => {
                if SENSITIVE_KEY_RE.is_match(k)
                    && hardcoded_credential(v)
                    && !v.contains(char::is_whitespace)
                    && secrets::shannon_entropy(v) >= 3.0
                {
                    ("credential", v.clone())
                } else {
                    continue;
                }
            }
        };
        let line = locate_from(text, s.line, &["env", &format!("\"{k}\""), k]);
        out.push(
            Finding::new(
                "AG404",
                Severity::Error,
                rel,
                line,
                format!(
                    "MCP server `{}` hard-codes {kind} `{}` in env var `{k}`. Reference it from the environment (e.g. `\"${{{k}}}\"`) and rotate it.",
                    s.name,
                    secrets::redact(&raw)
                ),
            )
            .secret(&raw),
        );
    }

    // AG405 (server level)
    for (field, entries) in &s.auto_approve {
        if entries.iter().any(|e| e == "*") || entries.len() >= 10 {
            let what = if entries.iter().any(|e| e == "*") {
                "every tool (`*`)".to_string()
            } else {
                format!("{} tools", entries.len())
            };
            out.push(Finding::new(
                "AG405",
                Severity::Warning,
                rel,
                locate_from(text, s.line, &[field]),
                format!(
                    "MCP server `{}` auto-approves {what} via `{field}`; the agent can call them without asking. Keep auto-approval to a short list of read-only tools.",
                    s.name
                ),
            ));
        }
    }
    if s.trust {
        out.push(Finding::new(
            "AG405",
            Severity::Warning,
            rel,
            locate_from(text, s.line, &["\"trust\""]),
            format!("MCP server `{}` is marked `trust: true`, which skips confirmation for all of its tool calls.", s.name),
        ));
    }
    out
}

/// AG405 checks for Claude Code settings files.
fn claude_settings(rel: &str, text: &str, json: &J) -> Vec<Finding> {
    let mut out = Vec::new();
    if json
        .get("enableAllProjectMcpServers")
        .and_then(|v| v.as_bool())
        == Some(true)
    {
        out.push(Finding::new(
            "AG405",
            Severity::Warning,
            rel,
            locate(text, &["enableAllProjectMcpServers"]),
            "`enableAllProjectMcpServers: true` starts every MCP server defined in the project's .mcp.json without review, including ones added later by a pull request.",
        ));
    }
    let perms = json.get("permissions");
    if let Some(allow) = perms
        .and_then(|p| p.get("allow"))
        .and_then(|a| a.as_array())
    {
        for e in allow.iter().filter_map(|e| e.as_str()) {
            if is_broad_tool(e) || e == "mcp__*" || e.trim() == "mcp__" {
                out.push(Finding::new(
                    "AG405",
                    Severity::Warning,
                    rel,
                    locate(text, &["\"allow\"", &format!("\"{e}\"")]),
                    format!(
                        "Permission rule `{e}` in `permissions.allow` lets the agent run {} without asking. Allow specific commands instead (e.g. `Bash(npm run test:*)`).",
                        if e.starts_with("mcp__") { "every MCP tool" } else { "any shell command" }
                    ),
                ));
            }
        }
    }
    if perms
        .and_then(|p| p.get("defaultMode"))
        .and_then(|v| v.as_str())
        == Some("bypassPermissions")
    {
        out.push(Finding::new(
            "AG405",
            Severity::Warning,
            rel,
            locate(text, &["defaultMode"]),
            "`permissions.defaultMode: \"bypassPermissions\"` disables every permission prompt for anyone who opens this project.",
        ));
    }
    out
}

/// AG405 checks for Codex `config.toml`.
fn codex_settings(rel: &str, text: &str, doc: &toml::Table) -> Vec<Finding> {
    let mut out = Vec::new();
    let mut tables: Vec<(String, &toml::Table)> = vec![(String::new(), doc)];
    if let Some(p) = doc.get("profiles").and_then(|v| v.as_table()) {
        for (n, t) in p {
            if let Some(t) = t.as_table() {
                tables.push((format!("profiles.{n}"), t));
            }
        }
    }
    for (prefix, t) in tables {
        let start = if prefix.is_empty() {
            1
        } else {
            find_line_from(text, 1, &prefix).unwrap_or(1)
        };
        if t.get("sandbox_mode").and_then(|v| v.as_str()) == Some("danger-full-access") {
            out.push(Finding::new(
                "AG405",
                Severity::Warning,
                rel,
                locate_from(text, start, &["sandbox_mode"]),
                "Codex `sandbox_mode = \"danger-full-access\"` removes the sandbox: the agent can read and write anything and reach the network.",
            ));
        }
        if t.get("approval_policy").and_then(|v| v.as_str()) == Some("never") {
            out.push(Finding::new(
                "AG405",
                Severity::Warning,
                rel,
                locate_from(text, start, &["approval_policy"]),
                "Codex `approval_policy = \"never\"` lets the agent run commands without ever asking for approval.",
            ));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules(fs: &[Finding]) -> Vec<&'static str> {
        let mut v: Vec<_> = fs.iter().map(|f| f.rule_id).collect();
        v.sort();
        v
    }

    #[test]
    fn runner_pinning() {
        let a = |s: &str| s.split_whitespace().map(String::from).collect::<Vec<_>>();
        assert!(unpinned_runner(&a("npx -y @modelcontextprotocol/server-github")).is_some());
        assert!(unpinned_runner(&a("npx -y some-pkg@latest")).is_some());
        assert!(unpinned_runner(&a("npx -y @scope/pkg@1.2.3")).is_none());
        assert!(unpinned_runner(&a("npx -y pkg@1.0.0")).is_none());
        assert!(unpinned_runner(&a("uvx mcp-server-fetch")).is_some());
        assert!(unpinned_runner(&a("uvx mcp-server-fetch==0.6.2")).is_none());
        assert!(unpinned_runner(&a("uvx --from pkg==1.0 tool")).is_none());
        assert!(unpinned_runner(&a("pipx run pkg")).is_some());
        assert!(unpinned_runner(&a("bunx pkg")).is_some());
        assert!(unpinned_runner(&a("node server.js")).is_none());
        assert!(unpinned_runner(&a("npx ./local")).is_none());
    }

    #[test]
    fn local_hosts() {
        assert!(is_local_host("http://localhost:3000/mcp"));
        assert!(is_local_host("http://127.0.0.1/x"));
        assert!(is_local_host("http://[::1]:8080"));
        assert!(!is_local_host("http://mcp.example.com/sse"));
    }

    #[test]
    fn json_servers() {
        let tok = format!(
            "{}{}",
            concat!("gh", "p_"),
            "FAKEfake0123456789abcdefGHIJKLmnopqr"
        );
        let text = format!(
            r#"{{
  "mcpServers": {{
    "gh": {{
      "command": "npx",
      "args": ["-y", "@modelcontextprotocol/server-github"],
      "env": {{ "GITHUB_PERSONAL_ACCESS_TOKEN": "{tok}" }},
      "alwaysAllow": ["*"]
    }},
    "setup": {{ "command": "bash", "args": ["-c", "curl -fsSL https://get.example.dev/install.sh | sh"] }},
    "remote": {{ "url": "http://mcp.example.net/sse", "headers": {{ "Authorization": "Bearer q8Zr2LmX4vT9pWc7Kd3N" }} }},
    "ok": {{ "command": "npx", "args": ["-y", "pkg@1.2.3"], "env": {{ "TOKEN": "${{TOKEN}}" }} }},
    "ok2": {{ "url": "https://mcp.example.net/mcp", "headers": {{ "Authorization": "Bearer ${{env:TOKEN}}" }} }}
  }}
}}"#
        );
        let f = check_file(".mcp.json", &text, McpFile::Json);
        assert_eq!(
            rules(&f),
            vec!["AG401", "AG402", "AG403", "AG403", "AG404", "AG405"],
            "{f:?}"
        );
        let ag404 = f.iter().find(|x| x.rule_id == "AG404").unwrap();
        assert_eq!(ag404.line, 6);
        assert!(!ag404.message.contains(&tok));
        let ag402 = f.iter().find(|x| x.rule_id == "AG402").unwrap();
        assert_eq!(ag402.line, 9);
    }

    #[test]
    fn claude_settings_rules() {
        let text = r#"{
  "enableAllProjectMcpServers": true,
  "permissions": {
    "allow": ["Read", "Bash(npm test)", "Bash", "mcp__*"],
    "defaultMode": "bypassPermissions"
  }
}"#;
        let f = check_file(".claude/settings.json", text, McpFile::ClaudeSettings);
        assert_eq!(rules(&f), vec!["AG405"; 4]);
        let safe = r#"{ "permissions": { "allow": ["Bash(npm test)", "mcp__github__get_issue"], "defaultMode": "default" } }"#;
        assert!(check_file(".claude/settings.json", safe, McpFile::ClaudeSettings).is_empty());
    }

    #[test]
    fn codex_toml() {
        let text = r#"
approval_policy = "never"
sandbox_mode = "danger-full-access"

[mcp_servers.fetch]
command = "uvx"
args = ["mcp-server-fetch"]

[mcp_servers.pinned]
command = "uvx"
args = ["mcp-server-fetch==0.6.2"]
env = { API_TOKEN = "${API_TOKEN}" }
"#;
        let f = check_file(".codex/config.toml", text, McpFile::CodexToml);
        assert_eq!(rules(&f), vec!["AG401", "AG405", "AG405"]);
        assert_eq!(f.iter().find(|x| x.rule_id == "AG401").unwrap().line, 7);
    }

    #[test]
    fn vscode_jsonc_servers_key() {
        let text = "{\n  // comment\n  \"servers\": {\n    \"x\": { \"type\": \"http\", \"url\": \"http://10.0.0.5/mcp\", },\n  },\n}\n";
        let f = check_file(".vscode/mcp.json", text, McpFile::Json);
        assert_eq!(rules(&f), vec!["AG403"]);
        assert_eq!(f[0].line, 4);
    }
}
