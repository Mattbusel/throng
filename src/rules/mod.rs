//! Rule registry: metadata for every rule plus the per-group checkers.
//!
//! Each rule's long-form documentation lives in `docs/rules/<ID>.md` and is
//! embedded at compile time so `agentguard explain` and SARIF `help.markdown`
//! can never drift from the published docs.

use crate::finding::Severity;

pub mod agent_config;
pub mod mcp;
pub mod supply_chain;
pub mod workflows;

/// Static description of one rule.
#[derive(Debug)]
pub struct RuleMeta {
    pub id: &'static str,
    /// PascalCase rule name (SARIF `name`).
    pub name: &'static str,
    pub short: &'static str,
    pub full: &'static str,
    pub level: Severity,
    pub tags: &'static [&'static str],
    /// GitHub code scanning `security-severity` (0.0 - 10.0).
    pub security_severity: &'static str,
    /// Embedded markdown documentation.
    pub doc: &'static str,
}

macro_rules! doc {
    ($id:literal) => {
        include_str!(concat!("../../docs/rules/", $id, ".md"))
    };
}

pub static RULES: &[RuleMeta] = &[
    RuleMeta {
        id: "AG101",
        name: "UntrustedCheckoutInPrivilegedWorkflow",
        short: "Privileged workflow checks out untrusted pull request code",
        full: "A pull_request_target or workflow_run workflow checks out the pull request head. That code runs (or is read by an AI agent) with access to repository secrets and a write-capable token.",
        level: Severity::Error,
        tags: &["security", "github-actions", "ai-agent", "supply-chain"],
        security_severity: "9.0",
        doc: doc!("AG101"),
    },
    RuleMeta {
        id: "AG102",
        name: "BroadAgentToolPermissions",
        short: "AI agent step is granted unrestricted tool or shell access",
        full: "An AI agent step in a workflow is allowed to run any shell command or skips its permission prompts entirely (for example unscoped Bash, '*', --dangerously-skip-permissions, --yolo, --full-auto). Prompt injection then becomes arbitrary code execution.",
        level: Severity::Error,
        tags: &["security", "github-actions", "ai-agent", "prompt-injection"],
        security_severity: "8.0",
        doc: doc!("AG102"),
    },
    RuleMeta {
        id: "AG103",
        name: "SecretsExposedToUntrustedAgentRun",
        short: "Secrets and write permissions reach an agent driven by untrusted input",
        full: "A job triggered by untrusted events (issues, comments, pull_request_target, discussions) passes repository secrets to an AI agent step while also holding write permissions (explicitly, via write-all, or by default). Also flags permissions: write-all anywhere.",
        level: Severity::Error,
        tags: &["security", "github-actions", "ai-agent", "secrets"],
        security_severity: "8.5",
        doc: doc!("AG103"),
    },
    RuleMeta {
        id: "AG104",
        name: "UntrustedTextInAgentPrompt",
        short: "Attacker-controlled event text is interpolated into an AI agent prompt",
        full: "A GitHub expression carrying attacker-controlled text (issue/PR/comment/review/discussion bodies and titles, branch names) is pasted directly into an agent's prompt input or into a run script that launches an agent.",
        level: Severity::Error,
        tags: &["security", "github-actions", "ai-agent", "prompt-injection"],
        security_severity: "8.0",
        doc: doc!("AG104"),
    },
    RuleMeta {
        id: "AG105",
        name: "ExpressionInjectionInRunScript",
        short: "Attacker-controlled event text is interpolated into a shell script",
        full: "A GitHub expression carrying attacker-controlled text is expanded directly inside a run: script (or github-script code), which allows shell/script injection.",
        level: Severity::Warning,
        tags: &["security", "github-actions", "injection"],
        security_severity: "6.5",
        doc: doc!("AG105"),
    },
    RuleMeta {
        id: "AG201",
        name: "SecretInAgentConfig",
        short: "Hard-coded secret in an AI agent configuration file",
        full: "An API key, token or password is written directly into an AI agent or MCP configuration file (.claude/, .mcp.json, .cursor/, .codex/, .gemini/, .vscode/mcp.json).",
        level: Severity::Error,
        tags: &["security", "secrets", "ai-agent"],
        security_severity: "8.0",
        doc: doc!("AG201"),
    },
    RuleMeta {
        id: "AG202",
        name: "LocalAgentSettingsCommitted",
        short: "Local-only agent settings file is committed",
        full: "A file that agents treat as personal, machine-local configuration (for example .claude/settings.local.json) is tracked in the repository. These files often accumulate secrets and permissive allow-lists.",
        level: Severity::Warning,
        tags: &["security", "ai-agent", "hygiene"],
        security_severity: "4.0",
        doc: doc!("AG202"),
    },
    RuleMeta {
        id: "AG203",
        name: "SecretInGitHistory",
        short: "Secret committed to agent configuration or .env file in git history",
        full: "A secret was added to an agent configuration or .env file in a past commit. Even if the file has since changed, the value remains retrievable from history and must be rotated.",
        level: Severity::Error,
        tags: &["security", "secrets", "git-history"],
        security_severity: "7.5",
        doc: doc!("AG203"),
    },
    RuleMeta {
        id: "AG301",
        name: "DependencyNotFoundOnRegistry",
        short: "Newly added dependency does not exist on its registry",
        full: "A dependency added to package.json, requirements*.txt, pyproject.toml or Cargo.toml does not exist on npm, PyPI or crates.io. AI assistants sometimes invent package names; attackers register them (slopsquatting).",
        level: Severity::Error,
        tags: &["security", "supply-chain", "slopsquatting"],
        security_severity: "8.0",
        doc: doc!("AG301"),
    },
    RuleMeta {
        id: "AG302",
        name: "DependencyRecentlyPublished",
        short: "Newly added dependency was first published very recently",
        full: "A newly added dependency was first published less than the configured number of days ago (default 30). Young packages with plausible names are a common slopsquatting and typosquatting vector.",
        level: Severity::Warning,
        tags: &["security", "supply-chain", "slopsquatting"],
        security_severity: "5.0",
        doc: doc!("AG302"),
    },
    RuleMeta {
        id: "AG401",
        name: "UnpinnedMcpServerPackage",
        short: "MCP server is launched from an unpinned package runner",
        full: "An MCP server is started with npx, bunx, uvx, pipx run or a similar runner without an exact version, so every launch executes whatever the registry currently serves.",
        level: Severity::Warning,
        tags: &["security", "mcp", "supply-chain"],
        security_severity: "5.5",
        doc: doc!("AG401"),
    },
    RuleMeta {
        id: "AG402",
        name: "McpServerPipesDownloadToShell",
        short: "MCP server command pipes a download into a shell",
        full: "An MCP server command downloads a script and executes it immediately (curl | sh, bash -c with a remote fetch), giving whoever controls that URL code execution on every developer machine.",
        level: Severity::Error,
        tags: &["security", "mcp", "supply-chain"],
        security_severity: "8.5",
        doc: doc!("AG402"),
    },
    RuleMeta {
        id: "AG403",
        name: "InsecureRemoteMcpServer",
        short: "Remote MCP server uses plain HTTP or a hard-coded credential",
        full: "A remote MCP server is reached over unencrypted http:// (other than localhost), or its connection carries a literal Authorization/token header or URL token instead of an environment reference.",
        level: Severity::Error,
        tags: &["security", "mcp", "secrets", "transport"],
        security_severity: "7.5",
        doc: doc!("AG403"),
    },
    RuleMeta {
        id: "AG404",
        name: "SecretInMcpServerEnv",
        short: "Secret hard-coded in an MCP server's environment",
        full: "An MCP server definition passes a literal API key or token in its env block instead of referencing an environment variable or secret store.",
        level: Severity::Error,
        tags: &["security", "mcp", "secrets"],
        security_severity: "8.0",
        doc: doc!("AG404"),
    },
    RuleMeta {
        id: "AG405",
        name: "AgentAutoApproveEverything",
        short: "Agent or MCP configuration auto-approves broad actions",
        full: "Project configuration turns off human approval for broad classes of actions: all project MCP servers enabled automatically, wildcard or very long auto-approve lists, unscoped Bash or mcp__* allow rules, or bypassPermissions mode.",
        level: Severity::Warning,
        tags: &["security", "mcp", "ai-agent", "permissions"],
        security_severity: "6.0",
        doc: doc!("AG405"),
    },
];

/// Look up a rule by id (case-insensitive).
pub fn get(id: &str) -> Option<&'static RuleMeta> {
    RULES.iter().find(|r| r.id.eq_ignore_ascii_case(id))
}

/// Index of a rule in [`RULES`] (used for SARIF `ruleIndex`).
pub fn index_of(id: &str) -> Option<usize> {
    RULES.iter().position(|r| r.id == id)
}

/// Path classification helpers shared by rule groups.
pub mod paths {
    fn file_name(rel: &str) -> &str {
        rel.rsplit('/').next().unwrap_or(rel)
    }

    fn has_dir(rel: &str, dir: &str) -> bool {
        rel.starts_with(&format!("{dir}/")) || rel.contains(&format!("/{dir}/"))
    }

    pub fn is_workflow(rel: &str) -> bool {
        let lower = rel.to_ascii_lowercase();
        (lower.starts_with(".github/workflows/") || lower.contains("/.github/workflows/"))
            && (lower.ends_with(".yml") || lower.ends_with(".yaml"))
    }

    pub fn is_action_file(rel: &str) -> bool {
        matches!(file_name(rel), "action.yml" | "action.yaml") && !is_workflow(rel)
    }

    /// Files that configure AI agents / MCP clients (AG201 scope).
    pub fn is_agent_config(rel: &str) -> bool {
        let name = file_name(rel);
        has_dir(rel, ".claude")
            || has_dir(rel, ".claude-plugin")
            || has_dir(rel, ".cursor")
            || has_dir(rel, ".codex")
            || has_dir(rel, ".gemini")
            || has_dir(rel, ".windsurf")
            || name == ".mcp.json"
            || name == "claude_desktop_config.json"
            || rel == ".vscode/mcp.json"
            || rel.ends_with("/.vscode/mcp.json")
            || name == ".cursorrules"
            || name == ".windsurfrules"
    }

    /// Files that are meant to stay local and uncommitted (AG202 scope).
    pub fn is_local_only(rel: &str) -> bool {
        let name = file_name(rel);
        (has_dir(rel, ".claude") && name.starts_with("settings.local."))
            || name == "CLAUDE.local.md"
    }

    /// Git pathspecs for the history scan (AG203).
    pub const HISTORY_PATHSPECS: &[&str] = &[
        ":(glob)**/.claude/**",
        ":(glob)**/.claude-plugin/**",
        ":(glob)**/.cursor/**",
        ":(glob)**/.codex/**",
        ":(glob)**/.gemini/**",
        ":(glob)**/.windsurf/**",
        ":(glob)**/.mcp.json",
        ":(glob)**/.vscode/mcp.json",
        ":(glob)**/claude_desktop_config.json",
        ":(glob)**/.env*",
    ];

    /// Kind of MCP-capable configuration file.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum McpFile {
        /// JSON with `mcpServers` / `servers` (Claude, Cursor, VS Code, Gemini...).
        Json,
        /// Claude Code settings (`.claude/settings*.json`): permissions + mcp toggles.
        ClaudeSettings,
        /// Codex `config.toml` with `[mcp_servers.*]`.
        CodexToml,
    }

    pub fn mcp_kind(rel: &str) -> Option<McpFile> {
        let name = file_name(rel);
        if has_dir(rel, ".claude") && name.starts_with("settings") && name.ends_with(".json") {
            return Some(McpFile::ClaudeSettings);
        }
        if has_dir(rel, ".codex") && name == "config.toml" {
            return Some(McpFile::CodexToml);
        }
        if name == ".mcp.json"
            || name == "claude_desktop_config.json"
            || name == "mcp_config.json"
            || (has_dir(rel, ".cursor") && name == "mcp.json")
            || (has_dir(rel, ".vscode") && name == "mcp.json")
            || (has_dir(rel, ".gemini") && name == "settings.json")
            || (has_dir(rel, ".claude-plugin") && name == "plugin.json")
        {
            return Some(McpFile::Json);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::paths::*;
    use super::*;

    #[test]
    fn rules_are_well_formed() {
        let mut ids: Vec<_> = RULES.iter().map(|r| r.id).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), RULES.len());
        for r in RULES {
            assert!(
                r.doc.starts_with(&format!("# {}", r.id)),
                "{} doc heading",
                r.id
            );
            for section in [
                "## What it detects",
                "## Why it is risky",
                "## Vulnerable example",
                "## Fix",
                "## Suppressing",
            ] {
                assert!(r.doc.contains(section), "{} doc missing {section}", r.id);
            }
        }
    }

    #[test]
    fn classify_paths() {
        assert!(is_workflow(".github/workflows/a.yml"));
        assert!(!is_workflow(".github/a.yml"));
        assert!(is_action_file("action.yml"));
        assert!(is_action_file("actions/x/action.yaml"));
        assert!(is_agent_config(".claude/settings.local.json"));
        assert!(is_agent_config("pkg/.mcp.json"));
        assert!(is_agent_config(".vscode/mcp.json"));
        assert!(!is_agent_config(".vscode/settings.json"));
        assert!(is_local_only(".claude/settings.local.json"));
        assert!(!is_local_only(".claude/settings.json"));
        assert_eq!(mcp_kind(".cursor/mcp.json"), Some(McpFile::Json));
        assert_eq!(mcp_kind(".codex/config.toml"), Some(McpFile::CodexToml));
        assert_eq!(
            mcp_kind(".claude/settings.json"),
            Some(McpFile::ClaudeSettings)
        );
        assert_eq!(mcp_kind("src/mcp.json"), None);
    }
}
