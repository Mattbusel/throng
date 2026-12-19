//! The agent loop. Each agent is one lightweight Tokio task: think (model
//! call through the global scheduler), act (tools), repeat, then get
//! verified by the engine. Nothing here blocks a thread.

use crate::compact;
use crate::events::{AgentState, CheckBrief, SwarmEvent};
use crate::llm::sched::{BudgetState, LlmError, LlmScheduler};
use crate::llm::{ChatRequest, Message, ToolCall, ToolSpec};
use crate::swarm::{changed_between, measurable_gain};
use crate::tools::{self, Emit, ToolCtx};
use regex::Regex;
use serde_json::Value;
use std::sync::{Arc, OnceLock};
use std::time::Instant;
use throng_engine::proc::tokio_util_cancel::Token;
use throng_engine::tree::WorkspaceState;
use throng_engine::{CheckResult, Engine, Priority, Project};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Role {
    Worker,
    Planner,
    Reflector,
    Reviewer,
    /// Reads the goal and the repo once and writes the shared localization brief.
    Explorer,
}

impl Role {
    pub fn as_str(&self) -> &'static str {
        match self {
            Role::Worker => "worker",
            Role::Planner => "planner",
            Role::Reviewer => "reviewer",
            Role::Reflector => "reflector",
            Role::Explorer => "explorer",
        }
    }
}

#[derive(Clone)]
pub struct AgentSpec {
    pub id: String,
    pub idx: usize,
    pub role: Role,
    pub goal: String,
    pub task: String,
    pub start: WorkspaceState,
    pub scope: Vec<String>,
    pub temperature: Option<f32>,
    pub seed: Option<u64>,
    pub max_steps: usize,
    pub verify: bool,
    pub context: String,
    /// The task is only done if the agent changed something (improvement
    /// work: "the tests still pass" is trivially true for doing nothing).
    pub require_change: bool,
    /// Target mode: the grade at the start of the round. The agent's work is
    /// verified only if more tests pass and no passing test breaks.
    pub target: Option<Arc<Grade>>,
    /// Path prefixes the agent may write (empty: anywhere the guard allows).
    pub writable: Vec<String>,
    /// Per-agent notes that must stay out of the shared prefix: the project
    /// knowledge briefing (which differs per agent through the lesson holdout)
    /// and tool-request news. Sent with the agent's own task.
    pub notes: String,
    /// The repository map rendered once for the whole swarm (focused on the
    /// goal) and reused by every worker. None: render it here.
    pub repo_map: Option<Arc<str>>,
    /// The approach this worker is told to take (per-agent part of the prompt).
    pub strategy: Option<crate::strategy::Strategy>,
    /// The shared localization brief (rendered); sent right after the shared prefix.
    pub brief: Option<Arc<str>>,
}

/// The failing tests a non-cargo runner's output names (first runner format
/// that names any).
fn failing_in_output(out: &str) -> Vec<String> {
    use crate::runner::{classify, RunnerKind, Status};
    for kind in [RunnerKind::Pytest, RunnerKind::Unittest, RunnerKind::SympyBinTest, RunnerKind::Npm, RunnerKind::Go] {
        let v: Vec<String> = classify(kind, out).into_iter().filter(|t| matches!(t.status, Status::AssertFail | Status::Error)).map(|t| t.name).collect();
        if !v.is_empty() {
            return v;
        }
    }
    vec![]
}

/// A test-suite score: how many tests pass and which fail.
#[derive(Clone, Debug, Default)]
pub struct Grade {
    pub passed: u64,
    pub failing: std::collections::BTreeSet<String>,
    /// False when the suite did not build or run at all.
    pub ran: bool,
}

impl Grade {
    pub fn of(r: &CheckResult) -> Grade {
        let c = r.counts();
        let mut failing = std::collections::BTreeSet::new();
        for u in &r.units {
            failing.extend(u.failing.iter().cloned());
            if u.ok || !u.failing.is_empty() {
                continue;
            }
            // The engine names failing tests from cargo's output only. Name
            // other runners' failures from their output (pytest, unittest and
            // Django, SymPy, jest, go), so a newly failing test is never taken
            // for one that failed before; failures no runner names count by
            // number, so more of them is never "unchanged".
            let named = failing_in_output(&u.output);
            if !named.is_empty() {
                failing.extend(named);
            } else if let Some(n) = u.counts.as_ref().filter(|n| n.failed > 0) {
                failing.insert(format!("{}: {} failing test(s) not named in its output", u.unit, n.failed));
            }
        }
        let ran = r.units.iter().any(|u| u.counts.is_some());
        Grade { passed: c.passed as u64, failing, ran }
    }

    /// Does `after` hold the line over this baseline: the suite ran and no
    /// test that passed here now fails? Pre-existing failures are tolerated.
    pub fn held_by(&self, after: &Grade) -> (bool, String) {
        let broke: Vec<&String> = after.failing.iter().filter(|t| !self.failing.contains(*t)).collect();
        let ok = after.ran && broke.is_empty();
        let mut d = String::new();
        if !after.ran {
            d.push_str("the test suite did not build or run");
        }
        if !broke.is_empty() {
            if !d.is_empty() {
                d.push_str("; ");
            }
            d.push_str(&format!("newly failing: {}", broke.iter().take(8).map(|s| s.as_str()).collect::<Vec<_>>().join(", ")));
        }
        (ok, d)
    }

    /// Is `after` progress over `self`: more tests pass, and none that passed now fails?
    pub fn improved_by(&self, after: &Grade) -> (bool, String) {
        let broke: Vec<&String> = after.failing.iter().filter(|t| !self.failing.contains(*t)).collect();
        let ok = after.ran && after.passed > self.passed && broke.is_empty();
        let mut d = format!("tests passing {} -> {}", self.passed, after.passed);
        if !after.ran {
            d.push_str(", the test suite did not build or run");
        }
        if !broke.is_empty() {
            d.push_str(&format!(", newly failing: {}", broke.iter().take(8).map(|s| s.as_str()).collect::<Vec<_>>().join(", ")));
        }
        (ok, d)
    }
}

#[derive(Clone)]
pub struct Runtime {
    pub sched: Arc<LlmScheduler>,
    pub lane: String,
    pub model: String,
    pub native_tools: bool,
    pub num_ctx: Option<u32>,
    pub max_tokens: u32,
    pub budget: Arc<BudgetState>,
    pub engine: Engine,
    pub project: Arc<Project>,
    pub guard: Arc<crate::guard::Guard>,
    pub bus: Arc<crate::bus::Bus>,
    pub emit: Emit,
    pub cancel: Token,
    pub speculate: bool,
    pub stream_tokens: bool,
    pub requests: Option<Arc<crate::requests::ToolRequests>>,
    /// Obsidian vault: adds the read-only `vault_search` and `vault_read` tools.
    pub vault: Option<Arc<crate::vault::Vault>>,
}

#[derive(Clone)]
pub struct AgentResult {
    pub id: String,
    pub role: Role,
    pub state: AgentState,
    pub summary: String,
    pub final_state: WorkspaceState,
    pub check: Option<CheckResult>,
    pub steps: usize,
    pub tokens: u64,
    pub files_changed: usize,
    pub added: usize,
    pub removed: usize,
    pub error: Option<String>,
    pub wall_ms: u64,
    pub transcript: Vec<Message>,
    /// What the agent said it learned (finish.lessons).
    pub lessons: Vec<String>,
    /// Name of the strategy the worker was given, if any.
    pub strategy: Option<String>,
}

const TEXT_PROTOCOL: &str = r#"To use a tool, write a block exactly like this (JSON arguments, one block per call):
<tool name="read_file">{"path": "src/lib.rs"}</tool>
You may use up to 4 tool blocks in one reply. After each reply you will receive the results.
Every block runs for real: throng executes it and returns its output. Any built-in tools of your own are switched off; these replace them.
Tools:
"#;

fn system_prompt(spec: &AgentSpec, rt: &Runtime) -> String {
    let role = match spec.role {
        Role::Worker => "You are a focused software engineer agent. Complete your task with small, correct edits.",
        Role::Planner => "You are the planner. Read enough of the repository to split the goal into independent work items that different agents can do in parallel without editing the same files. Do not edit files. Call finish with `summary` set to a JSON array of work items, each a short self-contained instruction naming the file(s) it touches.",
        Role::Reflector => "You are the reflector. You read what the agents of the last round tried, what the verification engine said, and the code, and you write down durable lessons that will make the next round's agents succeed more often: where things live, conventions the code follows, traps that made agents fail and how to avoid them. Do not edit files. Each lesson must be a specific, checkable fact about this repository, not general advice. Call finish with `summary` set to a JSON array of lesson strings.",
        Role::Explorer => "You are the explorer. Localize the goal for the workers that follow: read the repository map in your task, search and read only what you need, and do not edit files. Finish by calling finish with `summary` set to ONLY a JSON object {\"files\":[{\"path\",\"why\"}],\"symbols\":[{\"path\",\"name\",\"line\"}],\"root_cause\":\"...\",\"plan\":\"...\",\"tests_to_run\":[...]} (at most ~800 tokens; real paths and line numbers only).",
        Role::Reviewer => "You are the reviewer. The workers' changes are already applied to your workspace. Run `check`, read the diffs of changed files, fix any problems with small edits, and make sure the check passes before you finish.",
    };
    // Workers of one swarm share this prompt byte for byte (their id, task and
    // notes come later, in the per-agent message), so providers cache it once
    // for all of them. Single-agent roles keep their id here.
    let who = if spec.role == Role::Worker {
        "You are one worker agent in a throng swarm. Workers are named `agent w-<n>`; your own id and task come in the last message.".to_string()
    } else {
        format!("You are agent {} in a throng swarm.", spec.id)
    };
    let mut s = format!(
        "{role}\n{who} You work in your own isolated copy of the repository; other agents cannot see your edits until the swarm merges verified work.\n\nRules:\n- Explore with repo_map, list_files, search and read_file before editing. Keep edits minimal and on task.\n- `check` runs the project's real build and tests through the verification engine (results are cached by content, so repeating it is cheap). Never claim tests pass unless `check` said PASS.\n- Commands run offline. git push, the GitHub CLI, network tools and secret files are blocked by the guard; do not try to work around it.\n- If an open-source tool you know of would make the task much easier and it is not installed, call request_tool once with its name, why, and install command; the user decides. Do not wait for it.\n- When you are done, call finish with a short summary of what you changed and why.\n"
    );
    if !rt.native_tools {
        s.push_str("\n");
        s.push_str(TEXT_PROTOCOL);
        let mut all = tools::specs();
        if rt.vault.is_some() {
            all.extend(tools::vault_specs());
        }
        for t in all {
            let props = t.parameters["properties"].as_object().map(|o| o.keys().cloned().collect::<Vec<_>>().join(", ")).unwrap_or_default();
            s.push_str(&format!("- {}({}): {}\n", t.name, props, t.description));
        }
    }
    s.push_str(&format!(
        "\nRepository: {} ({:?} project). Check profiles: {}.\n",
        rt.project.name,
        rt.project.kind,
        rt.project.profiles.iter().map(|p| p.name.as_str()).collect::<Vec<_>>().join(", ")
    ));
    if spec.role == Role::Worker {
        match &spec.repo_map {
            Some(m) => s.push_str(m),
            None => s.push_str(&repo_map_section(&spec.start, &spec.goal, crate::repomap::DEFAULT_PROMPT_TOKENS)),
        }
    }
    if !spec.context.is_empty() {
        s.push_str(&format!("\n{}\n", spec.context));
    }
    s
}

/// The opening of every agent's conversation, in cache order: (1) the shared
/// system prompt, (2) the shared swarm goal (a cache breakpoint ends each of
/// these), then (3) the part that differs per agent: id, task, scope, notes.
pub fn initial_messages(spec: &AgentSpec, rt: &Runtime) -> Vec<Message> {
    let mut own = format!("You are agent {}.\n\nYour task: {}", spec.id, spec.task);
    if !spec.scope.is_empty() {
        own.push_str(&format!("\n\nYour scope (files you own): {}", spec.scope.join(", ")));
    }
    if let Some(s) = &spec.strategy {
        own.push_str(&format!("\n\n{}", s.text));
    }
    if !spec.notes.trim().is_empty() {
        own.push_str(&format!("\n\n{}", spec.notes.trim()));
    }
    let mut v = vec![Message::system(system_prompt(spec, rt)), Message::user(format!("Goal of the swarm: {}", spec.goal)).cached()];
    if let Some(b) = &spec.brief {
        v.push(Message::user(b.to_string()));
    }
    v.push(Message::user(own));
    v
}

/// A short repository map for a system prompt, focused on the task: the
/// files and identifiers it names rank first. Empty if nothing maps.
pub fn repo_map_section(state: &WorkspaceState, focus: &str, max_tokens: usize) -> String {
    let map = crate::repomap::RepoMap::from_state(state).render(focus, max_tokens);
    if map.is_empty() {
        return String::new();
    }
    format!("\nRepository map (most important symbols first, `line: signature`; call repo_map with a focus for more):\n{map}")
}

fn tool_block_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r#"(?s)<tool\s+name\s*=\s*["']?([A-Za-z_]+)["']?\s*>(.*?)</tool>"#).unwrap())
}

fn hermes_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r#"(?s)<tool_call>\s*(\{.*?\})\s*</tool_call>|```(?:json)?\s*(\{.*?\})\s*```"#).unwrap())
}

/// Escape raw control characters that small models leave inside JSON strings.
pub fn repair_json(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 16);
    let mut in_str = false;
    let mut esc = false;
    for c in s.chars() {
        if in_str {
            if esc {
                esc = false;
                out.push(c);
                continue;
            }
            match c {
                '\\' => {
                    esc = true;
                    out.push(c);
                }
                '"' => {
                    in_str = false;
                    out.push(c);
                }
                '\n' => out.push_str("\\n"),
                '\r' => {}
                '\t' => out.push_str("\\t"),
                c => out.push(c),
            }
        } else {
            if c == '"' {
                in_str = true;
            }
            out.push(c);
        }
    }
    out
}

fn parse_json_lenient(s: &str) -> Option<Value> {
    let s = s.trim();
    serde_json::from_str(s).ok().or_else(|| serde_json::from_str(&repair_json(s)).ok()).or_else(|| salvage_args(s))
}

/// Tool argument names the harness knows. Used to recover arguments from
/// JSON a model broke, most often with an unescaped quote inside a string
/// (`"new": "format!(\"a {}", x)"`): a value is taken to run up to where the
/// next known key starts, not up to the first bare quote.
const ARG_KEYS: &[&str] =
    &["path", "old", "new", "code", "content", "pattern", "glob", "command", "summary", "text", "to", "profile", "query", "lessons", "start", "end", "limit", "focus", "max_tokens"];

fn salvage_args(s: &str) -> Option<Value> {
    static KEY: OnceLock<Regex> = OnceLock::new();
    let re = KEY.get_or_init(|| Regex::new(&format!(r#""({})"\s*:\s*"#, ARG_KEYS.join("|"))).unwrap());
    let hits: Vec<(usize, usize, String)> = re
        .captures_iter(s)
        .map(|c| {
            let m = c.get(0).unwrap();
            (m.start(), m.end(), c[1].to_string())
        })
        .collect();
    if hits.is_empty() {
        return None;
    }
    let mut obj = serde_json::Map::new();
    for (i, (_, vstart, key)) in hits.iter().enumerate() {
        // The value ends just before the separator that precedes the next key,
        // or before the object's closing brace.
        let limit = hits.get(i + 1).map(|h| h.0).unwrap_or_else(|| s.rfind('}').unwrap_or(s.len()));
        if limit <= *vstart {
            continue;
        }
        let mut raw = s[*vstart..limit].trim_end();
        raw = raw.strip_suffix(',').unwrap_or(raw).trim_end();
        if let Some(inner) = raw.strip_prefix('"') {
            let inner = inner.strip_suffix('"').unwrap_or(inner);
            // Escape bare quotes, keep existing escapes, then decode as JSON.
            let mut fixed = String::with_capacity(inner.len() + 8);
            let mut esc = false;
            for ch in inner.chars() {
                if esc {
                    fixed.push(ch);
                    esc = false;
                } else if ch == '\\' {
                    fixed.push(ch);
                    esc = true;
                } else if ch == '"' {
                    fixed.push_str("\\\"");
                } else {
                    fixed.push(ch);
                }
            }
            let decoded = serde_json::from_str::<String>(&repair_json(&format!("\"{fixed}\""))).ok()?;
            obj.insert(key.clone(), Value::String(decoded));
        } else if let Ok(v) = serde_json::from_str::<Value>(raw) {
            obj.insert(key.clone(), v);
        }
    }
    if obj.is_empty() {
        None
    } else {
        Some(Value::Object(obj))
    }
}

/// Tool calls written as text (for models without reliable native tool calling).
pub fn parse_text_calls(text: &str, start_id: usize) -> Vec<ToolCall> {
    let mut out = Vec::new();
    for (i, c) in tool_block_re().captures_iter(text).enumerate() {
        let name = c[1].to_string();
        let args = parse_json_lenient(&c[2]).unwrap_or_else(|| serde_json::json!({ "_malformed": c[2].chars().take(300).collect::<String>() }));
        out.push(ToolCall { id: format!("t{}", start_id + i), name, args });
    }
    if out.is_empty() {
        // Small models often drop the closing </tool>. Accept an opening tag
        // followed by one complete JSON object.
        static OPEN: OnceLock<Regex> = OnceLock::new();
        let open = OPEN.get_or_init(|| Regex::new(r#"<tool\s+name\s*=\s*["']?([A-Za-z_]+)["']?\s*>"#).unwrap());
        for (i, m) in open.captures_iter(text).enumerate() {
            let end = m.get(0).map(|x| x.end()).unwrap_or(0);
            if let Some(obj) = first_json_object(&text[end..]) {
                if let Some(args) = parse_json_lenient(obj) {
                    out.push(ToolCall { id: format!("t{}", start_id + i), name: m[1].to_string(), args });
                }
            }
        }
    }
    if out.is_empty() {
        for (i, c) in hermes_re().captures_iter(text).enumerate() {
            let body = c.get(1).or(c.get(2)).map(|m| m.as_str()).unwrap_or("");
            if let Some(v) = parse_json_lenient(body) {
                let name = v.get("name").or(v.get("tool")).and_then(|x| x.as_str()).unwrap_or("").to_string();
                let args = v.get("arguments").or(v.get("args")).or(v.get("parameters")).cloned().unwrap_or(Value::Object(Default::default()));
                let args = match args {
                    Value::String(s) => parse_json_lenient(&s).unwrap_or(Value::Object(Default::default())),
                    a => a,
                };
                if !name.is_empty() {
                    out.push(ToolCall { id: format!("t{}", start_id + i), name, args });
                }
            }
        }
    }
    if out.is_empty() {
        out = parse_loose_calls(text, start_id);
    }
    out.truncate(4);
    out
}

/// Tool calls in the shapes bigger local models improvise instead of the
/// documented one (seen from qwen3-coder), accepted only for known tool names:
///   <tool read_file>{"path": "a"}</tool>      <tool read_file={"path": "a"}></tool>
///   <tool read_file path="a" start="3">       <function=read_file><parameter=path>a</parameter></function>
///   <check profile="test"></check>            <read_file path="a"/>
///   <read_file>{"path": "a"}</read_file>     <edit_file><path>a</path><old>x</old><new>y</new></edit_file>
fn parse_loose_calls(text: &str, start_id: usize) -> Vec<ToolCall> {
    static TAG: OnceLock<Regex> = OnceLock::new();
    static ATTR: OnceLock<Regex> = OnceLock::new();
    static FUNC: OnceLock<Regex> = OnceLock::new();
    static PARAM: OnceLock<Regex> = OnceLock::new();
    let mut known: Vec<String> = tools::specs().into_iter().chain(tools::vault_specs()).map(|t| t.name.to_string()).collect();
    known.extend(crate::session::tools::lead_specs(crate::session::Mode::Ask).into_iter().map(|t| t.name));
    let mut out = Vec::new();
    let push = |name: &str, args: Value, out: &mut Vec<ToolCall>| {
        if known.iter().any(|k| k == name) {
            out.push(ToolCall { id: format!("t{}", start_id + out.len()), name: name.to_string(), args });
        }
    };

    let tag = TAG.get_or_init(|| Regex::new(r#"<tool\s+([A-Za-z_]+)\s*(=?)"#).unwrap());
    let attr = ATTR.get_or_init(|| Regex::new(r#"([A-Za-z_]+)\s*=\s*(?:"((?:[^"\\]|\\.)*)"|'([^']*)'|([^\s>]+))"#).unwrap());
    for c in tag.captures_iter(text) {
        let name = &c[1];
        let rest = &text[c.get(0).unwrap().end()..];
        let args = if &c[2] == "=" {
            // <tool name={json}>
            first_json_object(rest).and_then(parse_json_lenient)
        } else {
            let close = rest.find('>').unwrap_or(rest.len());
            let attrs: serde_json::Map<String, Value> = attr
                .captures_iter(&rest[..close])
                .map(|a| {
                    let v = a.get(2).or(a.get(3)).or(a.get(4)).map(|m| m.as_str()).unwrap_or("");
                    let v = serde_json::from_str::<Value>(v).ok().filter(|x| x.is_number()).unwrap_or_else(|| Value::String(v.replace("\\\"", "\"")));
                    (a[1].to_string(), v)
                })
                .collect();
            if !attrs.is_empty() {
                Some(Value::Object(attrs))
            } else {
                // <tool name>{json}</tool>, or a bare call with no arguments
                let body = &rest[(close + 1).min(rest.len())..];
                let body = &body[..body.find("</tool>").unwrap_or(body.len())];
                match first_json_object(body) {
                    Some(o) => parse_json_lenient(o),
                    None if body.trim().is_empty() => Some(Value::Object(Default::default())),
                    None => None,
                }
            }
        };
        let args = args.unwrap_or_else(|| serde_json::json!({ "_malformed": rest.chars().take(300).collect::<String>() }));
        push(name, args, &mut out);
    }

    if out.is_empty() {
        let func = FUNC.get_or_init(|| Regex::new(r#"(?s)<function=([A-Za-z_]+)>(.*?)(?:</function>|$)"#).unwrap());
        let param = PARAM.get_or_init(|| Regex::new(r#"(?s)<parameter=([A-Za-z_]+)>\n?(.*?)\n?</parameter>"#).unwrap());
        for c in func.captures_iter(text) {
            let args: serde_json::Map<String, Value> = param
                .captures_iter(&c[2])
                .map(|p| {
                    let v = &p[2];
                    let v = serde_json::from_str::<Value>(v.trim()).ok().filter(|x| x.is_number() || x.is_array()).unwrap_or_else(|| Value::String(v.to_string()));
                    (p[1].to_string(), v)
                })
                .collect();
            push(&c[1], Value::Object(args), &mut out);
        }
    }

    if out.is_empty() {
        // Claude's own tool-call markup, which Claude models write out as text when
        // their native tools are off (the claude-code lane):
        //   <invoke name="run"><parameter name="command">ls</parameter></invoke>
        static INVOKE: OnceLock<Regex> = OnceLock::new();
        static IPARAM: OnceLock<Regex> = OnceLock::new();
        let invoke = INVOKE.get_or_init(|| Regex::new(r#"(?s)<invoke\s+name\s*=\s*["']([A-Za-z_]+)["']\s*>(.*?)(?:</invoke>|$)"#).unwrap());
        let iparam = IPARAM.get_or_init(|| Regex::new(r#"(?s)<parameter\s+name\s*=\s*["']([A-Za-z_]+)["']\s*>(.*?)</parameter>"#).unwrap());
        for c in invoke.captures_iter(text) {
            let args: serde_json::Map<String, Value> = iparam
                .captures_iter(&c[2])
                .map(|p| {
                    let v = &p[2];
                    let v = serde_json::from_str::<Value>(v.trim()).ok().filter(|x| x.is_number() || x.is_array() || x.is_object() || x.is_boolean()).unwrap_or_else(|| Value::String(v.to_string()));
                    (p[1].to_string(), v)
                })
                .collect();
            push(&c[1], Value::Object(args), &mut out);
        }
    }

    if out.is_empty() {
        // The tool name as the tag: attributes, a JSON body or one child tag per argument.
        static NAMED: OnceLock<Regex> = OnceLock::new();
        static CHILD: OnceLock<Regex> = OnceLock::new();
        let named = NAMED.get_or_init(|| Regex::new(r#"<([a-z_]+)((?:\s+[A-Za-z_]+\s*=\s*(?:"[^"]*"|'[^']*'))*)\s*(/?)>"#).unwrap());
        let child = CHILD.get_or_init(|| {
            Regex::new(
                r#"(?s)<([a-z_]+)>
?(.*?)
?</([a-z_]+)>"#,
            )
            .unwrap()
        });
        let mut pos = 0;
        while let Some(c) = named.captures_at(text, pos) {
            let m = c.get(0).unwrap();
            pos = m.end();
            let name = c[1].to_string();
            if !known.iter().any(|k| *k == name) {
                continue;
            }
            let mut args: serde_json::Map<String, Value> = attr
                .captures_iter(c.get(2).map(|x| x.as_str()).unwrap_or(""))
                .map(|a| {
                    let v = a.get(2).or(a.get(3)).or(a.get(4)).map(|m| m.as_str()).unwrap_or("");
                    let v = serde_json::from_str::<Value>(v).ok().filter(|x| x.is_number()).unwrap_or_else(|| Value::String(v.to_string()));
                    (a[1].to_string(), v)
                })
                .collect();
            if &c[3] != "/" {
                let close = format!("</{name}>");
                let Some(end) = text[pos..].find(&close) else { continue };
                let body = &text[pos..pos + end];
                pos += end + close.len();
                let json_body = if body.trim_start().starts_with('{') { first_json_object(body).and_then(parse_json_lenient) } else { None };
                if let Some(Value::Object(o)) = json_body {
                    args.extend(o);
                } else {
                    for p in child.captures_iter(body) {
                        if p[1] != p[3] {
                            continue;
                        }
                        let v = &p[2];
                        let v = serde_json::from_str::<Value>(v.trim()).ok().filter(|x| x.is_number() || x.is_boolean() || x.is_array()).unwrap_or_else(|| Value::String(v.to_string()));
                        args.insert(p[1].to_string(), v);
                    }
                }
            }
            push(&name, Value::Object(args), &mut out);
        }
    }
    out
}

/// The first balanced `{...}` in `s`, respecting JSON strings and escapes.
fn first_json_object(s: &str) -> Option<&str> {
    let start = s.find('{')?;
    let mut depth = 0usize;
    let mut in_str = false;
    let mut esc = false;
    for (i, ch) in s[start..].char_indices() {
        if in_str {
            match ch {
                _ if esc => esc = false,
                '\\' => esc = true,
                '"' => in_str = false,
                _ => {}
            }
            continue;
        }
        match ch {
            '"' => in_str = true,
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(&s[start..start + i + 1]);
                }
            }
            _ => {}
        }
    }
    None
}

pub fn diff_stats(state: &WorkspaceState) -> (usize, usize, usize) {
    let mut added = 0;
    let mut removed = 0;
    let changed = state.changed();
    for p in &changed {
        let old = state.base.read(p).map(|b| String::from_utf8_lossy(&b).to_string()).unwrap_or_default();
        let new = state.read(p).map(|b| String::from_utf8_lossy(&b).to_string()).unwrap_or_default();
        let (_, a, r) = tools::unified_diff(p, &old, &new);
        added += a;
        removed += r;
    }
    (changed.len(), added, removed)
}

pub async fn run_agent(spec: AgentSpec, rt: Runtime) -> AgentResult {
    run_agent_with(spec, rt, None).await
}

/// A toolset that stands in for the workspace tools.
#[async_trait::async_trait]
pub trait CustomTools: Send + Sync {
    fn specs(&self) -> Vec<ToolSpec>;
    async fn execute(&self, call: &ToolCall) -> tools::ToolOut;
}

/// A question to answer with its own opening messages and tools. There is no
/// `finish` tool: the first reply without a tool call is the answer, returned
/// whole as the summary.
pub struct Custom {
    pub messages: Vec<Message>,
    pub tools: Arc<dyn CustomTools>,
}

/// [`run_agent`], optionally with a [`Custom`] prompt and toolset.
pub async fn run_agent_with(spec: AgentSpec, rt: Runtime, custom: Option<Custom>) -> AgentResult {
    let t0 = Instant::now();
    let emit = rt.emit.clone();
    let id = spec.id.clone();
    let set_state = |s: AgentState, d: &str| emit(SwarmEvent::AgentState { agent: id.clone(), state: s, detail: d.chars().take(160).collect() });
    let ctx = ToolCtx {
        agent: spec.id.clone(),
        state: parking_lot::Mutex::new(spec.start.clone()),
        project: rt.project.clone(),
        engine: rt.engine.clone(),
        guard: rt.guard.clone(),
        bus: rt.bus.clone(),
        emit: rt.emit.clone(),
        notes: Default::default(),
        speculate: rt.speculate,
        requests: rt.requests.clone(),
        last_check: Default::default(),
        scope: spec.scope.clone(),
        writable: spec.writable.clone(),
        target: spec.target.clone(),
    };
    let mut msgs = match &custom {
        Some(c) => c.messages.clone(),
        None => initial_messages(&spec, &rt),
    };
    let tools = if let (true, Some(c)) = (rt.native_tools, &custom) {
        c.tools.specs()
    } else if rt.native_tools {
        let mut t = tools::specs();
        if rt.vault.is_some() {
            t.extend(tools::vault_specs());
        }
        t
    } else {
        vec![]
    };
    let mut steps = 0;
    let mut summary = String::new();
    let mut error = None;
    let mut nudges = 0;
    let mut finished = false;
    let mut lessons: Vec<String> = Vec::new();
    let mut refusals = 0;
    let mut last_sig = String::new();
    let mut repeats = 0;
    let mut stuck = false;
    let mut last_state = AgentState::Queued;
    let ctx_chars = rt.num_ctx.map(|c| (c as usize) * 3).unwrap_or(400_000);
    while steps < spec.max_steps {
        if rt.cancel.is_cancelled() {
            error = Some("stopped".into());
            break;
        }
        steps += 1;
        set_state(AgentState::Thinking, &format!("step {steps}"));
        // Planners and reflectors answer in finish.summary; make sure they do
        // before their steps run out instead of exploring to the end.
        if steps == spec.max_steps && steps > 1 && matches!(spec.role, Role::Planner | Role::Reflector | Role::Explorer) && !finished {
            msgs.push(Message::user("This is your last step. Stop exploring and call finish now, with summary set to the JSON array you have so far."));
        }
        if custom.is_some() && steps == spec.max_steps && steps > 1 {
            msgs.push(Message::user("This is your last turn. Do not call a tool; reply with your final answer now."));
        }
        // Keep the transcript inside the model's window: past ~80% of the
        // budget, older turns become a model-written digest (see crate::compact).
        if compact::needs_compaction(&msgs, ctx_chars) {
            let llm = compact::SummaryLlm {
                sched: &rt.sched,
                lane: &rt.lane,
                model: &rt.model,
                agent: &id,
                budget: &rt.budget,
                max_tokens: rt.max_tokens,
                num_ctx: rt.num_ctx,
                temperature: spec.temperature,
            };
            set_state(AgentState::Thinking, &format!("step {steps}: compacting context"));
            tokio::select! {
                _ = compact::compact_and_report(&mut msgs, ctx_chars, &llm, &rt.emit) => {}
                _ = rt.cancel.cancelled() => {}
            }
        }
        let req = ChatRequest {
            model: rt.model.clone(),
            messages: msgs.clone(),
            tools: tools.clone(),
            native_tools: rt.native_tools,
            temperature: spec.temperature,
            seed: spec.seed,
            max_tokens: rt.max_tokens,
            num_ctx: rt.num_ctx,
        };
        let emit_tok = rt.emit.clone();
        let aid = id.clone();
        let stream = rt.stream_tokens;
        let on_delta = move |s: &str| {
            if stream {
                emit_tok(SwarmEvent::Token { agent: aid.clone(), text: s.to_string() });
            }
        };
        let resp = tokio::select! {
            r = rt.sched.chat(&rt.lane, &req, &id, &rt.budget, &on_delta) => r,
            _ = rt.cancel.cancelled() => Err(LlmError::Cancelled),
        };
        let resp = match resp {
            Ok(r) => r,
            Err(e) => {
                error = Some(e.to_string());
                if matches!(e, LlmError::Auth(_)) {
                    emit(SwarmEvent::Log { level: "error".into(), text: format!("{id}: {e}. Stopping this path; fix the key and retry.") });
                }
                break;
            }
        };
        let mut calls = if resp.tool_calls.is_empty() { parse_text_calls(&resp.text, steps * 10) } else { resp.tool_calls.clone() };
        calls.truncate(4);
        if let Some(c) = &custom {
            // Text that only looks like a call to another tool is part of the answer.
            if resp.tool_calls.is_empty() {
                let names: Vec<String> = c.tools.specs().into_iter().map(|t| t.name).collect();
                calls.retain(|x| names.contains(&x.name));
            }
            if calls.is_empty() && !resp.text.trim().is_empty() {
                msgs.push(Message::assistant(resp.text.clone(), vec![], resp.raw.clone()));
                summary = resp.text.clone();
                finished = true;
                break;
            }
        }
        msgs.push(Message::assistant(resp.text.clone(), if rt.native_tools { calls.clone() } else { vec![] }, resp.raw.clone()));
        if calls.is_empty() {
            nudges += 1;
            if nudges > 2 {
                summary = resp.text.chars().take(600).collect();
                break;
            }
            let hint = if custom.is_some() {
                "Reply with your final answer."
            } else if rt.native_tools {
                "Use a tool to make progress, or call finish."
            } else {
                "Reply with a <tool name=\"...\">{...}</tool> block to use a tool, or call finish."
            };
            msgs.push(Message::user(hint));
            continue;
        }
        let mut results = Vec::new();
        for c in &calls {
            let args_preview: String = c.args.to_string().chars().take(240).collect();
            emit(SwarmEvent::ToolCall { agent: id.clone(), call_id: c.id.clone(), name: c.name.clone(), args: args_preview });
            let st = match c.name.as_str() {
                "check" => AgentState::Checking,
                _ => AgentState::Tool,
            };
            set_state(st, &c.name);
            // A repeat is the same call on the same, unchanged workspace.
            let sig = format!("{}:{}:{}", c.name, c.args, throng_engine::tree::hex(&ctx.state().id()));
            if sig == last_sig {
                repeats += 1;
            } else {
                repeats = 0;
                last_sig = sig;
            }
            let mut out = if let Some(raw) = c.args.get("_malformed").and_then(|v| v.as_str()) {
                tools::ToolOut::error(format!(
                    "Your arguments for {} were not valid JSON, so nothing ran. The usual cause is a quote inside a string value that is not escaped: write \\\" for every \" inside a value. You sent: {}",
                    c.name, raw
                ))
            } else if let (true, Some(v)) = (tools::is_vault_tool(&c.name), rt.vault.as_ref()) {
                tools::vault_tool(v, c)
            } else if let Some(t) = &custom {
                t.tools.execute(c).await
            } else {
                ctx.execute(c).await
            };
            // A check that reports failure is a failed step, even though the tool worked.
            let failed = !out.ok || (c.name == "check" && (out.content.contains("FAIL") || out.content.contains("BUILD FAILED")));
            if repeats >= 1 && failed && c.name == "check" {
                out.content.push_str("\n\nYou ran check again without changing anything, so the result is the same. Read the first error above, edit the code to fix it, then check.");
            } else if repeats >= 2 && failed {
                out.content.push_str("\n\nYou have now made this exact call several times and it failed each time. Do something different: re-read the file, use a smaller edit, or write the whole file with write_file.");
            }
            if repeats >= 4 && failed {
                error = Some(format!("stuck repeating a failing {} call", c.name));
                stuck = true;
            }
            if out.finish.is_some() && spec.require_change && refusals < 3 {
                let now = ctx.state();
                if now.changed().is_empty() || changed_between(&spec.start, &now).is_empty() {
                    refusals += 1;
                    out.finish = None;
                    out.ok = false;
                    out.content = "Not finished: you have not changed any file, and this task requires a change. Passing tests do not mean the task is done. If the code already does what the task describes, add a test in tests/ that proves it (a new test is a real improvement); otherwise fix what the task points at. Then run check and finish.".into();
                } else {
                    let (gain, detail) = measurable_gain(&spec.start, &now);
                    if !gain {
                        refusals += 1;
                        out.finish = None;
                        out.ok = false;
                        out.content = format!("Not finished: your change does not measurably improve the code ({detail}). Replacing unwrap() with panic!() or wrapping a value in Result without handling errors is not an improvement. Add a test that exercises the function you changed and would fail on the old behaviour, or remove a real panic path by returning an error the caller handles. Then run check and finish.");
                    }
                }
            }
            if out.content.starts_with("BLOCKED by guard") {
                set_state(AgentState::Blocked, &out.content);
                last_state = AgentState::Blocked;
            }
            emit(SwarmEvent::ToolResult { agent: id.clone(), call_id: c.id.clone(), name: c.name.clone(), ok: out.ok, preview: out.content.chars().take(400).collect(), diff: out.diff.clone() });
            if let Some(s) = out.finish {
                summary = s;
                finished = true;
                if let Some(a) = c.args.get("lessons").and_then(|v| v.as_array()) {
                    lessons.extend(a.iter().filter_map(|x| x.as_str()).map(String::from).take(12));
                }
            }
            results.push((c.id.clone(), c.name.clone(), out.content));
        }
        // Oversized output is kept whole in the agent's notes; the transcript
        // gets its head and tail and a marker saying how much was cut.
        let limit = compact::tool_output_limit(ctx_chars);
        for (cid, name, content) in results {
            let label = format!("[full output of {name}, call {cid}, step {steps}]");
            let body = compact::shrink_tool_output(&label, &content, limit, &mut ctx.notes.lock());
            if rt.native_tools {
                msgs.push(Message::tool(cid, body));
            } else {
                msgs.push(Message::tool(cid, format!("{name}: {body}")));
            }
        }
        if finished || stuck {
            break;
        }
    }
    let _ = last_state;
    let final_state = ctx.state();
    let (files_changed, added, removed) = diff_stats(&final_state);
    let mut no_gain = false;
    if spec.require_change && error.is_none() {
        if changed_between(&spec.start, &final_state).is_empty() {
            error = Some("made no change".into());
        } else {
            let (gain, detail) = measurable_gain(&spec.start, &final_state);
            if !gain {
                no_gain = true;
                error = Some(format!("no measurable improvement ({detail})"));
            }
        }
    }
    // Verification: every claim is backed by a real, cached engine run.
    let mut check = None;
    let state = if spec.verify && error.as_deref() != Some("stopped") && !matches!(spec.role, Role::Planner | Role::Reflector | Role::Explorer) {
        set_state(AgentState::Checking, "final verification");
        match rt.engine.check_accept(&rt.project, &final_state, rt.project.default_profile(), &id, Priority::Blocking).await {
            Ok(r) => {
                emit(SwarmEvent::Check { agent: id.clone(), check: CheckBrief::from(&r, &id) });
                let ok = match &spec.target {
                    Some(base) => {
                        let (gain, detail) = base.improved_by(&Grade::of(&r));
                        if !gain {
                            error.get_or_insert(format!("no progress ({detail})"));
                        } else {
                            summary = format!("{} [{detail}]", summary);
                        }
                        gain && files_changed > 0
                    }
                    None => r.ok && !(spec.require_change && (files_changed == 0 || no_gain)),
                };
                check = Some(r);
                if ok {
                    AgentState::Verified
                } else {
                    AgentState::Failed
                }
            }
            Err(e) => {
                error.get_or_insert(format!("verification failed to run: {e:#}"));
                AgentState::Failed
            }
        }
    } else if error.as_deref() == Some("stopped") {
        AgentState::Stopped
    } else if error.is_some() && !finished {
        AgentState::Failed
    } else {
        AgentState::Done
    };
    let tokens = rt.budget.agent_tokens(&id);
    set_state(state, &summary);
    emit(SwarmEvent::AgentDone { agent: id.clone(), state, summary: summary.chars().take(600).collect(), files_changed, added, removed, steps, tokens });
    AgentResult {
        id,
        role: spec.role,
        state,
        summary,
        final_state,
        check,
        steps,
        tokens,
        files_changed,
        added,
        removed,
        error,
        wall_ms: t0.elapsed().as_millis() as u64,
        transcript: msgs,
        lessons,
        strategy: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check_of(output: &str, failed: u32) -> CheckResult {
        let unit = throng_engine::cache::UnitResult {
            src: String::new(),
            unit: "test".into(),
            key: String::new(),
            ok: failed == 0,
            exit_code: if failed == 0 { 0 } else { 1 },
            counts: Some(throng_engine::rust::TestCounts { passed: 3, failed, ignored: 0, filtered: 0 }),
            failing: vec![],
            flaky: vec![],
            output: output.into(),
            duration_ms: 1,
            ran_at_ms: 0,
            ran_for: "t".into(),
        };
        CheckResult {
            profile: "test".into(),
            agent: "t".into(),
            ok: failed == 0,
            outcome: throng_engine::Outcome::Ran,
            units: vec![unit],
            units_cached: 0,
            units_ran: 1,
            wait_ms: 0,
            state_id: String::new(),
            summary: String::new(),
            sandbox: String::new(),
            cache_integrity_misses: 0,
            reverified: 0,
            evicted: 0,
            timed_out: vec![],
        }
    }

    /// The baseline allowance compares failing tests by name for every
    /// runner, not only cargo: a newly failing test is never "unchanged".
    #[test]
    fn grades_name_the_failing_tests_of_any_runner() {
        let ut = |names: &[&str]| {
            let mut s = String::new();
            for n in names {
                s.push_str(&format!("======================================================================\nFAIL: {n} (tests.test_calc.T)\n----------------------------------------------------------------------\nAssertionError: 1 != 2\n\n"));
            }
            s.push_str(&format!("Ran 3 tests in 0.001s\n\nFAILED (failures={})\n", names.len()));
            check_of(&s, names.len() as u32)
        };
        let base = Grade::of(&ut(&["test_sum"]));
        assert_eq!(base.failing.iter().cloned().collect::<Vec<_>>(), vec!["tests.test_calc.T.test_sum".to_string()]);
        assert!(base.held_by(&Grade::of(&ut(&["test_sum"]))).0, "the same failure is pre-existing");
        assert!(!base.held_by(&Grade::of(&ut(&["test_zero"]))).0, "another test failing is new");
        assert!(!Grade::of(&check_of("Ran 3 tests in 0.001s\n\nOK\n", 0)).held_by(&Grade::of(&ut(&["test_zero"]))).0, "a passing base");
        // pytest and SymPy.
        let py = |n: &str| check_of(&format!("FAILED tests/test_calc.py::{n} - assert 1 == 2\n1 failed, 2 passed in 0.1s\n"), 1);
        assert!(!Grade::of(&py("test_sum")).held_by(&Grade::of(&py("test_zero"))).0);
        assert!(Grade::of(&py("test_sum")).held_by(&Grade::of(&py("test_sum"))).0);
        let sy =
            |n: &str| check_of(&format!("____ mypkg/tests/test_calc.py:{n} ____\nTraceback (most recent call last):\nAssertionError\n= tests finished: 2 passed, 1 failed, in 0.1 seconds =\n"), 1);
        assert!(!Grade::of(&sy("test_sum")).held_by(&Grade::of(&sy("test_zero"))).0);
        // Failures no runner names: more of them are never "unchanged".
        let anon = |n: u32| check_of(&format!("{n} failing\n"), n);
        assert!(Grade::of(&anon(1)).held_by(&Grade::of(&anon(1))).0);
        assert!(!Grade::of(&anon(1)).held_by(&Grade::of(&anon(2))).0);
    }

    #[test]
    fn parses_text_protocol_and_hermes_and_repairs_json() {
        let t = "I will read it.\n<tool name=\"read_file\">{\"path\": \"src/lib.rs\"}</tool>\n<tool name=\"write_file\">{\"path\": \"a.txt\", \"content\": \"line1\nline2\"}</tool>";
        let c = parse_text_calls(t, 0);
        assert_eq!(c.len(), 2);
        assert_eq!(c[0].name, "read_file");
        assert_eq!(c[1].args["content"], "line1\nline2");
        let h = "<tool_call>\n{\"name\": \"search\", \"arguments\": {\"pattern\": \"fn main\"}}\n</tool_call>";
        let c = parse_text_calls(h, 0);
        assert_eq!(c[0].name, "search");
        assert_eq!(c[0].args["pattern"], "fn main");
        // qwen2.5-coder:7b, verbatim: the second inner quote is not escaped.
        let broken = r#"<tool name="edit_file">{"new": "        let it = self.items.get_mut(sku).ok_or(format!(\"Item not found: {}", sku))?;", "old": "        let it = self.items.get_mut(sku).unwrap();", "path": "src/lib.rs"}</tool>"#;
        let c = parse_text_calls(broken, 0);
        assert_eq!(c[0].args["path"], "src/lib.rs", "{:?}", c[0].args);
        assert_eq!(c[0].args["old"], "        let it = self.items.get_mut(sku).unwrap();");
        assert_eq!(c[0].args["new"], "        let it = self.items.get_mut(sku).ok_or(format!(\"Item not found: {}\", sku))?;");
        // Shapes qwen3-coder:30b wrote in a real run instead of the documented one.
        let q = parse_text_calls("Let me look.\n<tool read_file={\"path\": \"src/steering.rs\"}></tool>", 0);
        assert_eq!((q[0].name.as_str(), q[0].args["path"].as_str()), ("read_file", Some("src/steering.rs")));
        let q = parse_text_calls("<tool list_files>{\"glob\": \"src/**/*.rs\"}</tool>", 0);
        assert_eq!(q[0].args["glob"], "src/**/*.rs");
        let q = parse_text_calls("<tool read_file path=\"src/a.rs\"></tool>\n<tool read_file path=\"src/b.rs\"></tool>", 0);
        assert_eq!(q.len(), 2);
        assert_eq!(q[1].args["path"], "src/b.rs");
        let q = parse_text_calls("<tool read_file>{\"path\": \"src/e.rs\", \"start\": 100, \"end\": 200}</tool>", 0);
        assert_eq!(q[0].args["start"], 100);
        let q = parse_text_calls("<tool_call>\n<function=edit_file>\n<parameter=path>\nsrc/a.rs\n</parameter>\n<parameter=old>\nfn a() {}\n</parameter>\n</function>\n</tool_call>", 0);
        assert_eq!((q[0].name.as_str(), q[0].args["path"].as_str(), q[0].args["old"].as_str()), ("edit_file", Some("src/a.rs"), Some("fn a() {}")));
        assert!(parse_text_calls("the <tool sandwich> is not a tool", 0).is_empty());
        // The tool name as the tag (a qwen3.5 worker wrote the first one).
        let n = parse_text_calls(
            "Now I verify.
<check profile=\"test\"></check>",
            0,
        );
        assert_eq!((n[0].name.as_str(), n[0].args["profile"].as_str()), ("check", Some("test")));
        let n = parse_text_calls("<read_file path=\"src/a.rs\" start=\"5\"/>", 0);
        assert_eq!((n[0].args["path"].as_str(), n[0].args["start"].as_u64()), (Some("src/a.rs"), Some(5)));
        let n = parse_text_calls(
            "<edit_file>
<path>src/a.rs</path>
<old>fn a() {}</old>
<new>fn a() { b() }</new>
</edit_file>",
            0,
        );
        assert_eq!((n[0].args["path"].as_str(), n[0].args["new"].as_str()), (Some("src/a.rs"), Some("fn a() { b() }")));
        let n = parse_text_calls("<todo>{\"items\": [{\"text\": \"x\", \"status\": \"pending\"}]}</todo>", 0);
        assert_eq!(n[0].name, "todo");
        assert!(parse_text_calls("use the <b>bold</b> tag and <check> later", 0).is_empty());
        let inv = parse_text_calls("I'll look.\n\n<invoke name=\"run\">\n<parameter name=\"command\">dir /s /b \"C:\\vault\\*.md\"</parameter>\n</invoke>\n<invoke name=\"search\">\n<parameter name=\"query\">- [ ]</parameter>\n<parameter name=\"glob\">**/*.md</parameter>\n</invoke>", 0);
        assert_eq!(inv.len(), 2, "{inv:?}");
        assert_eq!(inv[0].name, "run");
        assert_eq!(inv[0].args["command"], "dir /s /b \"C:\\vault\\*.md\"");
        assert_eq!(inv[1].name, "search");
        assert_eq!(inv[1].args["query"], "- [ ]");
        assert!(parse_text_calls("<invoke name=\"rm_rf\"><parameter name=\"x\">y</parameter></invoke>", 0).is_empty(), "unknown tools stay text");
        let hopeless = parse_text_calls("<tool name=\"read_file\">not json at all</tool>", 0);
        assert!(hopeless[0].args.get("_malformed").is_some());
        let f = "```json\n{\"tool\": \"finish\", \"args\": {\"summary\": \"ok\"}}\n```";
        assert_eq!(parse_text_calls(f, 0)[0].name, "finish");
        assert!(parse_text_calls("no tools here", 0).is_empty());
        // Unclosed tag, as qwen2.5-coder:7b writes it; braces inside strings.
        let u = "<tool name=\"search\">{\"glob\": \"src/**/*.rs\", \"pattern\": \"unwrap\\\\(.*\\\\)\"}";
        let c = parse_text_calls(u, 0);
        assert_eq!(c.len(), 1, "{u}");
        assert_eq!(c[0].name, "search");
        assert_eq!(c[0].args["glob"], "src/**/*.rs");
        let e = "<tool name=\"edit_file\">{\"path\": \"a.rs\", \"old\": \"fn a() {}\", \"new\": \"fn a() { b() }\"}\nthen I will check";
        assert_eq!(parse_text_calls(e, 0)[0].args["new"], "fn a() { b() }");
        let m = parse_text_calls("<tool name=\"repo_map\">{\"focus\": \"src/lib.rs\", \"max_tokens\": 500}</tool>", 0);
        assert_eq!((m[0].name.as_str(), m[0].args["max_tokens"].as_u64()), ("repo_map", Some(500)));
    }
}
