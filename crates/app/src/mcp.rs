//! `throng mcp`: a Model Context Protocol server on stdio.
//!
//! Lets Claude Code (or any MCP client) run swarms and use the verification
//! engine as tools. Register it once:
//!
//!   claude mcp add throng --scope user -- throng mcp
//!
//! stdout carries only JSON-RPC messages (one per line); everything else goes
//! to stderr.
//!
//! Protocol revisions: 2026-07-28 (stateless: every request carries its
//! version and client capabilities in `_meta`, `server/discover` lists what the
//! server supports, an unsupported version gets `UnsupportedProtocolVersion`
//! -32022 with the supported list) and the `initialize` handshake revisions
//! 2025-06-18, 2025-03-26 and 2024-11-05. A request with no per-request version
//! is served as the handshake era always was. Prompts: `verify` and `swarm`.

use crate::core::Core;
use anyhow::{anyhow, Result};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

/// Revisions that use the `initialize` handshake, newest first.
const LEGACY: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];
/// Stateless revisions (version and capabilities in each request's `_meta`), newest first.
const MODERN: &[&str] = &["2026-07-28"];
const META_VERSION: &str = "io.modelcontextprotocol/protocolVersion";
const META_CLIENT_CAPS: &str = "io.modelcontextprotocol/clientCapabilities";
const META_SERVER_INFO: &str = "io.modelcontextprotocol/serverInfo";
/// `UnsupportedProtocolVersionError` (2026-07-28).
const UNSUPPORTED_VERSION: i64 = -32022;
/// Lists never change while the binary runs: let clients cache them for an hour.
const LIST_TTL_MS: u64 = 3_600_000;
const INSTRUCTIONS: &str = "throng runs swarms of coding agents on a repo and verifies every result with real builds and tests. Typical flow: throng_swarm -> throng_status(wait_seconds) -> throng_result -> throng_apply (only if the user wants the change). throng_verify runs a repo's tests through the cached engine and is useful on its own.";

/// Every revision this server speaks, newest first.
fn supported_versions() -> Vec<&'static str> {
    MODERN.iter().chain(LEGACY.iter()).copied().collect()
}

fn server_info() -> Value {
    json!({"name": "throng", "version": crate::core::VERSION})
}

fn capabilities() -> Value {
    json!({"tools": {"listChanged": false}, "prompts": {"listChanged": false}})
}

/// How one request is served.
#[derive(Clone, Debug, PartialEq)]
enum Era {
    /// No per-request version (or a handshake revision named in `_meta`): served as before.
    Legacy,
    /// A stateless revision named in `_meta`: results carry `resultType`, server info and cache hints.
    Modern,
}

/// The era of a request from its `_meta`, or the JSON-RPC error to answer with.
fn era_of(params: &Value) -> std::result::Result<Era, Value> {
    let meta = params.get("_meta");
    let Some(v) = meta.and_then(|m| m.get(META_VERSION)) else { return Ok(Era::Legacy) };
    let Some(v) = v.as_str() else {
        return Err(json!({"code": -32602, "message": format!("{META_VERSION} must be a string")}));
    };
    if !supported_versions().contains(&v) {
        return Err(json!({"code": UNSUPPORTED_VERSION, "message": "Unsupported protocol version", "data": {"supported": supported_versions(), "requested": v}}));
    }
    if !MODERN.contains(&v) {
        return Ok(Era::Legacy);
    }
    if meta.and_then(|m| m.get(META_CLIENT_CAPS)).is_none() {
        return Err(json!({"code": -32602, "message": format!("missing {META_CLIENT_CAPS} in _meta (required by protocol {v})")}));
    }
    Ok(Era::Modern)
}

/// The `initialize` result (handshake era). A known handshake revision is
/// echoed; any other gets the newest handshake revision, which the client may
/// accept or not. A stateless revision is never negotiated here: 2026-07-28
/// has no `initialize`, and an `initialize` selects handshake semantics.
fn initialize(params: &Value) -> Value {
    let asked = params["protocolVersion"].as_str().unwrap_or(LEGACY[0]);
    let v = if LEGACY.contains(&asked) { asked } else { LEGACY[0] };
    json!({"protocolVersion": v, "capabilities": capabilities(), "serverInfo": server_info(), "instructions": INSTRUCTIONS})
}

/// `server/discover` (2026-07-28): versions, capabilities and identity in one call.
fn discover() -> Value {
    json!({
        "resultType": "complete",
        "supportedVersions": supported_versions(),
        "capabilities": capabilities(),
        "instructions": INSTRUCTIONS,
        "ttlMs": LIST_TTL_MS,
        "cacheScope": "public",
        "_meta": {META_SERVER_INFO: server_info()},
    })
}

/// Fields every 2026-07-28 result carries; list results also get cache hints.
fn modernize(method: &str, r: &mut Value) {
    let Some(o) = r.as_object_mut() else { return };
    o.entry("resultType").or_insert_with(|| json!("complete"));
    let meta = o.entry("_meta").or_insert_with(|| json!({}));
    if let Some(m) = meta.as_object_mut() {
        m.insert(META_SERVER_INFO.to_string(), server_info());
    }
    if matches!(method, "tools/list" | "prompts/list" | "resources/list" | "resources/templates/list") {
        o.insert("ttlMs".into(), json!(LIST_TTL_MS));
        o.insert("cacheScope".into(), json!("public"));
    }
}

fn prompts() -> Value {
    json!([
        {
            "name": "verify",
            "title": "Verify with throng",
            "description": "Run this repository's build and tests through throng's engine and report the real result.",
            "arguments": [
                {"name": "repo", "description": "Absolute path of the repository (default: the working directory).", "required": false},
                {"name": "profile", "description": "Check profile: test, check, clippy, build or a throng.toml name (default: test).", "required": false}
            ]
        },
        {
            "name": "swarm",
            "title": "Hand a goal to a throng swarm",
            "description": "Start a swarm of coding agents on a goal; only a change your tests passed comes back.",
            "arguments": [
                {"name": "goal", "description": "What the swarm must achieve, stated so a test run can confirm it.", "required": true},
                {"name": "repo", "description": "Absolute path of the repository (default: the working directory).", "required": false}
            ]
        }
    ])
}

/// `prompts/get`: the prompt text with its arguments filled in.
fn get_prompt(params: &Value) -> std::result::Result<Value, Value> {
    let name = params["name"].as_str().unwrap_or("");
    let arg = |k: &str| params["arguments"][k].as_str().map(str::trim).filter(|v| !v.is_empty()).map(String::from);
    let repo = arg("repo").map(|r| format!("the repository at {r}")).unwrap_or_else(|| "the current repository (absolute path of the working directory)".into());
    let (description, text) = match name {
        "verify" => {
            let profile = arg("profile").map(|p| format!(", with profile `{p}`")).unwrap_or_default();
            (
                "Run the repo's checks through throng's engine",
                format!("Call the throng `throng_verify` tool on {repo}{profile}. Then report in a few lines: pass or fail, tests passed and failed, the failing test names with the first relevant lines of their output, and whether results came from cache. If something failed, say which change most likely caused it and offer to fix it. Never describe work as done while this check is failing."),
            )
        }
        "swarm" => {
            let Some(goal) = arg("goal") else { return Err(json!({"code": -32602, "message": "prompt swarm needs the argument goal"})) };
            (
                "Hand a goal to a throng swarm",
                format!("Start a throng swarm on {repo} with the `throng_swarm` tool, goal = {goal:?}. Then call `throng_status` with wait_seconds 300 (repeat until it reports finished), and `throng_result`. Show the user: how many agents verified a change, the engine's check line, the diff stat and the patch. Ask before calling `throng_apply`; it refuses if any touched file changed meanwhile."),
            )
        }
        other => return Err(json!({"code": -32602, "message": format!("unknown prompt '{other}'; prompts: verify, swarm")})),
    };
    Ok(json!({"description": description, "messages": [{"role": "user", "content": {"type": "text", "text": text}}]}))
}

fn tools() -> Value {
    let repo = json!({"type": "string", "description": "Absolute path of the repository folder. Never modified unless you call throng_apply."});
    let id = json!({"type": "string", "description": "Swarm id from throng_swarm. Omit for the most recent swarm."});
    json!([
        {
            "name": "throng_swarm",
            "description": "Start a swarm of coding agents on a repository. Each agent works in its own isolated overlay of the repo; every build/test goes through throng's shared verification engine (content-addressed cache, merged identical runs, hidden desktop so tests never open windows). Fan-out: all agents attack the same goal and the best verified change wins. Returns immediately with an id; follow with throng_status (it can block until done). The user's files are not touched until throng_apply.",
            "inputSchema": {"type": "object", "required": ["repo", "goal"], "properties": {
                "repo": repo,
                "goal": {"type": "string", "description": "What the swarm must achieve, stated so a test run can confirm it."},
                "agents": {"type": "integer", "minimum": 1, "maximum": 5000, "description": "Number of agents (default 6)."},
                "pattern": {"type": "string", "enum": ["fanout", "map", "pipeline", "continuous", "improve", "solve"], "description": "fanout (default): same goal, best verified wins. map: one agent per item. pipeline: plan, implement, review. continuous: coordinator keeps spawning work until the budget ends. improve: self-improving rounds (see throng_improve). solve: issue resolution (reproduction tests, candidate patches, selection matrix)."},
                "items": {"type": "string", "description": "map pattern: newline-separated work items (or a glob of files)."},
                "provider": {"type": "string", "enum": ["ollama", "anthropic", "openai"], "description": "Model provider (default ollama, local and free)."},
                "model": {"type": "string", "description": "Model name (default: qwen3.8:27b for ollama)."},
                "base_url": {"type": "string", "description": "openai provider: base URL of an OpenAI-compatible server."},
                "escalation": {"type": "string", "enum": ["adaptive", "all-at-once"], "description": "fanout/solve: adaptive (default) starts one worker on the cheapest model and adds waves (2 more on a stronger model, then the rest on the strongest) only if verification fails; all-at-once starts every agent immediately."},
                "max_steps": {"type": "integer", "description": "Tool steps per agent (default 24)."},
                "budget_tokens": {"type": "integer", "description": "Stop the swarm after this many tokens."},
                "budget_usd": {"type": "number", "description": "Stop the swarm after this spend (hosted providers)."},
                "planner_model": {"type": "string", "description": "Optional model for the planner role (default: model)."},
                "worker_model": {"type": "string", "description": "Optional model for worker agents (default: model)."},
                "reviewer_model": {"type": "string", "description": "Optional model for the reviewer role (default: model)."},
                "reflector_model": {"type": "string", "description": "Optional model for the reflector role (default: model)."},
                "concurrency": {"type": "integer", "description": "Max concurrent model requests."}
            }}
        },
        {
            "name": "throng_improve",
            "description": "\"Make it better\": start a self-improving swarm on a repository. Each round a planner picks the most valuable work using what earlier rounds learned: new features, commands, tools and integrations (ambition grow), fixes for bugs, missing tests and error handling (ambition fix), or a mix (both, the default), as many agents as needed work them in parallel, only engine-verified changes are merged, and a reflection agent writes lessons into the project's knowledge base. Lessons are measured (shown to some agents, withheld from others) so only ones that raise the success rate survive. Returns an id; follow with throng_status. Nothing touches the user's files until throng_apply.",
            "inputSchema": {"type": "object", "required": ["repo"], "properties": {
                "repo": repo,
                "focus": {"type": "string", "description": "Optional: what to prioritise (e.g. 'error handling in the parser'). Default: general improvement."},
                "agents": {"type": "integer", "minimum": 1, "maximum": 5000, "description": "Agents working in parallel per round (default 6)."},
                "rounds": {"type": "integer", "minimum": 1, "maximum": 1000, "description": "Plan -> work -> reflect rounds (default 3)."},
                "ambition": {"type": "string", "enum": ["both", "grow", "fix"], "description": "grow: build new features, commands, tools and integrations. fix: harden what exists. both (default): about half each."},
                "provider": {"type": "string", "enum": ["ollama", "anthropic", "openai"]},
                "model": {"type": "string"},
                "planner_model": {"type": "string", "description": "Optional model for the planner role (default: model)."},
                "worker_model": {"type": "string", "description": "Optional model for worker agents (default: model)."},
                "reviewer_model": {"type": "string", "description": "Optional model for the reviewer role (default: model)."},
                "reflector_model": {"type": "string", "description": "Optional model for the reflector role (default: model)."},
                "budget_tokens": {"type": "integer"},
                "budget_usd": {"type": "number"}
            }}
        },
        {
            "name": "throng_knowledge",
            "description": "What swarms have learned about a repository: lessons with their measured effect on agent success, how many agents have worked on it, recent attempts and why they failed, files that tend to break tests, flaky tests. Read this before working on a repo throng has seen.",
            "inputSchema": {"type": "object", "required": ["repo"], "properties": {"repo": repo, "attempts": {"type": "integer", "description": "How many recent attempts to include (default 15)."}}}
        },
        {
            "name": "throng_vault_search",
            "description": "Search the user's Obsidian vault (configured in the user config [vault] or THRONG_VAULT). Returns the top 10 notes: path, title and best excerpt, redacted. Read-only.",
            "inputSchema": {"type": "object", "required": ["query"], "properties": {"query": {"type": "string"}, "repo": {"type": "string", "description": "Optional repository folder (default: current directory)."}}}
        },
        {
            "name": "throng_vault_read",
            "description": "Read one note from the user's Obsidian vault by the path throng_vault_search returned (redacted, size-capped). Read-only.",
            "inputSchema": {"type": "object", "required": ["path"], "properties": {"path": {"type": "string"}, "repo": {"type": "string", "description": "Optional repository folder (default: current directory)."}}}
        },
        {
            "name": "throng_forge",
            "description": "Forge a new command-line tool. Describe it and give examples (arguments, optional stdin, the exact expected stdout and exit code); the examples become acceptance tests the swarm cannot edit. throng scaffolds a Rust crate in ~/throng-tools/<name>, runs a swarm (Claude Code agents by default) until every acceptance test passes, then builds it and installs it in ~/throng-tools/bin, where later swarms and Claude Code can use it. The tool's git history records every round. Returns the swarm id; follow with throng_status, then throng_forged.",
            "inputSchema": {"type": "object", "required": ["name", "description", "usage", "examples"], "properties": {
                "name": {"type": "string", "description": "a-z, 0-9 and '-', e.g. 'csv-stats'."},
                "description": {"type": "string", "description": "What the tool does, precisely."},
                "usage": {"type": "string", "description": "Command-line usage, e.g. 'csv-stats <file> [--column NAME]'."},
                "examples": {"type": "array", "minItems": 1, "items": {"type": "object", "required": ["stdout"], "properties": {
                    "args": {"type": "array", "items": {"type": "string"}},
                    "stdin": {"type": "string"},
                    "stdout": {"type": "string", "description": "Exact expected output (trailing whitespace ignored)."},
                    "exit": {"type": "integer", "description": "Expected exit code (default 0)."}
                }}},
                "provider": {"type": "string", "enum": ["claude-code", "ollama", "anthropic", "openai"], "description": "Who builds it (default claude-code: Claude Code agents on the user's login)."},
                "model": {"type": "string", "description": "e.g. opus or sonnet for claude-code."},
                "agents": {"type": "integer", "minimum": 1, "maximum": 16, "description": "Agents per round (default 2)."},
                "minutes": {"type": "number", "description": "Time limit (default 30)."}
            }}
        },
        {
            "name": "throng_objective_status",
            "description": "Status table of a `throng objective` (target / current / ceiling / met / near_ceiling per metric) as JSON. Pass the id returned by throng_objective_run to also get that background run's progress.",
            "inputSchema": {"type": "object", "properties": {
                "repo": {"type": "string", "description": "Project root holding .throng/objectives (default: current directory)."},
                "slug": {"type": "string", "description": "Objective slug. Optional when there is exactly one objective."},
                "id": {"type": "string", "description": "Run id from throng_objective_run."}
            }}
        },
        {
            "name": "throng_objective_run",
            "description": "Start the objective loop in the background (measure the scoreboard, up to `cycles` times, stopping early when every target is met) and return an id at once. Follow it with throng_objective_status.",
            "inputSchema": {"type": "object", "required": ["cycles"], "properties": {
                "repo": {"type": "string", "description": "Project root holding .throng/objectives (default: current directory)."},
                "slug": {"type": "string", "description": "Objective slug. Optional when there is exactly one objective."},
                "cycles": {"type": "integer", "minimum": 1, "maximum": 1000, "description": "Maximum number of loop cycles."}
            }}
        },
        {
            "name": "throng_decide_run",
            "description": "Decide between the arms of a `throng decide` spec from its measured evidence (adopt, reject or experiment) and write a replayable decision record. Returns the record. This is how arms are selected: run it, follow it, and check each action with throng_gate.",
            "inputSchema": {"type": "object", "required": ["slug"], "properties": {
                "repo": {"type": "string", "description": "Project root holding .throng/decide (default: current directory)."},
                "slug": {"type": "string", "description": "Decision slug."}
            }}
        },
        {
            "name": "throng_discover_next",
            "description": "Choose the next experiment actions across a root (measure, build, drop, hold) by verified-capability value per hour and per dollar, and write a replayable record under .throng/discover/records. Authorized tags (measure:<slug>:<arm>, build:<goal>, drop:<slug>:<arm>) are checked with throng_gate using slug 'discover'. It never adopts anything.",
            "inputSchema": {"type": "object", "properties": {
                "repo": {"type": "string", "description": "Project root holding .throng/discover (default: current directory)."},
                "hours": {"type": "number", "description": "Hours available."},
                "budget_usd": {"type": "number", "description": "Dollars available."}
            }}
        },
        {
            "name": "throng_gate",
            "description": "Check that a decision record authorizes an action tag: the record hashes to its id, its evidence is intact, it replays, and no later record revokes the tag. An error result means: do not take the action.",
            "inputSchema": {"type": "object", "required": ["slug", "decision", "tag"], "properties": {
                "repo": {"type": "string", "description": "Project root holding .throng/decide (default: current directory)."},
                "slug": {"type": "string", "description": "Decision slug."},
                "decision": {"type": "string", "description": "Record id, d-<16 hex>."},
                "tag": {"type": "string", "description": "Action tag."}
            }}
        },
        {
            "name": "throng_forged",
            "description": "Tools throng has forged: name, what it does, usage, status (building, ready, failed), acceptance tests passed, and the installed binary's path. Ready tools can be run directly from that path.",
            "inputSchema": {"type": "object", "properties": {}}
        },
        {
            "name": "throng_tool_requests",
            "description": "Open-source tools the swarm's agents asked the user to install, with why and a suggested install command, most requested first. throng never installs anything itself; relay these to the user if they would help.",
            "inputSchema": {"type": "object", "properties": {}}
        },
        {
            "name": "throng_status",
            "description": "Progress of a swarm: counts by agent state, each agent's state and last check, and recent notable events. Pass wait_seconds to block until the swarm finishes (or that many seconds pass); when finished the result is included.",
            "inputSchema": {"type": "object", "properties": {"id": id, "wait_seconds": {"type": "integer", "minimum": 0, "maximum": 600, "description": "Block up to this long for the swarm to finish (default 0)."}}}
        },
        {
            "name": "throng_result",
            "description": "Final result of a finished swarm: status, winner, the engine's verification of the final change, and the full patch text.",
            "inputSchema": {"type": "object", "properties": {"id": id}}
        },
        {
            "name": "throng_agent",
            "description": "One agent's transcript: its task, reasoning text, tool calls with results and diffs, and checks. Use it to see why an agent failed.",
            "inputSchema": {"type": "object", "required": ["agent"], "properties": {"id": id, "agent": {"type": "string", "description": "Agent id, e.g. w-3."}, "last": {"type": "integer", "description": "Only the last N items (default 40)."}}}
        },
        {
            "name": "throng_apply",
            "description": "Write a finished swarm's verified change into the repository's working tree. Refuses, writing nothing, if any file it touches was edited since the swarm started. Only call this when the user wants the change applied.",
            "inputSchema": {"type": "object", "properties": {"id": id}}
        },
        {
            "name": "throng_stop",
            "description": "Stop a running swarm. Agents finish their current step; the result is still recorded.",
            "inputSchema": {"type": "object", "properties": {"id": id}}
        },
        {
            "name": "throng_verify",
            "description": "Run a repository's build and tests through the verification engine and return real results (exit codes, pass/fail counts, failing test names, output tails). Results are cached by content, so re-running unchanged code is instant, and a changed file re-runs only the test units that depend on it. Rust projects are understood natively; other languages via a throng.toml [check.NAME] run=... entry. Test processes run on a hidden desktop and cannot open windows. The result ends with a verdict (schema throng.verdict/1): verified_change when the checks pass on uncommitted changes, not_verified when they fail, no_change on a clean tree.",
            "inputSchema": {"type": "object", "required": ["repo"], "properties": {"repo": repo, "profile": {"type": "string", "description": "Check profile: test (default for Rust), check, clippy, fmt, build, or a throng.toml name."}}}
        },
        {
            "name": "throng_env",
            "description": "What throng can use on this machine: CPU lanes, memory, whether Ollama is running and which models it has, which hosted-provider keys are set.",
            "inputSchema": {"type": "object", "properties": {}}
        }
    ])
}

static OBJ_RUNS: std::sync::LazyLock<std::sync::Mutex<std::collections::BTreeMap<String, Value>>> = std::sync::LazyLock::new(Default::default);

fn objective_load(repo: &std::path::Path, slug: Option<&str>) -> Result<(PathBuf, throng_harness::objective::Spec, throng_harness::objective::VictoryModel)> {
    use throng_harness::objective as o;
    let slug = o::resolve_slug(repo, slug)?;
    let dir = o::objectives_dir(repo).join(&slug);
    let spec = o::Spec::load(&dir)?;
    let mp = dir.join("victory.json");
    let model = if mp.exists() { o::VictoryModel::load(&mp)? } else { o::VictoryModel::default() };
    Ok((dir, spec, model))
}

fn objective_status(repo: &std::path::Path, slug: Option<&str>) -> Result<Value> {
    let (dir, spec, model) = objective_load(repo, slug)?;
    let rows = throng_harness::objective::Scoreboard::new(&dir, &repo.join(&spec.workspace)).status(&model)?;
    Ok(json!({"objective": spec.objective, "all_met": !rows.is_empty() && rows.iter().all(|r| r.met), "metrics": rows}))
}

fn objective_loop(repo: &std::path::Path, slug: &str, id: &str, cycles: u64) {
    let set = |v: Value| {
        OBJ_RUNS.lock().unwrap().insert(id.to_string(), v);
    };
    let res: Result<(u64, bool)> = (|| {
        let (dir, spec, model) = objective_load(repo, Some(slug))?;
        model.validate()?;
        let sb = throng_harness::objective::Scoreboard::new(&dir, &repo.join(&spec.workspace));
        let mut done = 0;
        let mut all_met = false;
        for c in 1..=cycles {
            set(json!({"state": "running", "slug": slug, "cycle": c, "cycles": cycles}));
            sb.measure(&model)?;
            done = c;
            let rows = sb.status(&model)?;
            all_met = !rows.is_empty() && rows.iter().all(|r| r.met);
            if all_met {
                break;
            }
        }
        Ok((done, all_met))
    })();
    match res {
        Ok((done, all_met)) => set(json!({"state": "finished", "slug": slug, "cycle": done, "cycles": cycles, "all_met": all_met})),
        Err(e) => set(json!({"state": "failed", "slug": slug, "cycles": cycles, "error": format!("{e:#}")})),
    }
}

fn text(v: impl Into<String>) -> Value {
    json!({"content": [{"type": "text", "text": v.into()}]})
}

fn error_text(v: impl Into<String>) -> Value {
    json!({"content": [{"type": "text", "text": v.into()}], "isError": true})
}

/// A tool result that reports an outcome: the text, then the verdict (schema
/// `throng.verdict/1`) as a JSON text block and as structured content.
fn with_verdict(mut result: Value, v: &throng_harness::session::verdict::Verdict) -> Value {
    let vj = serde_json::to_value(v).unwrap_or(Value::Null);
    if let Some(c) = result["content"].as_array_mut() {
        c.push(json!({"type": "text", "text": json!({"verdict": vj}).to_string()}));
    }
    result["structuredContent"] = json!({"verdict": vj});
    result
}

/// Files with uncommitted changes in a git repository (none outside git).
fn uncommitted(repo: &std::path::Path) -> Vec<String> {
    if !repo.join(".git").exists() {
        return vec![];
    }
    let out = throng_harness::repo::git(repo, &["status", "--porcelain", "--untracked-files=all"]).unwrap_or_default();
    out.lines().filter(|l| l.len() > 3).map(|l| l[3..].rsplit(" -> ").next().unwrap_or("").trim().trim_matches('"').to_string()).filter(|p| !p.is_empty()).collect()
}

/// The verdict of `throng_verify` when the repository has no check to run:
/// unchecked_change with uncommitted changes, no_change on a clean tree,
/// the reason as the note.
fn no_check_verdict(why: &str, files: Vec<String>, duration_ms: u64) -> throng_harness::session::verdict::Verdict {
    use throng_harness::session::verdict::{Checks, Outcome, Verdict};
    let outcome = if files.is_empty() { Outcome::NoChange } else { Outcome::UncheckedChange };
    let mut v = Verdict::new(outcome).with_note(why);
    v.checks = Checks { command: String::new(), ran: false, ..Default::default() };
    v.files_changed = files;
    v.cost.billed_to = "local".into();
    v.duration_ms = duration_ms;
    v
}

/// The verdict of `throng_verify`: the repository as it stands is the change.
/// Checks pass with uncommitted changes: verified_change; checks fail:
/// not_verified; checks pass on a clean tree: no_change.
fn verify_verdict(r: &throng_harness::events::CheckBrief, origin: &crate::core::CheckOrigin, files: Vec<String>, duration_ms: u64) -> throng_harness::session::verdict::Verdict {
    use throng_harness::session::verdict::{passes, Checks, Outcome, Verdict, CONFIGURE_HINT};
    if let Some(tool) = &origin.unavailable {
        // The check's runner could not start: nothing was checked, nothing failed.
        let outcome = if files.is_empty() { Outcome::NoChange } else { Outcome::UncheckedChange };
        let mut v = Verdict::new(outcome).with_note(format!("the check `{}` could not run: {tool} is not installed. {CONFIGURE_HINT}", origin.command));
        v.checks = Checks { command: origin.command.clone(), ran: false, source: origin.source.into(), unavailable: Some(tool.clone()), ..Default::default() };
        v.files_changed = files;
        v.cost.billed_to = "local".into();
        v.duration_ms = duration_ms;
        return v;
    }
    let (outcome, note) = if !passes(r) {
        (Outcome::NotVerified, "the check fails on the repository as it stands")
    } else if files.is_empty() {
        (Outcome::NoChange, "the check passes; the working tree has no uncommitted changes")
    } else {
        (Outcome::VerifiedChange, "the check passes on the uncommitted changes")
    };
    let command = if origin.command.is_empty() { r.profile.clone() } else { origin.command.clone() };
    let mut v = Verdict::new(outcome).with_check(r, &command).with_note(note);
    v.checks.source = origin.source.into();
    v.files_changed = files;
    v.cost.billed_to = "local".into();
    v.duration_ms = duration_ms;
    v
}

fn clip(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        format!("{}… [{} more chars]", s.chars().take(n).collect::<String>(), s.chars().count() - n)
    }
}

async fn status(core: &Arc<Core>, id: Option<&str>, wait: u64) -> Result<Value> {
    let sw = core.swarm(id).ok_or_else(|| anyhow!("no swarm yet; start one with throng_swarm"))?;
    if wait > 0 {
        core.wait_result(&sw.id, Duration::from_secs(wait)).await;
    }
    let snap = sw.snapshot.lock().clone();
    let mut counts = std::collections::BTreeMap::<String, usize>::new();
    for a in &snap.agents {
        *counts.entry(format!("{:?}", a.state).to_lowercase()).or_default() += 1;
    }
    let agents: Vec<Value> = snap
        .agents
        .iter()
        .take(60)
        .map(|a| {
            json!({"id": a.id, "role": a.role, "state": a.state, "steps": a.steps, "tokens": a.tokens, "checks": a.checks, "last_check_ok": a.check_ok,
                   "files": a.files, "added": a.added, "removed": a.removed, "detail": clip(&a.detail, 160), "summary": clip(&a.summary, 240)})
        })
        .collect();
    let result = core.result(&sw.id);
    Ok(json!({
        "id": sw.id,
        "status": snap.status,
        "goal": snap.goal,
        "agents_total": snap.agents.len(),
        "by_state": counts,
        "tokens": sw.budget.tokens(),
        "cost_usd": sw.budget.cost_usd(),
        "agents": agents,
        "recent_events": core.notable(&sw.id, 25),
        "finished": result.is_some(),
        "result": result.map(|r| json!({"status": r.status, "winner": r.winner, "verified_agents": r.verified_agents, "summary": r.summary, "verified": r.verified.map(|v| v.summary), "applied": r.applied, "wall_ms": r.wall_ms})),
        "next": if core.result(&sw.id).is_some() { "call throng_result for the patch, then throng_apply if the user wants it" } else { "call throng_status again with wait_seconds to block until done" },
    }))
}

async fn call(core: &Arc<Core>, name: &str, a: &Value) -> Result<Value> {
    let s = |k: &str| a.get(k).and_then(|v| v.as_str()).map(String::from).filter(|x| !x.is_empty());
    match name {
        "throng_swarm" => {
            let repo = s("repo").ok_or_else(|| anyhow!("repo is required"))?;
            let goal = s("goal").ok_or_else(|| anyhow!("goal is required"))?;
            let mut args = json!({"repo": repo, "goal": goal, "agents": a.get("agents").and_then(|v| v.as_u64()).unwrap_or(6)});
            for k in ["pattern", "items", "provider", "model", "base_url", "escalation", "planner_model", "worker_model", "reviewer_model", "reflector_model"] {
                if let Some(v) = s(k) {
                    args[k] = json!(v);
                }
            }
            for k in ["max_steps", "budget_tokens", "concurrency"] {
                if let Some(v) = a.get(k).and_then(|v| v.as_u64()) {
                    args[k] = json!(v);
                }
            }
            if let Some(v) = a.get("budget_usd").and_then(|v| v.as_f64()) {
                args["budget_usd"] = json!(v);
            }
            let id = core.start(args).await?;
            let sw = core.swarm(Some(&id)).expect("swarm");
            Ok(text(serde_json::to_string_pretty(&json!({
                "id": id, "agents": sw.spec.agents, "pattern": format!("{:?}", sw.spec.pattern).to_lowercase(), "provider": sw.spec.provider.kind, "model": sw.spec.provider.model,
                "next": "call throng_status with this id and wait_seconds (up to 600) to follow it"
            }))?))
        }
        "throng_improve" => {
            let repo = s("repo").ok_or_else(|| anyhow!("repo is required"))?;
            let mut args = json!({"repo": repo, "goal": s("focus").unwrap_or_default(), "pattern": "improve", "agents": a.get("agents").and_then(|v| v.as_u64()).unwrap_or(6)});
            for k in ["provider", "model", "ambition", "planner_model", "worker_model", "reviewer_model", "reflector_model"] {
                if let Some(v) = s(k) {
                    args[k] = json!(v);
                }
            }
            if let Some(b) = a.get("batch").and_then(|v| v.as_bool()) {
                args["batch"] = json!(b);
            }
            for k in ["rounds", "budget_tokens"] {
                if let Some(v) = a.get(k).and_then(|v| v.as_u64()) {
                    args[k] = json!(v);
                }
            }
            if let Some(v) = a.get("budget_usd").and_then(|v| v.as_f64()) {
                args["budget_usd"] = json!(v);
            }
            let id = core.start(args).await?;
            let sw = core.swarm(Some(&id)).expect("swarm");
            let k = sw.knowledge.view();
            Ok(text(serde_json::to_string_pretty(&json!({
                "id": id, "agents_per_round": sw.spec.agents, "rounds": sw.spec.max_rounds, "model": format!("{}/{}", sw.spec.provider.kind, sw.spec.provider.model),
                "knowledge_so_far": {"lessons": k["lessons"].as_array().map(|a| a.len()).unwrap_or(0), "agents_before": k["agents"], "file": format!("{}", sw.knowledge.dir.join("KNOWLEDGE.md").display())},
                "next": "call throng_status with this id and wait_seconds to follow it; throng_knowledge shows what it learned"
            }))?))
        }
        "throng_tool_requests" => Ok(text(serde_json::to_string_pretty(&core.tool_requests().list())?)),
        "throng_forge" => {
            let r: crate::forge::ForgeRequest = serde_json::from_value(a.clone())?;
            let (id, dir) = crate::forge::start(core, &r).await?;
            let (c, r2, id2) = (core.clone(), r.clone(), id.clone());
            tokio::spawn(async move {
                let _ = crate::forge::finish(&c, &r2, &id2, &dir).await;
            });
            Ok(text(serde_json::to_string_pretty(&json!({
                "id": id, "tool": r.name, "dir": throng_harness::forge::home().join(&r.name),
                "next": "follow with throng_status (wait_seconds up to 600); when it finishes, throng_forged shows the installed binary"
            }))?))
        }
        "throng_objective_status" => {
            let repo = PathBuf::from(s("repo").unwrap_or_else(|| ".".into()));
            let mut v = objective_status(&repo, s("slug").as_deref())?;
            if let Some(id) = s("id") {
                let runs = OBJ_RUNS.lock().unwrap();
                v["run"] = runs.get(&id).cloned().ok_or_else(|| anyhow!("no objective run '{id}'"))?;
            }
            Ok(text(serde_json::to_string_pretty(&v)?))
        }
        "throng_objective_run" => {
            let repo = PathBuf::from(s("repo").unwrap_or_else(|| ".".into()));
            let cycles = a.get("cycles").and_then(|v| v.as_u64()).ok_or_else(|| anyhow!("cycles is required"))?.clamp(1, 1000);
            let slug = throng_harness::objective::resolve_slug(&repo, s("slug").as_deref())?;
            let id = format!("obj-{}-{}", slug, OBJ_RUNS.lock().unwrap().len() + 1);
            OBJ_RUNS.lock().unwrap().insert(id.clone(), json!({"state": "running", "slug": slug, "cycle": 0, "cycles": cycles}));
            let (id2, slug2) = (id.clone(), slug.clone());
            tokio::task::spawn_blocking(move || objective_loop(&repo, &slug2, &id2, cycles));
            Ok(text(serde_json::to_string_pretty(&json!({
                "id": id, "slug": slug, "cycles": cycles,
                "next": "poll with throng_objective_status (pass this id)"
            }))?))
        }
        "throng_decide_run" => {
            let root = PathBuf::from(s("repo").unwrap_or_else(|| ".".into()));
            let slug = s("slug").ok_or_else(|| anyhow!("slug is required"))?;
            let r = tokio::task::spawn_blocking(move || throng_harness::decide::run(&root, &slug)).await??;
            Ok(text(serde_json::to_string_pretty(&r)?))
        }
        "throng_discover_next" => {
            let root = PathBuf::from(s("repo").unwrap_or_else(|| ".".into()));
            let (h, b) = (a.get("hours").and_then(|x| x.as_f64()), a.get("budget_usd").and_then(|x| x.as_f64()));
            let r = tokio::task::spawn_blocking(move || throng_harness::discover::next(&root, h, b)).await??;
            Ok(text(serde_json::to_string_pretty(&r)?))
        }
        "throng_gate" => {
            let root = PathBuf::from(s("repo").unwrap_or_else(|| ".".into()));
            let need = |k: &str| s(k).ok_or_else(|| anyhow!("{k} is required"));
            let (slug, id, tag) = (need("slug")?, need("decision")?, need("tag")?);
            Ok(match tokio::task::spawn_blocking(move || throng_harness::decide::gate::check(&root, &slug, &id, &tag)).await? {
                Ok(ok) => text(serde_json::to_string_pretty(&ok)?),
                Err(e) => error_text(e.to_string()),
            })
        }
        "throng_forged" => Ok(text(serde_json::to_string_pretty(&crate::forge::listing())?)),
        "throng_knowledge" => {
            let repo = PathBuf::from(s("repo").ok_or_else(|| anyhow!("repo is required"))?);
            let mut v = core.knowledge(&repo).view();
            let n = a.get("attempts").and_then(|x| x.as_u64()).unwrap_or(15) as usize;
            if let Some(arr) = v["attempts"].as_array_mut() {
                arr.truncate(n);
            }
            Ok(text(serde_json::to_string_pretty(&v)?))
        }
        "throng_vault_search" | "throng_vault_read" => {
            let repo = PathBuf::from(s("repo").unwrap_or_else(|| ".".into()));
            let Some(v) = core.vault(&repo) else { return Ok(text("no vault configured: set [vault] paths in the user config or THRONG_VAULT")) };
            if name == "throng_vault_search" {
                Ok(text(v.tool_search(&s("query").ok_or_else(|| anyhow!("query is required"))?)))
            } else {
                Ok(text(v.tool_read(&s("path").ok_or_else(|| anyhow!("path is required"))?)))
            }
        }
        "throng_status" => {
            let wait = a.get("wait_seconds").and_then(|v| v.as_u64()).unwrap_or(0).min(600);
            Ok(text(serde_json::to_string_pretty(&status(core, s("id").as_deref(), wait).await?)?))
        }
        "throng_result" => {
            let sw = core.swarm(s("id").as_deref()).ok_or_else(|| anyhow!("no such swarm"))?;
            let r = core.result(&sw.id).ok_or_else(|| anyhow!("swarm {} is still {}; use throng_status with wait_seconds", sw.id, sw.snapshot.lock().status))?;
            let patch = core.patch_text(&sw.id);
            let verdict = {
                use throng_harness::session::{cost, verdict};
                let kind = sw.spec.provider.kind.clone();
                let c = verdict::Cost {
                    tokens_in: r.input_tokens,
                    tokens_out: r.tokens.saturating_sub(r.input_tokens + r.cache_read_tokens),
                    cache_read: r.cache_read_tokens,
                    cache_write: 0,
                    usd_list_equivalent: r.cost_usd,
                    billed_to: cost::billed_to(&kind).to_string(),
                };
                let files = patch.as_deref().map(verdict::files_in_patch).unwrap_or_default();
                let ok = r.status == "verified" && r.verified.as_ref().is_some_and(|v| v.ok);
                verdict::for_swarm(ok, r.verified.as_ref(), files, c, &format!("{kind}/{}", sw.spec.provider.model), r.wall_ms)
            };
            let v = json!({
                "id": r.id, "status": r.status, "winner": r.winner, "verified_agents": r.verified_agents, "agents": r.agents,
                "verified": r.verified, "applied": r.applied, "branch": r.branch, "wall_ms": r.wall_ms, "tokens": r.tokens, "cost_usd": r.cost_usd,
                "summary": r.summary, "run_dir": r.run_dir,
                "patch": patch.map(|p| clip(&p, 60_000)),
                "verdict": verdict,
            });
            Ok(text(serde_json::to_string_pretty(&v)?))
        }
        "throng_agent" => {
            let agent = s("agent").ok_or_else(|| anyhow!("agent is required"))?;
            let v = core.call("agent", json!({"id": s("id"), "agent": agent})).await?;
            let last = a.get("last").and_then(|v| v.as_u64()).unwrap_or(40) as usize;
            let items = v["items"].as_array().cloned().unwrap_or_default();
            let skip = items.len().saturating_sub(last);
            let lines: Vec<String> = items[skip..]
                .iter()
                .map(|it| match it["kind"].as_str().unwrap_or("") {
                    "text" => format!("[text] {}", clip(it["text"].as_str().unwrap_or("").trim(), 1500)),
                    "tool" => {
                        format!(
                            "[tool {}] {} -> {}{}",
                            it["name"].as_str().unwrap_or(""),
                            clip(it["args"].as_str().unwrap_or(""), 300),
                            match it["ok"].as_bool() {
                                Some(true) => "ok: ",
                                Some(false) => "error: ",
                                None => "(running)",
                            },
                            clip(it["result"].as_str().unwrap_or(""), 800)
                        ) + &it["diff"].as_str().map(|d| format!("\n{}", clip(d, 3000))).unwrap_or_default()
                    }
                    "check" => format!("[check] {}", it["check"]["summary"].as_str().unwrap_or("")),
                    "state" => format!("[state] {} {}", it["state"].as_str().unwrap_or(""), it["detail"].as_str().unwrap_or("")),
                    "guard" => format!("[guard] {}", it["event"]["detail"].as_str().unwrap_or("")),
                    "task" => format!("[task] {}", it["task"].as_str().unwrap_or("")),
                    "done" => format!("[done] {} {}", it["state"].as_str().unwrap_or(""), it["summary"].as_str().unwrap_or("")),
                    k => format!("[{k}]"),
                })
                .collect();
            let row = &v["row"];
            Ok(text(format!(
                "{} ({}) state={} steps={} tokens={}\n\n{}",
                agent,
                row["role"].as_str().unwrap_or("?"),
                row["state"].as_str().unwrap_or("?"),
                row["steps"],
                row["tokens"],
                lines.join("\n\n")
            )))
        }
        "throng_apply" => {
            let files = core.apply(s("id").as_deref())?;
            Ok(text(format!("applied to the working tree: {}", files.join(", "))))
        }
        "throng_stop" => {
            let sw = core.swarm(s("id").as_deref()).ok_or_else(|| anyhow!("no such swarm"))?;
            sw.stop();
            Ok(text(format!("stopping swarm {}", sw.id)))
        }
        "throng_verify" => {
            let repo = PathBuf::from(s("repo").ok_or_else(|| anyhow!("repo is required"))?);
            let t0 = std::time::Instant::now();
            let (r, origin) = match core.engine_check_sourced(&repo, s("profile").as_deref(), "claude").await {
                Ok(x) => x,
                Err(e) => match e.downcast_ref::<crate::core::NoCheck>() {
                    // No check to run: nothing was checked, nothing failed.
                    Some(nc) => {
                        return Ok(with_verdict(text(format!("{}\n\nNothing ran, so nothing is verified.", nc.0)), &no_check_verdict(&nc.0, uncommitted(&repo), t0.elapsed().as_millis() as u64)))
                    }
                    None => return Err(e),
                },
            };
            let verdict = verify_verdict(&r, &origin, uncommitted(&repo), t0.elapsed().as_millis() as u64);
            let mut out = format!("{}\n", r.summary);
            for u in &r.units {
                out.push_str(&format!(
                    "\n{} {}  exit {}  {} passed, {} failed{}{}",
                    if u.ok { "ok  " } else { "FAIL" },
                    u.unit,
                    u.exit_code,
                    u.passed,
                    u.failed,
                    if u.cached { "  (cached)" } else { "" },
                    if u.flaky.is_empty() { String::new() } else { format!("  flaky: {}", u.flaky.join(", ")) }
                ));
                if !u.ok {
                    if !u.failing.is_empty() {
                        out.push_str(&format!("\n  failing: {}", u.failing.join(", ")));
                    }
                    out.push_str(&format!("\n  output tail:\n{}", u.output_tail.lines().map(|l| format!("    {l}")).collect::<Vec<_>>().join("\n")));
                }
            }
            Ok(with_verdict(if r.ok { text(out) } else { error_text(out) }, &verdict))
        }
        "throng_env" => Ok(text(serde_json::to_string_pretty(&core.env_info().await)?)),
        other => Err(anyhow!("unknown tool {other}")),
    }
}

async fn dispatch(core: &Arc<Core>, method: &str, params: &Value) -> std::result::Result<Value, Value> {
    match method {
        "initialize" => Ok(initialize(params)),
        "server/discover" => Ok(discover()),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({"tools": tools()})),
        "tools/call" => {
            let name = params["name"].as_str().unwrap_or("").to_string();
            let args = params.get("arguments").cloned().unwrap_or(json!({}));
            Ok(match call(core, &name, &args).await {
                Ok(v) => v,
                Err(e) => error_text(format!("{e:#}")),
            })
        }
        "resources/list" => Ok(json!({"resources": []})),
        "resources/templates/list" => Ok(json!({"resourceTemplates": []})),
        "prompts/list" => Ok(json!({"prompts": prompts()})),
        "prompts/get" => get_prompt(params),
        m => Err(json!({"code": -32601, "message": format!("method not found: {m}")})),
    }
}

/// One JSON-RPC request: its reply, with the fields its protocol revision requires.
async fn reply(core: &Arc<Core>, id: Value, method: &str, params: &Value) -> Value {
    let era = match era_of(params) {
        Ok(e) => e,
        Err(e) => return json!({"jsonrpc": "2.0", "id": id, "error": e}),
    };
    match dispatch(core, method, params).await {
        Ok(mut r) => {
            if era == Era::Modern {
                modernize(method, &mut r);
            }
            json!({"jsonrpc": "2.0", "id": id, "result": r})
        }
        Err(e) => json!({"jsonrpc": "2.0", "id": id, "error": e}),
    }
}

pub async fn serve(data_dir: Option<PathBuf>) -> Result<i32> {
    let core = Core::new(data_dir);
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    // One writer so concurrent tool calls never interleave on stdout.
    let writer = tokio::spawn(async move {
        let mut out = tokio::io::stdout();
        while let Some(m) = rx.recv().await {
            if out.write_all(m.as_bytes()).await.is_err() || out.write_all(b"\n").await.is_err() || out.flush().await.is_err() {
                break;
            }
        }
    });
    // Requests in flight, by JSON id, so notifications/cancelled can stop them.
    let inflight: Arc<parking_lot::Mutex<std::collections::HashMap<String, tokio::task::AbortHandle>>> = Default::default();
    while let Ok(Some(line)) = lines.next_line().await {
        let line = line.trim().to_string();
        if line.is_empty() {
            continue;
        }
        let msg: Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(e) => {
                let _ = tx.send(json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": format!("parse error: {e}")}}).to_string());
                continue;
            }
        };
        let id = msg.get("id").cloned();
        let method = msg.get("method").and_then(|m| m.as_str()).unwrap_or("").to_string();
        let params = msg.get("params").cloned().unwrap_or(Value::Null);
        let Some(id) = id else {
            // Notifications need no reply; a cancel stops its request, which then never answers.
            if method == "notifications/cancelled" {
                if let Some(h) = params.get("requestId").and_then(|r| inflight.lock().remove(&r.to_string())) {
                    h.abort();
                }
            }
            continue;
        };
        let core = core.clone();
        let tx = tx.clone();
        let key = id.to_string();
        let done = inflight.clone();
        let k2 = key.clone();
        // Tool calls can block (throng_status wait_seconds), so each request runs on its own task.
        let task = tokio::spawn(async move {
            let out = reply(&core, id, &method, &params).await;
            done.lock().remove(&k2);
            let _ = tx.send(out.to_string());
        });
        inflight.lock().insert(key.clone(), task.abort_handle());
        if task.is_finished() {
            inflight.lock().remove(&key);
        }
    }
    drop(tx);
    let _ = writer.await;
    Ok(0)
}

#[cfg(test)]
mod decide_tests {
    use super::*;

    #[test]
    fn tool_schemas_list_the_decide_tools() {
        let t = tools();
        let tool = |n: &str| t.as_array().unwrap().iter().find(|x| x["name"] == n).cloned().unwrap();
        assert_eq!(tool("throng_decide_run")["inputSchema"]["required"], json!(["slug"]));
        assert_eq!(tool("throng_discover_next")["inputSchema"]["required"], serde_json::Value::Null);
        assert_eq!(tool("throng_gate")["inputSchema"]["required"], json!(["slug", "decision", "tag"]));
    }
}

#[cfg(test)]
mod objective_tests {
    use super::*;

    #[test]
    fn tool_schemas_list_the_objective_tools() {
        let t = tools();
        let names: Vec<&str> = t.as_array().unwrap().iter().filter_map(|x| x["name"].as_str()).collect();
        assert!(names.contains(&"throng_objective_status"));
        assert!(names.contains(&"throng_objective_run"));
        let run = t.as_array().unwrap().iter().find(|x| x["name"] == "throng_objective_run").unwrap();
        assert_eq!(run["inputSchema"]["required"], json!(["cycles"]));
    }
}

#[cfg(test)]
mod protocol_tests {
    use super::*;

    fn meta(v: &str) -> Value {
        json!({"_meta": {META_VERSION: v, META_CLIENT_CAPS: {}}})
    }

    #[test]
    fn eras_and_versions() {
        assert_eq!(era_of(&json!({})), Ok(Era::Legacy));
        assert_eq!(era_of(&Value::Null), Ok(Era::Legacy));
        assert_eq!(era_of(&meta("2026-07-28")), Ok(Era::Modern));
        assert_eq!(era_of(&meta("2025-06-18")), Ok(Era::Legacy));
        let e = era_of(&meta("1900-01-01")).unwrap_err();
        assert_eq!(e["code"], -32022);
        assert_eq!(e["data"]["requested"], "1900-01-01");
        assert_eq!(e["data"]["supported"][0], "2026-07-28");
        assert!(e["data"]["supported"].as_array().unwrap().contains(&json!("2025-06-18")));
        let e = era_of(&json!({"_meta": {META_VERSION: "2026-07-28"}})).unwrap_err();
        assert_eq!(e["code"], -32602);
    }

    #[test]
    fn initialize_negotiates() {
        assert_eq!(initialize(&json!({"protocolVersion": "2025-06-18"}))["protocolVersion"], "2025-06-18");
        assert_eq!(initialize(&json!({"protocolVersion": "2024-11-05"}))["protocolVersion"], "2024-11-05");
        assert_eq!(initialize(&json!({"protocolVersion": "2099-01-01"}))["protocolVersion"], "2025-06-18");
        // The stateless revision has no handshake: an `initialize` asking for it gets a handshake revision.
        assert_eq!(initialize(&json!({"protocolVersion": "2026-07-28"}))["protocolVersion"], "2025-06-18");
    }

    #[test]
    fn modern_results_carry_required_fields() {
        let mut r = json!({"tools": []});
        modernize("tools/list", &mut r);
        assert_eq!(r["resultType"], "complete");
        assert_eq!(r["ttlMs"], LIST_TTL_MS);
        assert_eq!(r["cacheScope"], "public");
        assert_eq!(r["_meta"][META_SERVER_INFO]["name"], "throng");
        let mut c = json!({"content": []});
        modernize("tools/call", &mut c);
        assert_eq!(c["resultType"], "complete");
        assert!(c.get("ttlMs").is_none());
        let d = discover();
        assert_eq!(d["supportedVersions"][0], "2026-07-28");
        assert!(d["capabilities"]["tools"].is_object());
    }

    #[test]
    fn prompts_fill_arguments() {
        let all = prompts();
        let names: Vec<&str> = all.as_array().unwrap().iter().filter_map(|p| p["name"].as_str()).collect();
        assert_eq!(names, vec!["verify", "swarm"]);
        let v = get_prompt(&json!({"name": "swarm", "arguments": {"goal": "make the tests pass", "repo": "/r"}})).unwrap();
        let text = v["messages"][0]["content"]["text"].as_str().unwrap();
        assert!(text.contains("throng_swarm") && text.contains("make the tests pass") && text.contains("/r"), "{text}");
        assert_eq!(get_prompt(&json!({"name": "swarm"})).unwrap_err()["code"], -32602);
        assert_eq!(get_prompt(&json!({"name": "nope"})).unwrap_err()["code"], -32602);
        assert!(get_prompt(&json!({"name": "verify"})).unwrap()["messages"][0]["content"]["text"].as_str().unwrap().contains("throng_verify"));
    }
}
