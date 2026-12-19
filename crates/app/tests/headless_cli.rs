//! The verdict contract on every surface, against the real binary: `throng -p`
//! exit codes and its `--json` result line, a bare `throng` without a
//! terminal, the `throng serve` bridge's turn-completion event and the MCP
//! `throng_verify` tool. Models are scripted (`THRONG_TEST_SCRIPT`), so no
//! model is called.
//!
//! The fixture repository has one failing test: its check passes only once
//! value.txt says "fixed", and prints a pytest-style summary line so the
//! engine counts the test.

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

const EXE: &str = env!("CARGO_BIN_EXE_throng");
const MODEL: &str = "mock-cli/lead";

/// The fixture's test: pass when value.txt says "fixed".
fn check_cmd() -> &'static str {
    if cfg!(windows) {
        "findstr /C:fixed value.txt >NUL && (echo 1 passed in 0.01s) || (echo 1 failed in 0.01s & exit 1)"
    } else {
        "grep -q fixed value.txt && echo '1 passed in 0.01s' || { echo '1 failed in 0.01s'; exit 1; }"
    }
}

struct Fixture {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    repo: PathBuf,
}

impl Fixture {
    fn new() -> Fixture {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_path_buf();
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::write(repo.join("value.txt"), "broken\n").unwrap();
        std::fs::write(repo.join("README.md"), "# demo\n").unwrap();
        std::fs::write(repo.join("throng.toml"), format!("[check.test]\nrun = \"{}\"\n", check_cmd())).unwrap();
        std::fs::create_dir_all(root.join("home")).unwrap();
        std::fs::write(root.join("home").join("config.toml"), "").unwrap();
        Fixture { _tmp: tmp, root, repo }
    }

    /// The fixture's test, run directly (not through throng): did it pass?
    fn test_passes(&self) -> bool {
        let mut c = if cfg!(windows) { Command::new("cmd") } else { Command::new("sh") };
        c.arg(if cfg!(windows) { "/C" } else { "-c" }).arg(check_cmd()).current_dir(&self.repo).stdout(Stdio::null()).stderr(Stdio::null());
        c.status().unwrap().success()
    }

    /// A throng command isolated from the user's config, data and model keys.
    fn cmd(&self, script: Option<Value>) -> Command {
        let mut c = Command::new(EXE);
        c.current_dir(&self.repo)
            .env("THRONG_HOME", self.root.join("home").join("data"))
            .env("THRONG_CONFIG", self.root.join("home").join("config.toml"))
            .env("THRONG_CLAUDE", self.root.join("no-claude").join(if cfg!(windows) { "claude.exe" } else { "claude" }))
            .env("THRONG_CODEX", self.root.join("no-codex").join(if cfg!(windows) { "codex.exe" } else { "codex" }))
            .env_remove("CODEX_API_KEY")
            .env("OLLAMA_HOST", "127.0.0.1:9")
            .env("CLAUDE_CONFIG_DIR", self.root.join("no-claude"))
            .env_remove("CLAUDE_CODE_OAUTH_TOKEN")
            .env_remove("THRONG_NO_SETUP")
            .env_remove("THRONG_TEST_SCRIPT")
            .stdin(Stdio::null());
        for (k, _) in std::env::vars() {
            if k.ends_with("_API_KEY") {
                c.env_remove(k);
            }
        }
        if let Some(s) = script {
            let p = self.root.join("script.json");
            std::fs::write(&p, s.to_string()).unwrap();
            c.env("THRONG_TEST_SCRIPT", p);
        }
        c
    }
}

/// A scripted model: each reply is text and optional tool calls.
fn script(replies: Value) -> Value {
    json!({"kind": "mock-cli", "scripts": [{"match": "", "replies": replies}]})
}

/// Run to completion, killing the process if it outlives `secs`.
fn run(mut c: Command, secs: u64) -> Output {
    let mut child = c.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let mut out = child.stdout.take().unwrap();
    let mut err = child.stderr.take().unwrap();
    let o = std::thread::spawn(move || {
        let mut v = vec![];
        let _ = out.read_to_end(&mut v);
        v
    });
    let e = std::thread::spawn(move || {
        let mut v = vec![];
        let _ = err.read_to_end(&mut v);
        v
    });
    let t0 = Instant::now();
    let status = loop {
        if let Some(s) = child.try_wait().unwrap() {
            break s;
        }
        if t0.elapsed() > Duration::from_secs(secs) {
            let _ = child.kill();
            panic!("throng still running after {secs} s");
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    Output { status, stdout: o.join().unwrap(), stderr: e.join().unwrap() }
}

/// `throng -p <goal> --json --model mock-cli/lead --repo <repo> [extra]`: (exit code, result line, stderr).
fn print_json(f: &Fixture, replies: Value, extra: &[&str]) -> (i32, Value, String) {
    let mut c = f.cmd(Some(script(replies)));
    c.args(["-p", "make the failing test pass", "--json", "--model", MODEL, "--repo"]).arg(&f.repo).args(extra);
    let o = run(c, 180);
    let stdout = String::from_utf8_lossy(&o.stdout).to_string();
    let stderr = String::from_utf8_lossy(&o.stderr).to_string();
    let results: Vec<Value> = stdout.lines().filter_map(|l| serde_json::from_str::<Value>(l).ok()).filter(|v| v["type"] == "result").collect();
    assert_eq!(results.len(), 1, "exactly one result line\nstdout:\n{stdout}\nstderr:\n{stderr}");
    (o.status.code().unwrap_or(-1), results[0].clone(), stderr)
}

fn verdict_of(r: &Value) -> &Value {
    let v = &r["verdict"];
    assert_eq!(v["schema"], "throng.verdict/1", "{r}");
    assert_eq!(v["exit_code"], r["exit_code"], "{r}");
    v
}

#[test]
fn no_tool_calls_is_no_change_and_exits_3() {
    let f = Fixture::new();
    let (code, r, err) = print_json(&f, json!([{"text": "The fix is to write fixed into value.txt."}]), &[]);
    let v = verdict_of(&r);
    assert_eq!((code, v["outcome"].as_str()), (3, Some("no_change")), "{r}\n{err}");
    assert_eq!(v["files_changed"], json!([]));
    assert!(!f.test_passes(), "the fixture test still fails");
}

#[test]
fn failing_check_without_an_edit_is_not_verified() {
    let f = Fixture::new();
    let (code, r, err) = print_json(&f, json!([{"text": "", "calls": [{"name": "check", "args": {}}]}, {"text": "The test fails. I did not change anything."}]), &[]);
    let v = verdict_of(&r);
    assert_eq!((code, v["outcome"].as_str()), (3, Some("not_verified")), "{r}\n{err}");
    assert_eq!(v["checks"]["ran"], true);
    assert_eq!(v["checks"]["failed"], 1);
    assert_eq!(v["evidence"], "existing_tests");
    assert!(!f.test_passes());
}

#[test]
fn readme_only_edit_while_the_test_fails_is_not_verified() {
    let f = Fixture::new();
    let edit = json!({"name": "edit_file", "args": {"path": "README.md", "old": "# demo", "new": "# demo\n\nThe value is fixed."}});
    let (code, r, err) = print_json(&f, json!([{"text": "", "calls": [edit]}, {"text": "Done: the README says the value is fixed."}]), &[]);
    let v = verdict_of(&r);
    assert_eq!((code, v["outcome"].as_str()), (3, Some("not_verified")), "{r}\n{err}");
    assert_eq!(v["files_changed"], json!(["README.md"]));
    assert_eq!(v["checks"]["failed"], 1);
    // The legacy flag says what the verdict says (it was true here before 0.6).
    assert_eq!(r["outcome"]["verified"], false, "{r}");
    assert!(!f.test_passes(), "the fixture test still fails");
}

#[test]
fn an_edit_that_makes_the_check_pass_is_a_verified_change() {
    let f = Fixture::new();
    let edit = json!({"name": "edit_file", "args": {"path": "value.txt", "old": "broken", "new": "fixed"}});
    let (code, r, err) = print_json(&f, json!([{"text": "", "calls": [edit]}, {"text": "Fixed value.txt."}]), &[]);
    let v = verdict_of(&r);
    assert_eq!((code, v["outcome"].as_str()), (0, Some("verified_change")), "{r}\n{err}");
    assert_eq!(v["files_changed"], json!(["value.txt"]));
    assert_eq!((v["checks"]["passed"].as_u64(), v["checks"]["failed"].as_u64()), (Some(1), Some(0)));
    assert_eq!(v["gates"][0], json!({"name": "test", "status": "pass"}));
    assert_eq!(v["model"], MODEL);
    assert_eq!(v["cost"]["billed_to"], "local");
    assert!(v["cost"]["tokens_in"].as_u64().unwrap() > 0);
    // Existing fields stay.
    assert_eq!(r["outcome"]["verified"], true);
    assert_eq!(r["outcome"]["applied"], json!(["value.txt"]));
    assert!(r["cost"]["total"].is_object());
    assert!(f.test_passes(), "the fixture test passes when run directly");
}

/// Apply policy `best` (the default): a change that is not verified but does
/// no worse than the untouched code on its checks is written to the files as
/// the turn's best attempt. The verdict stays `not_verified`, exit 3, and says
/// so: `applied: true` and a note naming why it is the best attempt.
#[test]
fn an_unverified_change_is_written_as_the_best_attempt_and_says_so() {
    let f = Fixture::new();
    let edit = json!({"name": "edit_file", "args": {"path": "README.md", "old": "# demo", "new": "# demo\n\nThe value is fixed."}});
    let (code, r, err) = print_json(&f, json!([{"text": "", "calls": [edit]}, {"text": "Done: the README says the value is fixed."}]), &[]);
    let v = verdict_of(&r);
    assert_eq!((code, v["outcome"].as_str(), v["applied"].as_bool()), (3, Some("not_verified"), Some(true)), "{r}\n{err}");
    let note = v["note"].as_str().unwrap_or("");
    assert!(note.contains("written to your files as the turn's best attempt") && note.contains("the existing check finds no new failure"), "{note}");
    assert_eq!(r["outcome"]["applied"], json!(["README.md"]), "{r}");
    assert!(r.get("not_applied").is_none(), "nothing stays pending: {r}");
    assert!(std::fs::read_to_string(f.repo.join("README.md")).unwrap().contains("The value is fixed."), "the best attempt is in the files");
    assert!(!f.test_passes(), "and it is still not verified: the fixture test fails");
}

/// `--apply verified` keeps 0.6.0's strict contract: a change that is not
/// verified stays pending, and the result says how to apply it anyway.
#[test]
fn apply_verified_keeps_an_unverified_change_pending() {
    let f = Fixture::new();
    let edit = json!({"name": "edit_file", "args": {"path": "README.md", "old": "# demo", "new": "# demo\n\nThe value is fixed."}});
    let (code, r, err) = print_json(&f, json!([{"text": "", "calls": [edit]}, {"text": "Done."}]), &["--apply", "verified"]);
    let v = verdict_of(&r);
    assert_eq!((code, v["outcome"].as_str(), v["applied"].as_bool()), (3, Some("not_verified"), Some(false)), "{r}\n{err}");
    assert_eq!(r["not_applied"]["files"], json!(["README.md"]), "{r}");
    assert_eq!(std::fs::read_to_string(f.repo.join("README.md")).unwrap().replace("\r\n", "\n"), "# demo\n", "not written");
    let mut c = f.cmd(None);
    c.args(["-p", "x", "--json", "--model", MODEL, "--apply", "sometimes"]);
    let o = run(c, 60);
    assert_eq!(o.status.code(), Some(1), "an unknown policy is refused: {o:?}");
}

/// A change whose check fails where the untouched code passes is never
/// written, whatever the apply policy: it stays pending, `applied: false`.
#[test]
fn a_change_that_breaks_a_passing_test_is_never_written() {
    let f = Fixture::new();
    let passing = if cfg!(windows) {
        "findstr /C:ok status.txt >NUL && (echo 1 passed in 0.01s) || (echo 1 failed in 0.01s & exit 1)"
    } else {
        "grep -q ok status.txt && echo '1 passed in 0.01s' || { echo '1 failed in 0.01s'; exit 1; }"
    };
    std::fs::write(f.repo.join("status.txt"), "ok\n").unwrap();
    std::fs::write(f.repo.join("throng.toml"), format!("[check.test]\nrun = \"{passing}\"\n")).unwrap();
    std::fs::write(f.root.join("home").join("config.toml"), "[session]\nfix_rounds = 0\n").unwrap();
    let edit = json!({"name": "edit_file", "args": {"path": "status.txt", "old": "ok", "new": "bad"}});
    let (code, r, err) = print_json(&f, json!([{"text": "", "calls": [edit]}, {"text": "Done."}]), &[]);
    let v = verdict_of(&r);
    assert_eq!((code, v["outcome"].as_str(), v["applied"].as_bool()), (3, Some("not_verified"), Some(false)), "{r}\n{err}");
    assert_eq!(std::fs::read_to_string(f.repo.join("status.txt")).unwrap().replace("\r\n", "\n"), "ok\n", "never written");
    assert_eq!(r["not_applied"]["files"], json!(["status.txt"]), "{r}");
}

#[test]
fn a_change_in_a_repo_without_a_check_is_unchecked() {
    let f = Fixture::new();
    std::fs::remove_file(f.repo.join("throng.toml")).unwrap();
    let edit = json!({"name": "edit_file", "args": {"path": "value.txt", "old": "broken", "new": "fixed"}});
    let (code, r, err) = print_json(&f, json!([{"text": "", "calls": [edit]}, {"text": "Fixed value.txt."}]), &[]);
    let v = verdict_of(&r);
    assert_eq!((code, v["outcome"].as_str()), (3, Some("unchecked_change")), "{r}\n{err}");
    assert_eq!(v["evidence"], "none");
    assert_eq!(v["checks"]["ran"], false);
    let hints: Vec<&str> = err.lines().filter(|l| l.contains("[check.test]")).collect();
    assert_eq!(hints.len(), 1, "one line on how to add a check:\n{err}");
}

#[test]
fn ask_mode_answer_exits_0() {
    let f = Fixture::new();
    let (code, r, err) = print_json(&f, json!([{"text": "value.txt holds the word broken."}]), &["--mode", "ask"]);
    let v = verdict_of(&r);
    assert_eq!((code, v["outcome"].as_str()), (0, Some("answered")), "{r}\n{err}");
}

#[test]
fn no_model_prints_one_json_error_line_and_exits_1() {
    let f = Fixture::new();
    let mut c = f.cmd(None);
    c.args(["-p", "x", "--json", "--repo"]).arg(&f.repo);
    let o = run(c, 60);
    let stdout = String::from_utf8_lossy(&o.stdout).to_string();
    let lines: Vec<&str> = stdout.lines().filter(|l| !l.trim().is_empty()).collect();
    assert_eq!(lines.len(), 1, "stdout:\n{stdout}\nstderr:\n{}", String::from_utf8_lossy(&o.stderr));
    let r: Value = serde_json::from_str(lines[0]).unwrap();
    assert_eq!(r["type"], "result");
    assert_eq!(verdict_of(&r)["outcome"], "error");
    assert_eq!(o.status.code(), Some(1));
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains("no model found"), "{err}");
    // The fix names Claude Code's native installer and `throng doctor`, not npm.
    let native = if cfg!(windows) { "irm https://claude.ai/install.ps1 | iex" } else { "curl -fsSL https://claude.ai/install.sh | bash" };
    assert!(err.contains(native), "{err}");
    assert!(err.contains("throng doctor"), "{err}");
    // Claude Code's fix is its native installer, never the npm package (the Codex line may use npm).
    assert!(!err.contains("@anthropic-ai/claude-code"), "{err}");
}

#[test]
fn a_bad_flag_with_json_prints_one_usage_error_line_and_exits_2() {
    let f = Fixture::new();
    let mut c = f.cmd(None);
    c.args(["-p", "x", "--json", "--no-such-flag"]);
    let o = run(c, 60);
    let stdout = String::from_utf8_lossy(&o.stdout).to_string();
    let lines: Vec<&str> = stdout.lines().filter(|l| !l.trim().is_empty()).collect();
    assert_eq!(lines.len(), 1, "stdout:\n{stdout}\nstderr:\n{}", String::from_utf8_lossy(&o.stderr));
    let r: Value = serde_json::from_str(lines[0]).unwrap();
    assert_eq!(r["type"], "result");
    let v = verdict_of(&r);
    assert_eq!((v["outcome"].as_str(), v["exit_code"].as_i64()), (Some("error"), Some(2)), "{r}");
    assert!(r["error"].as_str().unwrap_or("").contains("--no-such-flag"), "{r}");
    assert_eq!(o.status.code(), Some(2));
    // Help is not an error: no result line, exit 0.
    let mut c = f.cmd(None);
    c.args(["-p", "x", "--json", "--help"]);
    let o = run(c, 60);
    assert_eq!(o.status.code(), Some(0));
    assert!(!String::from_utf8_lossy(&o.stdout).contains("\"type\":\"result\""));
}

#[test]
fn bare_throng_without_a_terminal_exits_2_in_plain_text() {
    let f = Fixture::new();
    let mut runs = vec![];
    // A desktop build opens the app when started with no terminal and no
    // session flags; a session flag (--model) asks for the terminal session.
    if !cfg!(feature = "desktop") {
        runs.push(f.cmd(None));
    }
    let mut c = f.cmd(Some(script(json!([{"text": "hi"}]))));
    c.args(["--model", MODEL]);
    runs.push(c);
    for c in runs {
        let o = run(c, 60);
        let all = format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
        assert_eq!(o.status.code(), Some(2), "{all}");
        assert!(!all.contains("\x1b["), "ANSI escapes in: {all:?}");
        assert!(String::from_utf8_lossy(&o.stderr).contains("not a terminal"), "{all}");
        assert_eq!(String::from_utf8_lossy(&o.stderr).lines().count(), 1, "{all}");
    }
}

// ---------- text-protocol lanes (claude-code): no call markup on any surface ----------

/// Call markup a text-protocol lane writes: throng's `<tool>` blocks and
/// Claude's `<invoke>`/`<parameter>`/`<function_calls>` shapes.
fn has_markup(s: &str) -> bool {
    ["<tool ", "<tool>", "</tool>", "<tool_call", "<tool_result", "<invoke", "</invoke>", "<function_calls>", "<function=", "<parameter"].iter().any(|m| s.contains(m))
}

/// A scripted lane that behaves like the claude-code lane: its tool calls are
/// text in the reply (Claude's `<invoke>` markup, then a `<tool>` block).
fn text_lane_script() -> Value {
    let edit = "I'll fix the value.\n\n<function_calls>\n<invoke name=\"edit_file\">\n<parameter name=\"path\">value.txt</parameter>\n<parameter name=\"old\">broken</parameter>\n<parameter name=\"new\">fixed</parameter>\n</invoke>\n</function_calls>";
    let check = "Now the check.\n<tool name=\"check\">{}</tool>\n<tool_result>made up: 1 passed</tool_result>";
    json!({"kind": "mock-cli", "text_tools": true, "scripts": [{"match": "", "replies": [{"text": edit}, {"text": check}, {"text": "Fixed value.txt. check: pass, 1 test."}]}]})
}

#[test]
fn a_text_protocol_lane_runs_its_calls_and_shows_no_markup() {
    let f = Fixture::new();
    let mut c = f.cmd(Some(text_lane_script()));
    c.args(["-p", "make the failing test pass", "--json", "--model", MODEL, "--repo"]).arg(&f.repo);
    let o = run(c, 180);
    let stdout = String::from_utf8_lossy(&o.stdout).to_string();
    let events: Vec<Value> = stdout.lines().filter_map(|l| serde_json::from_str::<Value>(l).ok()).collect();
    let result = events.iter().find(|e| e["type"] == "result").unwrap_or_else(|| panic!("no result line:\n{stdout}"));
    // The calls written as text ran: the edit landed and the check passed.
    assert_eq!((o.status.code(), result["verdict"]["outcome"].as_str()), (Some(0), Some("verified_change")), "{stdout}");
    assert!(f.test_passes());
    let tools: Vec<&str> = events.iter().filter(|e| e["type"] == "session.tool" && e["phase"] == "start").filter_map(|e| e["name"].as_str()).collect();
    assert_eq!(tools, ["edit_file", "check"], "{stdout}");
    // No markup in any message event (deltas and finals) or the final message.
    let texts: Vec<&str> = events.iter().filter(|e| e["type"] == "session.message").filter_map(|e| e["text"].as_str()).collect();
    assert!(!texts.is_empty());
    for t in &texts {
        assert!(!has_markup(t), "markup in a message event: {t:?}");
    }
    let shown: String = texts.concat();
    assert!(shown.contains("I'll fix the value.") && shown.contains("Now the check."), "the words around the calls stay: {shown:?}");
    assert!(!shown.contains("made up"), "made-up tool results are not shown: {shown:?}");
    let final_text = result["outcome"]["text"].as_str().unwrap_or("");
    assert_eq!(final_text, "Fixed value.txt. check: pass, 1 test.");
    assert_eq!(result["outcome"]["verified"], true);
}

#[test]
fn bridge_events_of_a_text_protocol_lane_carry_no_markup() {
    let f = Fixture::new();
    let mut c = f.cmd(Some(text_lane_script()));
    c.args(["serve", "--port", "0", "--token", "t0k", "--exit-with-stdin"]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    let mut g = Guard(c.spawn().unwrap());
    let mut out = BufReader::new(g.0.stdout.take().unwrap());
    let mut first = String::new();
    out.read_line(&mut first).unwrap();
    std::thread::spawn(move || std::io::copy(&mut out, &mut std::io::sink()));
    let port = serde_json::from_str::<Value>(&first).unwrap()["port"].as_u64().unwrap() as u16;
    let mut ws = Ws::connect(port, "t0k");
    let open = http_post(port, "t0k", "/api/session.open", &json!({"repo": f.repo, "mode": "verified", "model": MODEL}));
    let id = open["ok"]["id"].as_str().unwrap_or_else(|| panic!("{open}")).to_string();
    let sent = http_post(port, "t0k", "/api/session.send", &json!({"id": id, "text": "make the failing test pass"}));
    assert_eq!(sent["ok"]["started"], true, "{sent}");
    let t0 = Instant::now();
    let mut messages = vec![];
    let end = loop {
        assert!(t0.elapsed() < Duration::from_secs(120), "no turn end within 120 s");
        let m: Value = serde_json::from_str(&ws.next().expect("bridge closed the socket")).unwrap();
        if m["t"] == "session" && m["event"]["type"] == "session.message" {
            messages.push(m["event"]["text"].as_str().unwrap_or("").to_string());
        }
        if m["t"] == "session" && m["event"]["type"] == "session.turn" && m["event"]["phase"] == "end" {
            break m;
        }
    };
    assert!(!messages.is_empty());
    for t in &messages {
        assert!(!has_markup(t), "markup in a bridge message event: {t:?}");
    }
    assert!(!has_markup(end["event"]["text"].as_str().unwrap_or("")), "{end}");
    assert!(!has_markup(end["event"]["outcome"]["text"].as_str().unwrap_or("")), "{end}");
    assert_eq!(end["event"]["verdict"]["outcome"], "verified_change", "{end}");
    assert_eq!(end["event"]["outcome"]["verified"], true, "{end}");
    assert!(f.test_passes());
}

// ---------- the `throng serve` bridge ----------

/// A child process killed when the test ends, passed or not.
struct Guard(Child);

impl Drop for Guard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn http_post(port: u16, token: &str, path: &str, body: &Value) -> Value {
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(60))).unwrap();
    let b = body.to_string();
    write!(s, "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nx-throng-token: {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{b}", b.len()).unwrap();
    let mut resp = String::new();
    s.read_to_string(&mut resp).unwrap();
    let body = resp.split_once("\r\n\r\n").map(|x| x.1).unwrap_or("");
    serde_json::from_str(body).unwrap_or_else(|e| panic!("{e}: {resp}"))
}

/// Just enough of a WebSocket client to read the bridge's text pushes.
struct Ws(TcpStream);

impl Ws {
    fn connect(port: u16, token: &str) -> Ws {
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        write!(
            s,
            "GET /ws?token={token} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n"
        )
        .unwrap();
        s.set_read_timeout(Some(Duration::from_secs(120))).unwrap();
        let mut head = vec![];
        let mut b = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            s.read_exact(&mut b).unwrap();
            head.push(b[0]);
        }
        assert!(head.starts_with(b"HTTP/1.1 101"), "{}", String::from_utf8_lossy(&head));
        Ws(s)
    }

    /// The next text message, or None when the socket closes or times out.
    fn next(&mut self) -> Option<String> {
        loop {
            let mut h = [0u8; 2];
            self.0.read_exact(&mut h).ok()?;
            let mut len = (h[1] & 0x7f) as u64;
            if len == 126 {
                let mut e = [0u8; 2];
                self.0.read_exact(&mut e).ok()?;
                len = u16::from_be_bytes(e) as u64;
            } else if len == 127 {
                let mut e = [0u8; 8];
                self.0.read_exact(&mut e).ok()?;
                len = u64::from_be_bytes(e);
            }
            let mut mask = [0u8; 4];
            if h[1] & 0x80 != 0 {
                self.0.read_exact(&mut mask).ok()?;
            }
            let mut p = vec![0u8; len as usize];
            self.0.read_exact(&mut p).ok()?;
            if h[1] & 0x80 != 0 {
                for (i, b) in p.iter_mut().enumerate() {
                    *b ^= mask[i % 4];
                }
            }
            match h[0] & 0x0f {
                0x1 => return Some(String::from_utf8_lossy(&p).to_string()),
                0x8 => return None,
                _ => continue,
            }
        }
    }
}

#[test]
fn serve_turn_end_event_carries_the_verdict() {
    let f = Fixture::new();
    let edit = json!({"name": "edit_file", "args": {"path": "value.txt", "old": "broken", "new": "fixed"}});
    let mut c = f.cmd(Some(script(json!([{"text": "", "calls": [edit]}, {"text": "Fixed value.txt."}]))));
    c.args(["serve", "--port", "0", "--token", "t0k", "--exit-with-stdin"]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    let mut g = Guard(c.spawn().unwrap());
    let mut out = BufReader::new(g.0.stdout.take().unwrap());
    let mut first = String::new();
    out.read_line(&mut first).unwrap();
    // Keep draining stdout so the bridge never writes into a closed pipe.
    std::thread::spawn(move || std::io::copy(&mut out, &mut std::io::sink()));
    let port = serde_json::from_str::<Value>(&first).unwrap()["port"].as_u64().unwrap() as u16;
    let mut ws = Ws::connect(port, "t0k");
    let open = http_post(port, "t0k", "/api/session.open", &json!({"repo": f.repo, "mode": "verified", "model": MODEL}));
    let id = open["ok"]["id"].as_str().unwrap_or_else(|| panic!("{open}")).to_string();
    let sent = http_post(port, "t0k", "/api/session.send", &json!({"id": id, "text": "make the failing test pass"}));
    assert_eq!(sent["ok"]["started"], true, "{sent}");
    let t0 = Instant::now();
    let end = loop {
        assert!(t0.elapsed() < Duration::from_secs(120), "no turn end within 120 s");
        let m: Value = serde_json::from_str(&ws.next().expect("bridge closed the socket")).unwrap();
        if m["t"] == "session" && m["event"]["type"] == "session.turn" && m["event"]["phase"] == "end" {
            break m;
        }
    };
    let v = &end["event"]["verdict"];
    assert_eq!(v["schema"], "throng.verdict/1", "{end}");
    assert_eq!(v["outcome"], "verified_change", "{end}");
    assert_eq!(v["exit_code"], 0);
    assert_eq!(v["files_changed"], json!(["value.txt"]));
    assert!(v["cost"]["billed_to"].is_string());
    // The outcome the extension already reads is still there.
    assert_eq!(end["event"]["outcome"]["applied"], json!(["value.txt"]));
    assert!(f.test_passes());
}

// ---------- MCP ----------

type Lines<'a> = &'a mut dyn Iterator<Item = std::io::Result<String>>;

fn mcp_call(stdin: &mut impl Write, lines: Lines, id: u64, method: &str, params: Value) -> Value {
    writeln!(stdin, "{}", json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})).unwrap();
    stdin.flush().unwrap();
    for l in lines {
        let v: Value = serde_json::from_str(&l.unwrap()).unwrap();
        if v["id"] == id {
            return v;
        }
    }
    panic!("no reply to {method}");
}

/// Call throng_verify: (the tool result, its verdict), checking the verdict is
/// both structured content and a JSON text block.
fn mcp_verify(stdin: &mut impl Write, lines: Lines, id: u64, repo: &std::path::Path) -> (Value, Value) {
    let r = mcp_call(stdin, lines, id, "tools/call", json!({"name": "throng_verify", "arguments": {"repo": repo}}));
    let res = r["result"].clone();
    let v = res["structuredContent"]["verdict"].clone();
    assert_eq!(v["schema"], "throng.verdict/1", "{r}");
    let block = res["content"].as_array().unwrap().iter().filter_map(|c| c["text"].as_str()).find(|t| t.starts_with("{\"verdict\"")).map(String::from);
    let parsed: Value = serde_json::from_str(&block.expect("a verdict text block")).unwrap();
    assert_eq!(parsed["verdict"], v);
    (res, v)
}

#[test]
fn mcp_throng_verify_carries_the_verdict() {
    let f = Fixture::new();
    let mut c = f.cmd(None);
    c.arg("mcp").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    let mut g = Guard(c.spawn().unwrap());
    let mut stdin = g.0.stdin.take().unwrap();
    let out = g.0.stdout.take().unwrap();
    // A reader thread, so a stuck server fails the test instead of hanging it.
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for l in BufReader::new(out).lines() {
            if tx.send(l).is_err() {
                break;
            }
        }
    });
    let mut lines = std::iter::from_fn(|| rx.recv_timeout(Duration::from_secs(120)).ok());
    mcp_call(&mut stdin, &mut lines, 1, "initialize", json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "test", "version": "0"}}));
    let (res, v) = mcp_verify(&mut stdin, &mut lines, 2, &f.repo);
    assert_eq!(res["isError"], true);
    assert_eq!((v["outcome"].as_str(), v["exit_code"].as_i64()), (Some("not_verified"), Some(3)), "{v}");
    assert_eq!(v["checks"]["failed"], 1);
    std::fs::write(f.repo.join("value.txt"), "fixed\n").unwrap();
    let (_, v) = mcp_verify(&mut stdin, &mut lines, 3, &f.repo);
    // Passing, and not a git repository: nothing uncommitted to call a change.
    assert_eq!(v["outcome"], "no_change", "{v}");
    assert_eq!(v["checks"]["passed"], 1);
    drop(stdin);
}
