//! The lead's tools: the worker file tools (shared with swarm agents) plus
//! find_code, repo_map, todo, swarm, ask_user and git tools.

use super::Mode;
use crate::llm::ToolSpec;
use serde_json::{json, Value};

fn t(name: &str, desc: &str, params: Value) -> ToolSpec {
    ToolSpec { name: name.into(), description: desc.into(), parameters: params }
}

/// Tools that change files, refs or start work; hidden in plan mode.
pub const WRITE_TOOLS: &[&str] = &["edit_file", "write_file", "swarm", "git_commit", "git_branch", "git_pr"];

pub fn lead_specs(mode: Mode) -> Vec<ToolSpec> {
    lead_specs_with(mode, Vec::new())
}

/// Lead tools plus extra (MCP) tools; MCP tools are hidden in plan mode.
pub fn lead_specs_with(mode: Mode, extra: Vec<ToolSpec>) -> Vec<ToolSpec> {
    let base = crate::tools::specs();
    let pick = |n: &str| base.iter().find(|s| s.name == n).cloned();
    let mut v: Vec<ToolSpec> = Vec::new();
    v.extend(pick("list_files"));
    v.extend(pick("read_file"));
    v.extend(pick("search"));
    v.push(t(
        "find_code",
        "Ranked code search: files that best match the words of a query (identifiers, concepts), with their best matching lines. Use it to find where something lives when you do not know the exact text.",
        json!({"type":"object","properties":{"query":{"type":"string"},"glob":{"type":"string","description":"optional file filter such as src/**/*.rs"}},"required":["query"]}),
    ));
    v.extend(pick("repo_map"));
    v.extend(pick("edit_file"));
    v.extend(pick("write_file"));
    v.push(t(
        "check",
        "Run the project's verified check through the engine: the real build and tests (profile test by default; others: check, clippy, fmt, build, or the repo's throng.toml checks). Cached by content, so re-running on unchanged code is instant. Never claim the work is done unless check passed.",
        json!({"type":"object","properties":{"profile":{"type":"string"}},"required":[]}),
    ));
    v.push(t(
        "run",
        "Run a shell command in a sandboxed copy of the session workspace (offline; file changes it makes come back into the workspace). Prefer check for build and test. Commands outside a safe list (build, test, read-only inspection) ask the user first in ask mode.",
        json!({"type":"object","properties":{"command":{"type":"string"}},"required":["command"]}),
    ));
    v.push(t(
        "todo",
        "Replace the visible todo list. Use it for work with 3 or more steps; keep exactly one item in_progress while working and mark items done as soon as they are.",
        json!({"type":"object","properties":{"items":{"type":"array","items":{"type":"object","properties":{"text":{"type":"string"},"status":{"type":"string","enum":["pending","in_progress","done"]}},"required":["text","status"]}}},"required":["items"]}),
    ));
    v.push(t(
        "swarm",
        "Start a swarm of agents on a sub-goal. Each agent works in its own copy of your current workspace; the engine verifies results and only a verified change merges back into your workspace. pattern: fanout (several independent attempts at the same goal, first verified wins: hard bugs), map (one agent per item in `items`, results merged: independent changes across files), target (rounds of agents driving a failing test suite green), solve (issue resolution: agents write failing reproduction tests, several candidate patches are run against them and the existing suite, the best is selected). Returns the verified diff or why nothing verified.",
        json!({"type":"object","properties":{
            "goal":{"type":"string","description":"What the swarm must achieve, self-contained: the agents do not see this conversation."},
            "pattern":{"type":"string","enum":["fanout","map","target","solve"]},
            "agents":{"type":"integer","description":"How many agents (fanout, target) or how many at once (map). Default 3."},
            "items":{"type":"array","items":{"type":"string"},"description":"map: one self-contained instruction per item, naming the file(s) it changes."}
        },"required":["goal","pattern"]}),
    ));
    v.push(t(
        "ask_user",
        "Ask the user a question and wait for the answer. Only for decisions that are theirs to make. Give options when the choices are clear.",
        json!({"type":"object","properties":{"question":{"type":"string"},"options":{"type":"array","items":{"type":"string"}}},"required":["question"]}),
    ));
    v.push(t("git_status", "git status of the user's repository, plus the session's unapplied edits.", json!({"type":"object","properties":{},"required":[]})));
    v.push(t(
        "git_diff",
        "Diff of the user's working tree against HEAD (or staged), plus the session's unapplied edits. Optional path.",
        json!({"type":"object","properties":{"path":{"type":"string"},"staged":{"type":"boolean"}},"required":[]}),
    ));
    v.push(t("git_log", "Recent commits (one line each).", json!({"type":"object","properties":{"n":{"type":"integer"}},"required":[]})));
    v.push(t(
        "git_commit",
        "Commit the user's working tree (all changes) with a message. Session edits must be applied first. Asks the user in ask mode.",
        json!({"type":"object","properties":{"message":{"type":"string"}},"required":["message"]}),
    ));
    v.push(t("git_branch", "Create and switch to a new local branch. Asks the user in ask mode.", json!({"type":"object","properties":{"name":{"type":"string"}},"required":["name"]})));
    v.push(t(
        "git_pr",
        "Push the current branch and open a pull request with the GitHub CLI. Needs allow_git_push in config and always asks the user.",
        json!({"type":"object","properties":{"title":{"type":"string"},"body":{"type":"string"}},"required":["title"]}),
    ));
    if mode == Mode::Plan {
        v.retain(|s| !WRITE_TOOLS.contains(&s.name.as_str()));
    } else {
        v.extend(extra);
    }
    v
}

/// One-line label for a tool call, as the terminal shows it.
pub fn label(name: &str, a: &Value) -> String {
    let s = |k: &str| a.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
    let n = |k: &str| a.get(k).and_then(|v| v.as_u64());
    match name {
        "read_file" => {
            let range = match (n("start"), n("end")) {
                (Some(x), Some(y)) => format!(" {x}-{y}"),
                (Some(x), None) => format!(" {x}-"),
                _ => String::new(),
            };
            format!("read {}{range}", s("path"))
        }
        "list_files" => format!("list {}", if s("glob").is_empty() { ".".to_string() } else { s("glob") }),
        "search" => format!("search /{}/{}", s("pattern"), if s("glob").is_empty() { String::new() } else { format!(" {}", s("glob")) }),
        "find_code" => format!("find {}", s("query")),
        "repo_map" => format!("map {}", s("focus")).trim_end().to_string(),
        "edit_file" => format!("edit {}", s("path")),
        "write_file" => format!("write {}", s("path")),
        "check" => format!("check {}", if s("profile").is_empty() { "test".to_string() } else { s("profile") }),
        "run" => format!("run `{}`", s("command")),
        "todo" => "todo".into(),
        "swarm" => format!("swarm {} x{}: {}", if s("pattern").is_empty() { "fanout".into() } else { s("pattern") }, n("agents").unwrap_or(3), s("goal")),
        "ask_user" => format!("ask {}", s("question")),
        "git_status" => "git status".into(),
        "git_diff" => format!("git diff {}", s("path")).trim_end().to_string(),
        "git_log" => "git log".into(),
        "git_commit" => format!("git commit {:?}", s("message")),
        "git_branch" => format!("git branch {}", s("name")),
        "git_pr" => format!("git pr {:?}", s("title")),
        other if crate::mcp_client::is_mcp_tool(other) => format!("mcp {}", other.trim_start_matches("mcp__").replacen("__", " ", 1)),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_mode_hides_write_tools() {
        let all = lead_specs(Mode::Ask);
        assert!(all.iter().any(|s| s.name == "edit_file") && all.iter().any(|s| s.name == "swarm"));
        assert!(!all.iter().any(|s| s.name == "finish"), "the lead ends turns by replying");
        let plan = lead_specs(Mode::Plan);
        assert!(!plan.iter().any(|s| WRITE_TOOLS.contains(&s.name.as_str())));
        assert!(plan.iter().any(|s| s.name == "read_file"));
        assert_eq!(label("read_file", &json!({"path": "src/lib.rs", "start": 1, "end": 80})), "read src/lib.rs 1-80");
    }
}
