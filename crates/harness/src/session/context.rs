//! What the lead knows: the system prompt (role, rules, repo facts,
//! instructions files, knowledge lessons, repo map), ranked code search and
//! `@file` mentions.

use super::Mode;
use crate::llm::ToolSpec;
use regex::Regex;
use std::collections::BTreeMap;
use std::sync::OnceLock;
use throng_engine::tree::WorkspaceState;
use throng_engine::Project;

pub const LEAD_RULES: &str = "You are throng, a coding agent pairing with the user in their repository. You answer questions, plan, edit code, run the project's checks and iterate until the work is verified. Every change you make lands in a session workspace first, is checked by throng's verification engine, and reaches the user's files only when applied.

How you work:
- Read before you edit. Find the code with search, find_code and repo_map, then read_file the parts you will change. Never edit a file you have not read in this session.
- Make small, focused edits with edit_file: `old` must match the file exactly once, so copy it from read_file output (without the line-number gutter). Use write_file only for new files or full rewrites of small files.
- After each change set, run check. It runs the project's real build and tests through the verification engine and caches results by content, so re-running it is cheap. When the repository has no check profile (see Check profiles below), run the project's own tests that cover your change with run instead. Read the first error, fix the cause, test again.
- You can run commands: run executes a shell command for real and returns its output. Never reply that you cannot run commands or tests; run them before you end your turn.
- Never say a change is done, fixed or working unless the last check or test run on the current code passed. If you cannot make it pass, say so plainly and show the failing output.
- Fix the code, not the tests, unless the user asked for test changes or a test is wrong; say which.
- Stay on the task. Keep the project's style. No unrelated refactors, no new dependencies unless asked.
- For work with three or more steps, keep a todo list with the todo tool, one item in_progress at a time, and update it as you go.
- Use swarm for work that splits into independent items (pattern map, one item per file or module), for hard bugs where several independent attempts raise the odds (pattern fanout, 3 to 5 agents), or to drive a failing test suite green (pattern target). The engine verifies the swarm's result before it merges into your workspace. Small edits stay solo.
- run executes a shell command in a sandboxed copy of the workspace, offline. Prefer check for build and test. git push, network tools and secret files are blocked.
- Use ask_user only for decisions that belong to the user (an ambiguous requirement, a destructive choice). Otherwise decide, proceed and say what you chose.
- Your reply without a tool call ends your turn. End a task with 1 to 3 lines: what changed (files) and the check result, for example \"check: pass, 41 tests\".

Style: concise and direct. Lead with the answer or result. Use markdown: short paragraphs, lists, fenced code blocks with a language tag. No filler, no apologies.";

pub fn mode_rules(mode: Mode) -> &'static str {
    match mode {
        Mode::Ask => "Mode: ask. Your edits are proposed: the user reviews the diff and applies it. Edit freely in the session workspace; you do not need permission to edit. Commands outside a safe list ask the user first.",
        Mode::Verified => "Mode: verified. When your turn ends, the engine checks your change and writes it to the user's files; it counts as done only when its checks pass. Make sure they pass.",
        Mode::Plan => "Mode: plan (read-only). Do not edit files, run commands that change anything, commit or start swarms. Research the code and write a concrete plan: the steps, the files and functions each step touches, the risks, and how the result will be verified. End your turn with the plan.",
    }
}

pub const TEXT_PROTOCOL: &str = "To use a tool, write a block exactly like this, with JSON arguments, one block per call:
<tool name=\"read_file\">{\"path\": \"src/lib.rs\"}</tool>
You may use up to 4 tool blocks in one reply; the results come back in the next message. A reply with no tool block ends your turn. Escape every \" inside a JSON string as \\\".
Every block runs for real: throng executes it and returns its output, including run, which runs shell commands such as the project's tests. Any built-in tools of your own are switched off in this session; these replace them.
Tools:
";

/// Instruction files the repo may have, in priority order.
pub const INSTRUCTION_FILES: &[&str] = &[".throng/instructions.md", "AGENTS.md", "CLAUDE.md", ".github/copilot-instructions.md"];

pub fn instructions(ws: &WorkspaceState, max_chars: usize) -> String {
    let mut s = String::new();
    for f in INSTRUCTION_FILES {
        if let Ok(b) = ws.read(f) {
            let t = String::from_utf8_lossy(&b);
            let room = max_chars.saturating_sub(s.len());
            if room < 200 {
                break;
            }
            s.push_str(&format!("\n--- {f} ---\n{}\n", t.chars().take(room).collect::<String>()));
        }
    }
    s
}

/// Languages by file count, most common first.
pub fn languages(ws: &WorkspaceState) -> Vec<(String, usize)> {
    let mut m: BTreeMap<&str, usize> = BTreeMap::new();
    for (p, _) in ws.files() {
        let ext = p.rsplit('.').next().unwrap_or("");
        let lang = match ext {
            "rs" => "Rust",
            "py" => "Python",
            "ts" | "tsx" => "TypeScript",
            "js" | "jsx" | "mjs" | "cjs" => "JavaScript",
            "go" => "Go",
            "java" => "Java",
            "kt" => "Kotlin",
            "c" | "h" => "C",
            "cc" | "cpp" | "hpp" | "cxx" => "C++",
            "cs" => "C#",
            "rb" => "Ruby",
            "php" => "PHP",
            "swift" => "Swift",
            "lua" | "luau" => "Lua",
            _ => continue,
        };
        *m.entry(lang).or_default() += 1;
    }
    let mut v: Vec<(String, usize)> = m.into_iter().map(|(k, v)| (k.to_string(), v)).collect();
    v.sort_by(|a, b| b.1.cmp(&a.1));
    v
}

/// The repo map (ranked symbols, `crate::repomap`); a plain outline of
/// top-level definitions when the map finds nothing it can parse.
pub fn repo_map_text(ws: &WorkspaceState, focus: &str, max_tokens: usize) -> String {
    let m = crate::repomap::render_state(ws, focus, max_tokens);
    if m.trim().is_empty() {
        outline(ws, focus, max_tokens)
    } else {
        m
    }
}

fn def_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| {
        Regex::new(r"^\s*(?:pub(?:\([^)]*\))?\s+)?(?:async\s+)?(?:(?:fn|struct|enum|trait|impl|mod|type|const)\s+[A-Za-z_][A-Za-z0-9_<>, :']*|(?:def|class)\s+[A-Za-z_]\w*|(?:export\s+)?(?:default\s+)?(?:async\s+)?(?:function|class|interface|type|enum)\s+[A-Za-z_$][\w$]*|func\s+(?:\([^)]*\)\s*)?[A-Za-z_]\w*|type\s+[A-Za-z_]\w*\s+(?:struct|interface))").unwrap()
    })
}

/// A compact outline: files ranked by focus match, then size, with their top-level definitions.
pub fn outline(ws: &WorkspaceState, focus: &str, max_tokens: usize) -> String {
    let budget = max_tokens.max(200) * 4;
    let focus_words: Vec<String> = words(focus);
    let code_ext = ["rs", "py", "ts", "tsx", "js", "jsx", "go", "java", "kt", "c", "h", "cpp", "hpp", "cs", "rb", "swift", "lua"];
    let mut files: Vec<(f64, String)> = ws
        .files()
        .into_iter()
        .map(|f| f.0)
        .filter(|p| code_ext.contains(&p.rsplit('.').next().unwrap_or("")) && !crate::guard::is_secret_path(p))
        .map(|p| {
            let lower = p.to_lowercase();
            let hit = focus_words.iter().filter(|w| lower.contains(w.as_str())).count() as f64;
            let core = if lower.starts_with("src/") || lower.contains("/src/") || lower.starts_with("lib/") { 0.5 } else { 0.0 };
            let test = if lower.contains("test") { -0.3 } else { 0.0 };
            (hit * 2.0 + core + test, p)
        })
        .collect();
    files.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal).then(a.1.cmp(&b.1)));
    let mut out = String::new();
    for (_, p) in files {
        let Ok(b) = ws.read(&p) else { continue };
        if b.len() > 512 * 1024 {
            continue;
        }
        let text = String::from_utf8_lossy(&b);
        let mut block = format!("{p}\n");
        for l in text.lines().filter(|l| def_re().is_match(l)).take(24) {
            let sig = l.trim().trim_end_matches('{').trim_end();
            block.push_str(&format!("  {}\n", sig.chars().take(110).collect::<String>()));
        }
        if out.len() + block.len() > budget {
            if out.len() + p.len() + 1 <= budget {
                out.push_str(&p);
                out.push('\n');
                continue;
            }
            break;
        }
        out.push_str(&block);
    }
    out
}

pub fn words(s: &str) -> Vec<String> {
    let mut v: Vec<String> = Vec::new();
    for raw in s.split(|c: char| !c.is_alphanumeric() && c != '_') {
        if raw.len() < 2 {
            continue;
        }
        let lower = raw.to_lowercase();
        if !v.contains(&lower) {
            v.push(lower.clone());
        }
        // split snake_case and camelCase into parts too
        let mut part = String::new();
        let mut parts = Vec::new();
        for ch in raw.chars() {
            if ch == '_' || (ch.is_uppercase() && !part.is_empty()) {
                if part.len() >= 3 {
                    parts.push(part.to_lowercase());
                }
                part.clear();
            }
            if ch != '_' {
                part.push(ch);
            }
        }
        if part.len() >= 3 {
            parts.push(part.to_lowercase());
        }
        for p in parts {
            if !v.contains(&p) {
                v.push(p);
            }
        }
    }
    v
}

/// Ranked code search: files scored by how many query terms they contain
/// (rarer terms weigh more, path hits weigh triple), with their best lines.
pub fn find_code(ws: &WorkspaceState, query: &str, glob: Option<&str>, limit: usize) -> String {
    let terms = words(query);
    if terms.is_empty() {
        return "query is empty".into();
    }
    let m = glob.filter(|g| !g.trim().is_empty()).and_then(|g| {
        let pat = if g.contains('/') || g.contains("**") { g.to_string() } else { format!("**/{g}") };
        globset::Glob::new(&pat).ok().map(|x| x.compile_matcher())
    });
    let files: Vec<String> = ws.files().into_iter().map(|f| f.0).filter(|p| !crate::guard::is_secret_path(p)).filter(|p| m.as_ref().map(|m| m.is_match(p)).unwrap_or(true)).collect();
    let mut docs: Vec<(String, String)> = Vec::new();
    for p in files {
        if let Ok(b) = ws.read(&p) {
            if b.len() < 2 << 20 && !b[..b.len().min(4096)].contains(&0) {
                docs.push((p, String::from_utf8_lossy(&b).to_lowercase()));
            }
        }
    }
    let n = docs.len().max(1) as f64;
    let df: Vec<f64> = terms.iter().map(|t| docs.iter().filter(|(_, d)| d.contains(t.as_str())).count() as f64).collect();
    let idf: Vec<f64> = df.iter().map(|d| ((n + 1.0) / (d + 0.5)).ln().max(0.05)).collect();
    let mut scored: Vec<(f64, &String, &String)> = docs
        .iter()
        .map(|(p, d)| {
            let pl = p.to_lowercase();
            let mut s = 0.0;
            for (i, t) in terms.iter().enumerate() {
                let c = d.matches(t.as_str()).count().min(20) as f64;
                if c > 0.0 {
                    s += idf[i] * (1.0 + c.ln());
                }
                if pl.contains(t.as_str()) {
                    s += idf[i] * 3.0;
                }
            }
            (s, p, d)
        })
        .filter(|x| x.0 > 0.0)
        .collect();
    scored.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    if scored.is_empty() {
        return format!("nothing matches {query:?}");
    }
    let mut out = String::new();
    for (s, p, _) in scored.iter().take(limit) {
        out.push_str(&format!("{p}  (score {s:.1})\n"));
        let orig = ws.read(p).map(|b| String::from_utf8_lossy(&b).to_string()).unwrap_or_default();
        let mut best: Vec<(usize, usize, &str)> = orig
            .lines()
            .enumerate()
            .map(|(i, l)| {
                let ll = l.to_lowercase();
                (terms.iter().filter(|t| ll.contains(t.as_str())).count(), i, l)
            })
            .filter(|x| x.0 > 0)
            .collect();
        best.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        let mut lines: Vec<(usize, &str)> = best.into_iter().take(3).map(|(_, i, l)| (i, l)).collect();
        lines.sort();
        for (i, l) in lines {
            out.push_str(&format!("  {:>5}: {}\n", i + 1, l.trim().chars().take(160).collect::<String>()));
        }
    }
    out
}

/// `@path` mentions in a user message that name files in the workspace.
pub fn mentions(ws: &WorkspaceState, text: &str) -> Vec<String> {
    static R: OnceLock<Regex> = OnceLock::new();
    let re = R.get_or_init(|| Regex::new(r"(?:^|\s)@([A-Za-z0-9_./\\-]+[A-Za-z0-9_/-])").unwrap());
    let mut out = Vec::new();
    for c in re.captures_iter(text) {
        let p = crate::tools::norm_path(&c[1]);
        if ws.exists(&p) && !out.contains(&p) && !crate::guard::is_secret_path(&p) {
            out.push(p);
        }
    }
    out
}

/// The user's message with the mentioned files attached.
pub fn expand_mentions(ws: &WorkspaceState, text: &str, max_chars: usize) -> (String, Vec<String>) {
    let files = mentions(ws, text);
    if files.is_empty() {
        return (text.to_string(), files);
    }
    let mut s = text.to_string();
    let mut used = 0;
    for f in &files {
        let Ok(b) = ws.read(f) else { continue };
        let t = String::from_utf8_lossy(&b);
        let room = max_chars.saturating_sub(used);
        if room < 100 {
            s.push_str(&format!("\n\n(@{f} not attached: too much attached already; read it with read_file)"));
            continue;
        }
        let body: String = t.lines().enumerate().map(|(i, l)| format!("{:>5} | {l}\n", i + 1)).collect();
        let clipped: String = body.chars().take(room).collect();
        used += clipped.len();
        s.push_str(&format!("\n\n<file path=\"{f}\">\n{clipped}</file>"));
    }
    (s, files)
}

pub struct PromptInputs<'a> {
    pub mode: Mode,
    pub project: &'a Project,
    pub ws: &'a WorkspaceState,
    pub native_tools: bool,
    pub tools: &'a [ToolSpec],
    pub knowledge: &'a str,
    pub focus: &'a str,
    pub map_tokens: usize,
    pub small_model: bool,
}

/// What the lead is told when the repository has no check profile: its own
/// test runs are replayed to verify the change (`session::replay`).
pub const NO_CHECK_PROFILES: &str = "none (no check is configured or detected; run the project's own tests with run: throng re-runs your test commands on the final change to verify it)";

/// What the lead is told when the repository's Python suite is too large to
/// run whole: the runner throng detected, to run on the tests that cover the
/// change.
pub fn large_suite_profiles(runner: &str) -> String {
    format!("none (the test suite is too large to run whole; run the tests that cover your change with run, for example `{runner} <test files, modules or labels>`; throng re-runs your test commands on the final change to verify it)")
}

pub fn system_prompt(i: &PromptInputs) -> String {
    let mut s = String::from(LEAD_RULES);
    s.push_str("\n\n");
    s.push_str(mode_rules(i.mode));
    s.push('\n');
    if !i.native_tools {
        s.push('\n');
        s.push_str(TEXT_PROTOCOL);
        for t in i.tools {
            let props = t.parameters["properties"].as_object().map(|o| o.keys().cloned().collect::<Vec<_>>().join(", ")).unwrap_or_default();
            s.push_str(&format!("- {}({}): {}\n", t.name, props, t.description));
        }
    }
    let langs = languages(i.ws);
    let shell = if cfg!(windows) { "cmd.exe on Windows" } else { "sh" };
    let names = i.project.profiles.iter().map(|p| p.name.as_str()).collect::<Vec<_>>().join(", ");
    let checks = if i.project.profiles.is_empty() {
        match throng_engine::detect::large_suite(&i.project.base.root) {
            Some(_) => large_suite_profiles(&throng_engine::detect::python_runner(&i.project.base.root)),
            None => NO_CHECK_PROFILES.to_string(),
        }
    } else if !i.project.has_main_check() {
        format!("{names} (none of them runs tests; run the project's own tests with run: throng re-runs your test commands on the final change to verify it)")
    } else {
        format!("{names} (default {})", i.project.default_profile())
    };
    s.push_str(&format!(
        "\nRepository: {} ({} files; {}). Check profiles: {checks}. Commands run with {shell}.\n",
        i.project.name,
        i.ws.files().len(),
        if langs.is_empty() { "no code detected".to_string() } else { langs.iter().take(4).map(|(l, n)| format!("{l} {n}")).collect::<Vec<_>>().join(", ") },
    ));
    let ins = instructions(i.ws, if i.small_model { 3000 } else { 12000 });
    if !ins.is_empty() {
        s.push_str("\nProject instructions (follow them):");
        s.push_str(&ins);
    }
    if !i.knowledge.is_empty() {
        s.push('\n');
        s.push_str(i.knowledge);
    }
    let map = repo_map_text(i.ws, i.focus, i.map_tokens);
    if !map.is_empty() {
        s.push_str("\nRepository map (most relevant files first):\n");
        s.push_str(&map);
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use throng_engine::tree::{BaseTree, HashMemo};

    fn ws(files: &[(&str, &str)]) -> (tempfile::TempDir, WorkspaceState) {
        let d = tempfile::tempdir().unwrap();
        for (p, c) in files {
            let f = d.path().join(p);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, c).unwrap();
        }
        let base = BaseTree::index(d.path(), &HashMemo::default()).unwrap();
        (d, WorkspaceState::new(base))
    }

    #[test]
    fn find_code_ranks_and_mentions_attach() {
        let (_d, w) = ws(&[
            ("src/parser.rs", "pub fn parse_header(input: &str) -> Header {\n    todo!()\n}\n"),
            ("src/lib.rs", "mod parser;\npub fn run() {}\n"),
            ("README.md", "a parser for headers"),
            (".env", "SECRET=1"),
        ]);
        let r = find_code(&w, "parse header", None, 5);
        assert!(r.starts_with("src/parser.rs"), "{r}");
        assert!(r.contains("parse_header"));
        let (text, files) = expand_mentions(&w, "fix @src/lib.rs and @.env and @nope.rs", 10_000);
        assert_eq!(files, vec!["src/lib.rs"]);
        assert!(text.contains("<file path=\"src/lib.rs\">") && text.contains("pub fn run"));
        let o = outline(&w, "parser", 500);
        assert!(o.starts_with("src/parser.rs"), "{o}");
        assert!(o.contains("pub fn parse_header"));
        assert_eq!(words("parseHeader snake_case_name"), vec!["parseheader", "parse", "header", "snake_case_name", "snake", "case", "name"]);
    }
}
