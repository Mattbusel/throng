//! Claude Code as a throng worker.
//!
//! Instead of throng's own model loop, each agent is a headless Claude Code
//! session (`claude -p`, the user's own login) running in a private copy of
//! the repository. throng streams the session's tool calls and text into its
//! events, reads the files it changed back into a workspace state, and grades
//! that state through the shared engine exactly like any other agent. Agents
//! measure their own progress with `throng grade`, which goes through the same
//! engine and cache, so parallel agents share every build and test result.

use crate::agent::{AgentResult, AgentSpec, Grade, Role, Runtime};
use crate::events::{AgentState, CheckBrief, SwarmEvent};
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use throng_engine::tree::WorkspaceState;
use throng_engine::Priority;
use tokio::io::{AsyncBufReadExt, BufReader};

/// Longest one Claude Code worker may run before it is stopped.
pub const WORKER_TIMEOUT: Duration = Duration::from_secs(90 * 60);

/// Directories never copied into or read back from a worker's copy. Build
/// output (`target/` beside a Cargo.toml, ...) is not read back either unless
/// the state has files in it ([`read_back`]); a folder of that name elsewhere
/// is source, as it is in the snapshot (`throng_engine::tree::is_build_output`).
const SKIP: &[&str] = &[".git", ".throng"];

/// Where the `claude` executable is: THRONG_CLAUDE, then PATH, then npm's
/// global install.
pub fn claude_exe() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("THRONG_CLAUDE") {
        return Some(PathBuf::from(p));
    }
    let names: &[&str] = if cfg!(windows) { &["claude.exe"] } else { &["claude"] };
    for dir in std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()) {
        for n in names {
            let p = dir.join(n);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    if cfg!(windows) {
        let npm = std::env::var_os("APPDATA").map(|a| PathBuf::from(a).join("npm").join("node_modules").join("@anthropic-ai").join("claude-code").join("bin").join("claude.exe"));
        // The native installer (`irm https://claude.ai/install.ps1 | iex`) puts it here.
        let native = std::env::var_os("USERPROFILE").map(|h| PathBuf::from(h).join(".local").join("bin").join("claude.exe"));
        return npm.filter(|p| p.is_file()).or(native.filter(|p| p.is_file()));
    }
    // The native installer and `claude migrate-installer` put it here.
    let home = PathBuf::from(std::env::var_os("HOME")?);
    [home.join(".local").join("bin").join("claude"), home.join(".claude").join("local").join("claude")].into_iter().find(|p| p.is_file())
}

/// `THRONG_CLAUDE_MAX_TURNS`: passed to each worker as `--max-turns` when set
/// to a positive number. Unset means no cap (Claude Code's default).
pub fn max_turns() -> Option<u32> {
    std::env::var("THRONG_CLAUDE_MAX_TURNS").ok().and_then(|v| v.trim().parse::<u32>().ok()).filter(|n| *n > 0)
}

/// `THRONG_CLAUDE_ARGS`: extra flags for every Claude Code worker, split on
/// whitespace (no quoting). Unset or empty means none.
pub fn extra_args() -> Vec<String> {
    std::env::var("THRONG_CLAUDE_ARGS").map(|v| v.split_whitespace().map(String::from).collect()).unwrap_or_default()
}

/// Write every file of `state` under `dir`.
pub fn materialize(state: &WorkspaceState, dir: &Path) -> std::io::Result<()> {
    let files: Vec<String> = state.files().into_iter().map(|(r, _)| r).filter(|rel| !SKIP.iter().any(|s| rel == *s || rel.starts_with(&format!("{s}/")))).collect();
    if state.base.root.is_dir() {
        let st = throng_engine::fastcopy::clone_tree(&state.base.root, dir, state, &files)?;
        st.log("claude_code");
        return Ok(());
    }
    let t = std::time::Instant::now();
    for rel in &files {
        let dest = dir.join(rel);
        if let Some(p) = dest.parent() {
            std::fs::create_dir_all(p)?;
        }
        std::fs::write(dest, state.read(rel)?)?;
    }
    throng_engine::fastcopy::CopyStats { written: files.len(), elapsed: t.elapsed(), ..Default::default() }.log("claude_code");
    Ok(())
}

/// The state `start` becomes when `dir` (a materialized copy) is read back:
/// changed and new files replace, missing files are deleted.
pub fn read_back(start: &WorkspaceState, dir: &Path) -> std::io::Result<WorkspaceState> {
    // Folders the state has files in: a build-output folder holding a tracked
    // fixture is read back like any other.
    let held: std::collections::HashSet<String> = start.files().iter().flat_map(|(rel, _)| rel.match_indices('/').map(|(i, _)| rel[..i].to_string()).collect::<Vec<_>>()).collect();
    fn walk(base: &Path, d: &Path, held: &std::collections::HashSet<String>, out: &mut Vec<String>) {
        let Ok(rd) = std::fs::read_dir(d) else { return };
        for e in rd.flatten() {
            let p = e.path();
            let rel = p.strip_prefix(base).unwrap().to_string_lossy().replace('\\', "/");
            if SKIP.iter().any(|s| rel == *s) {
                continue;
            }
            if p.is_dir() {
                if throng_engine::tree::is_build_output(&p) && !held.contains(&rel) {
                    continue;
                }
                walk(base, &p, held, out);
            } else {
                out.push(rel);
            }
        }
    }
    let mut now = Vec::new();
    walk(dir, dir, &held, &mut now);
    let mut st = start.clone();
    let present: std::collections::HashSet<&String> = now.iter().collect();
    for rel in &now {
        let data = std::fs::read(dir.join(rel))?;
        if start.read(rel).ok().as_deref() != Some(data.as_slice()) {
            st = st.with_file(rel, data);
        }
    }
    for (rel, _) in start.files() {
        if !present.contains(&rel) && !SKIP.iter().any(|s| rel.starts_with(&format!("{s}/"))) {
            st = st.with_deleted(&rel);
        }
    }
    Ok(st)
}

fn prompt(spec: &AgentSpec, baseline: Option<&Path>, vault_enabled: bool) -> String {
    let grade = match baseline {
        Some(b) => format!("throng grade --repo . --baseline \"{}\"", b.display()),
        None => "throng grade --repo .".to_string(),
    };
    let writable =
        if spec.writable.is_empty() { String::new() } else { format!("Only change files under {}; everything else is read-only and changes there are discarded. ", spec.writable.join(", ")) };
    let forged = crate::forge::brief();
    let forged = if forged.is_empty() { String::new() } else { format!("\n\n{forged}") };
    let brief = spec.brief.as_ref().map(|b| format!("\n\n{b}")).unwrap_or_default();
    // Per-agent notes (lessons, "From your notes" vault excerpts) come after the task.
    let notes = if spec.notes.trim().is_empty() { String::new() } else { format!("\n\n{}", spec.notes.trim()) };
    let vault_tools =
        if vault_enabled { "\n\nThe user's Obsidian notes are searchable: `throng vault search \"<query>\"` lists matching notes, `throng vault read \"<path>\"` prints one (read-only)." } else { "" };
    format!(
        "{task}{brief}{notes}{vault_tools}\n\nYou are one agent in a throng swarm, working in your own private copy of the repository (the current directory). Other agents work on other parts in parallel. {writable}\n\nMeasure your work with this command, and only this one, to build and test:\n    {grade}\nIt builds and runs the whole test suite through throng's shared verification engine (results are cached by content, so re-running it is cheap) and prints SCORE, a PROGRESS line, and the remaining failures grouped by cause. Your work is kept only if PROGRESS says yes: more tests pass than when you started, and no test that passed before fails. Iterate until PROGRESS is yes and you cannot easily make more of your assigned tests pass, then stop and reply with a short summary of what you changed. Do not use the internet.{forged}",
        task = spec.task
    )
}

/// Run one agent as a headless Claude Code session.
pub async fn run(spec: AgentSpec, rt: Runtime, work_root: &Path) -> AgentResult {
    let t0 = Instant::now();
    let id = spec.id.clone();
    let emit = rt.emit.clone();
    let set_state = |s: AgentState, d: &str| emit(SwarmEvent::AgentState { agent: id.clone(), state: s, detail: d.chars().take(160).collect() });
    let mut error: Option<String> = None;
    let mut summary = String::new();
    let mut steps = 0usize;
    let mut tokens = 0u64;
    let dir = work_root.join(&id);
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::create_dir_all(work_root);
    let baseline = spec.target.as_ref().map(|g| {
        let p = work_root.join(format!("{id}.baseline.json"));
        let v = serde_json::json!({"passed": g.passed, "ran": g.ran, "failing": g.failing});
        let _ = std::fs::write(&p, v.to_string());
        p
    });
    let mut final_state = spec.start.clone();
    set_state(AgentState::Thinking, "copying the repository");
    let resolved = resolve_effort(&rt.model);
    match (std::fs::create_dir_all(&dir).and_then(|_| materialize(&spec.start, &dir)), claude_exe()) {
        _ if resolved.is_err() => error = resolved.clone().err(),
        (Err(e), _) => error = Some(format!("could not prepare the working copy: {e}")),
        (_, None) => error = Some("Claude Code (claude.exe) was not found; install it or set THRONG_CLAUDE".into()),
        (Ok(()), Some(exe)) => {
            let text = prompt(&spec, baseline.as_deref(), rt.vault.is_some());
            // Forged tools: on PATH, and allowed like `throng grade`.
            let forged = crate::forge::ready();
            let mut allowed: Vec<String> = ["Read", "Write", "Edit", "Glob", "Grep", "Bash(throng grade:*)"].iter().map(|s| s.to_string()).collect();
            if rt.vault.is_some() {
                allowed.push("Bash(throng vault search:*)".to_string());
                allowed.push("Bash(throng vault read:*)".to_string());
            }
            allowed.extend(forged.iter().map(|t| format!("Bash({}:*)", t.name)));
            let path = std::env::join_paths(std::iter::once(crate::forge::bin_dir()).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()))).unwrap_or_default();
            let mut cmd = tokio::process::Command::new(exe);
            let (model_name, effort) = resolved.clone().unwrap_or_default();
            cmd.current_dir(&dir)
                .arg("-p")
                .args(["--output-format", "stream-json", "--verbose"])
                .args(["--model", &model_name])
                .args(["--permission-mode", "acceptEdits"])
                .arg("--allowedTools")
                .args(&allowed)
                .args(["--disallowedTools", "WebSearch", "WebFetch", "Task"])
                .args(["--no-session-persistence", "--strict-mcp-config", "--disable-slash-commands"])
                .args(["--settings", &worker_settings(&load_user_settings()).to_string()])
                .arg(text)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .kill_on_drop(true);
            if let Some(e) = &effort {
                cmd.args(["--effort", e]);
                emit(SwarmEvent::Log { level: "info".into(), text: format!("{id}: model {model_name} at effort {e}") });
            }
            // Optional turn cap per worker (benchmarks cap both arms the same way).
            if let Some(n) = max_turns() {
                cmd.args(["--max-turns", &n.to_string()]);
            }
            // Optional extra Claude Code flags, e.g. `--setting-sources project`
            // so a user-level `Bash(*)` allow rule cannot widen the worker's tools.
            cmd.args(extra_args());
            // The worker and everything it starts live in one job with a
            // memory cap, killed when the worker ends or throng exits, so a
            // closed or crashed throng never leaves Claude Code sessions or
            // their scripts running. Its temp is inside its own copy.
            let job = crate::contain::Contained::prepare_worker(&mut cmd, &dir, &path);
            match cmd.spawn() {
                Err(e) => error = Some(format!("could not start Claude Code: {e}")),
                Ok(mut child) => {
                    if let Err(e) = job.adopt(&child) {
                        emit(SwarmEvent::Log { level: "warn".into(), text: format!("{id}: could not tie Claude Code to throng's lifetime: {e:#}") });
                    }
                    let stdout = child.stdout.take().unwrap();
                    let stderr = child.stderr.take().unwrap();
                    let err_tail = tokio::spawn(async move {
                        let mut lines = BufReader::new(stderr).lines();
                        let mut tail = std::collections::VecDeque::new();
                        while let Ok(Some(l)) = lines.next_line().await {
                            tail.push_back(l);
                            if tail.len() > 20 {
                                tail.pop_front();
                            }
                        }
                        tail.into_iter().collect::<Vec<_>>().join("\n")
                    });
                    let mut lines = BufReader::new(stdout).lines();
                    // The full session, kept as the record of how the work was done.
                    let mut transcript = std::fs::File::create(work_root.join(format!("{id}.claude.jsonl"))).ok();
                    let mut names: HashMap<String, String> = HashMap::new();
                    let mut result_seen = false;
                    let deadline = tokio::time::sleep(WORKER_TIMEOUT);
                    tokio::pin!(deadline);
                    loop {
                        let line = tokio::select! {
                            l = lines.next_line() => l,
                            _ = rt.cancel.cancelled() => { error = Some("stopped".into()); break; }
                            _ = &mut deadline => { error = Some(format!("timed out after {} minutes", WORKER_TIMEOUT.as_secs() / 60)); break; }
                        };
                        let Ok(Some(line)) = line else { break };
                        if let Some(f) = transcript.as_mut() {
                            use std::io::Write;
                            let _ = writeln!(f, "{}", crate::redact::redact(&line));
                        }
                        let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
                        match v["type"].as_str().unwrap_or("") {
                            "assistant" => {
                                let u = &v["message"]["usage"];
                                let t = ["input_tokens", "cache_read_input_tokens", "cache_creation_input_tokens", "output_tokens"].iter().map(|k| u[*k].as_u64().unwrap_or(0)).sum::<u64>();
                                tokens += t;
                                rt.budget.record_external(&id, t, 0.0);
                                for b in v["message"]["content"].as_array().into_iter().flatten() {
                                    match b["type"].as_str().unwrap_or("") {
                                        "text" => {
                                            let s = b["text"].as_str().unwrap_or("");
                                            if !s.is_empty() {
                                                set_state(AgentState::Thinking, "writing");
                                                emit(SwarmEvent::Token { agent: id.clone(), text: format!("{s}\n") });
                                            }
                                        }
                                        "tool_use" => {
                                            steps += 1;
                                            let name = b["name"].as_str().unwrap_or("tool").to_string();
                                            let call = b["id"].as_str().unwrap_or("").to_string();
                                            let args = b["input"].to_string();
                                            let grading = name == "Bash" && b["input"]["command"].as_str().is_some_and(|c| c.contains("throng grade"));
                                            set_state(if grading { AgentState::Checking } else { AgentState::Tool }, &name);
                                            emit(SwarmEvent::ToolCall { agent: id.clone(), call_id: call.clone(), name: name.clone(), args: args.chars().take(240).collect() });
                                            names.insert(call, name);
                                        }
                                        _ => {}
                                    }
                                }
                            }
                            "user" => {
                                for b in v["message"]["content"].as_array().into_iter().flatten() {
                                    if b["type"] == "tool_result" {
                                        let call = b["tool_use_id"].as_str().unwrap_or("").to_string();
                                        let content = match &b["content"] {
                                            Value::String(s) => s.clone(),
                                            Value::Array(a) => a.iter().filter_map(|x| x["text"].as_str()).collect::<Vec<_>>().join("\n"),
                                            o => o.to_string(),
                                        };
                                        emit(SwarmEvent::ToolResult {
                                            agent: id.clone(),
                                            call_id: call.clone(),
                                            name: names.get(&call).cloned().unwrap_or_default(),
                                            ok: !b["is_error"].as_bool().unwrap_or(false),
                                            preview: content.chars().take(600).collect(),
                                            diff: None,
                                        });
                                        set_state(AgentState::Thinking, "reading the result");
                                    }
                                }
                            }
                            "result" => {
                                result_seen = true;
                                summary = v["result"].as_str().unwrap_or("").to_string();
                                let cost = v["total_cost_usd"].as_f64().unwrap_or(0.0);
                                rt.budget.record_external(&id, 0, cost);
                                if v["is_error"].as_bool().unwrap_or(false) {
                                    error = Some(format!("Claude Code ended with an error: {}", v["subtype"].as_str().unwrap_or("")));
                                }
                            }
                            _ => {}
                        }
                    }
                    if error.is_some() {
                        let _ = child.start_kill();
                    }
                    let _ = child.wait().await;
                    let killed = job.finish();
                    if killed > 0 {
                        emit(SwarmEvent::Log { level: "warn".into(), text: format!("{id}: {killed} script(s) hit the {} GB memory cap", crate::contain::mem_cap_bytes() >> 30) });
                    }
                    let tail = err_tail.await.unwrap_or_default();
                    if !result_seen && error.is_none() {
                        error = Some(format!("Claude Code exited without a result. {}", tail.chars().rev().take(600).collect::<String>().chars().rev().collect::<String>()));
                    }
                }
            }
            match read_back(&spec.start, &dir) {
                Ok(st) => final_state = st,
                Err(e) => {
                    error.get_or_insert(format!("could not read the working copy back: {e}"));
                }
            }
        }
    }
    // Changes outside the writable paths are discarded, and noted.
    if !spec.writable.is_empty() {
        let outside: Vec<String> = crate::swarm::changed_between(&spec.start, &final_state).into_iter().filter(|p| !spec.writable.iter().any(|w| p.starts_with(w.as_str()))).collect();
        for p in &outside {
            final_state = match spec.start.read(p) {
                Ok(b) => final_state.with_file(p, b),
                Err(_) => final_state.with_deleted(p),
            };
        }
        if !outside.is_empty() {
            summary.push_str(&format!("\n[throng discarded changes to read-only files: {}]", outside.join(", ")));
        }
    }
    let (files_changed, added, removed) = crate::agent::diff_stats(&final_state);
    let mut check = None;
    // Stopped target work is still graded: at a time limit, whatever an agent
    // has built so far counts if it is real progress.
    let state = if error.as_deref() == Some("stopped") && spec.target.is_none() {
        AgentState::Stopped
    } else if spec.verify && !matches!(spec.role, Role::Planner | Role::Reflector | Role::Explorer) {
        set_state(AgentState::Checking, "final verification");
        match rt.engine.check_accept(&rt.project, &final_state, rt.project.default_profile(), &id, Priority::Blocking).await {
            Ok(r) => {
                emit(SwarmEvent::Check { agent: id.clone(), check: CheckBrief::from(&r, &id) });
                let ok = match &spec.target {
                    Some(base) => {
                        let (gain, detail) = base.improved_by(&Grade::of(&r));
                        if gain {
                            summary = format!("{summary} [{detail}]");
                        } else {
                            error.get_or_insert(format!("no progress ({detail})"));
                        }
                        gain && files_changed > 0
                    }
                    None => r.ok && files_changed > 0,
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
    } else if error.is_some() {
        AgentState::Failed
    } else {
        AgentState::Done
    };
    set_state(state, &summary);
    emit(SwarmEvent::AgentDone { agent: id.clone(), state, summary: summary.chars().take(600).collect(), files_changed, added, removed, steps, tokens });
    let _ = std::fs::remove_dir_all(&dir);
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
        transcript: vec![],
        lessons: vec![],
        strategy: None,
    }
}

/// Settings for a worker: hooks off, and every plugin the user has installed
/// disabled (an LSP plugin would spawn a language server per worker copy).
pub fn worker_settings(user_settings: &[Value]) -> Value {
    let mut plugins = serde_json::Map::new();
    for s in user_settings {
        if let Some(m) = s.get("enabledPlugins").and_then(|v| v.as_object()) {
            for k in m.keys() {
                plugins.insert(k.clone(), Value::Bool(false));
            }
        }
    }
    serde_json::json!({"disableAllHooks": true, "enabledPlugins": plugins})
}

/// Reads ~/.claude/settings.json and settings.local.json; missing or
/// malformed files are skipped.
pub fn load_user_settings() -> Vec<Value> {
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"));
    let Some(home) = home else { return Vec::new() };
    ["settings.json", "settings.local.json"]
        .iter()
        .filter_map(|f| std::fs::read_to_string(Path::new(&home).join(".claude").join(f)).ok())
        .filter_map(|t| serde_json::from_str::<Value>(&t).ok())
        .collect()
}

#[cfg(test)]
mod copy_tests {
    use super::*;
    use throng_engine::tree::{BaseTree, HashMemo};

    fn write(root: &Path, rel: &str, s: &str) {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, s).unwrap();
    }

    /// A folder named `target` is source unless a Cargo.toml (or another
    /// build manifest) sits beside it: a Python package `target/` reaches the
    /// worker's copy, and build output the worker makes beside a Cargo.toml is
    /// not read back as part of its change.
    #[test]
    fn a_target_folder_that_is_source_reaches_the_workers_copy() {
        let repo = tempfile::tempdir().unwrap();
        write(repo.path(), "setup.py", "from setuptools import setup\n");
        write(repo.path(), "target/__init__.py", "FIXTURE = 1\n");
        write(repo.path(), "tests/roots/autodoc/target/mod.py", "X = 2\n");
        write(repo.path(), "tools/fast/Cargo.toml", "[package]\nname = \"fast\"\n");
        write(repo.path(), "tools/fast/src/lib.rs", "pub fn f() {}\n");
        let start = WorkspaceState::new(BaseTree::index(repo.path(), &HashMemo::default()).unwrap());
        let copy = tempfile::tempdir().unwrap();
        materialize(&start, copy.path()).unwrap();
        assert!(copy.path().join("target/__init__.py").is_file(), "the source folder target/ is copied");
        assert!(copy.path().join("tests/roots/autodoc/target/mod.py").is_file());
        // The worker edits a file and builds its helper crate.
        write(copy.path(), "setup.py", "from setuptools import setup\nsetup()\n");
        write(copy.path(), "tools/fast/target/debug/junk.rlib", "build output");
        let st = read_back(&start, copy.path()).unwrap();
        assert_eq!(st.changed(), vec!["setup.py".to_string()], "only the edit comes back");
    }
}

#[cfg(test)]
mod worker_settings_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn empty() {
        assert_eq!(worker_settings(&[]), json!({"disableAllHooks": true, "enabledPlugins": {}}));
    }
    #[test]
    fn merges_and_disables() {
        let a = json!({"enabledPlugins": {"a@x": true, "b@x": false}});
        let b = json!({"enabledPlugins": {"c@y": true}});
        let r = worker_settings(&[a, b]);
        assert_eq!(r["enabledPlugins"], json!({"a@x": false, "b@x": false, "c@y": false}));
    }
    #[test]
    fn malformed_ignored() {
        let bad = serde_json::from_str::<Value>("{oops").ok();
        let v: Vec<Value> = bad.into_iter().collect();
        assert_eq!(worker_settings(&v)["enabledPlugins"], json!({}));
        assert_eq!(worker_settings(&[json!({"enabledPlugins": 5})])["enabledPlugins"], json!({}));
    }
}

/// Reasoning levels Claude Code's `--effort` accepts.
pub const EFFORT_LEVELS: &[&str] = &["low", "medium", "high", "xhigh", "max"];

/// A level name checked against [`EFFORT_LEVELS`] (case-insensitive).
pub fn parse_effort(level: &str) -> Result<String, String> {
    let l = level.trim().to_ascii_lowercase();
    if EFFORT_LEVELS.contains(&l.as_str()) {
        Ok(l)
    } else {
        Err(format!("'{}' is not an effort level; use one of {}", level.trim(), EFFORT_LEVELS.join(", ")))
    }
}

/// `THRONG_CLAUDE_EFFORT`: the default level for specs without a suffix.
pub fn default_effort() -> Result<Option<String>, String> {
    match std::env::var("THRONG_CLAUDE_EFFORT") {
        Ok(v) if !v.trim().is_empty() => parse_effort(&v).map(Some).map_err(|e| format!("THRONG_CLAUDE_EFFORT: {e}")),
        _ => Ok(None),
    }
}

/// Split `opus@high` into (`opus`, Some("high")). The level is validated.
pub fn split_effort(model: &str) -> Result<(String, Option<String>), String> {
    match model.rsplit_once('@') {
        Some((m, lvl)) => Ok((m.to_string(), Some(parse_effort(lvl)?))),
        None => Ok((model.to_string(), None)),
    }
}

/// The model name to hand to `claude` and the effective effort: the suffix,
/// else THRONG_CLAUDE_EFFORT, else none.
pub fn resolve_effort(model: &str) -> Result<(String, Option<String>), String> {
    let (m, e) = split_effort(model)?;
    let e = match e {
        Some(e) => Some(e),
        None => default_effort()?,
    };
    Ok((m, e))
}

/// The model string with its effective effort made explicit (`opus@high`).
pub fn with_effective_effort(model: &str) -> Result<String, String> {
    let (m, e) = resolve_effort(model)?;
    Ok(match e {
        Some(e) => format!("{m}@{e}"),
        None => m,
    })
}
