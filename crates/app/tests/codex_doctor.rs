//! `throng doctor` and the ChatGPT plan: it finds a signed-in Codex, names the
//! model throng would use through it, and keeps the detection order (API keys,
//! then the Claude plan, then a running Ollama, then the ChatGPT plan). Runs the real
//! binary against a fake `codex` (a script answering `login status` and
//! `debug models`) in an environment with no keys, no Claude Code and no
//! Ollama. No model is called.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;

const EXE: &str = env!("CARGO_BIN_EXE_throng");

/// One scenario at a time: scripts are written and run in turn.
static SERIAL: Mutex<()> = Mutex::new(());

fn catalog() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("harness").join("tests").join("fixtures").join("codex_debug_models.json")
}

/// A fake `codex` that is signed in with ChatGPT, or not signed in. Every
/// run appends its arguments to `codex-calls.log` next to it.
fn fake_codex(dir: &Path, signed_in: bool) -> PathBuf {
    let (text, code) = if signed_in { ("Logged in using ChatGPT", 0) } else { ("Not logged in", 1) };
    let cat = catalog().display().to_string();
    let log = dir.join("codex-calls.log").display().to_string();
    if cfg!(windows) {
        let p = dir.join("codex.cmd");
        let s = format!("@echo off\r\necho %*>> \"{log}\"\r\nif /i \"%~1\"==\"login\" (echo {text} 1>&2& exit /b {code})\r\nif /i \"%~1\"==\"debug\" (type \"{cat}\"& exit /b 0)\r\nexit /b 2\r\n");
        std::fs::write(&p, s).unwrap();
        p
    } else {
        let p = dir.join("codex");
        let s = format!("#!/bin/sh\necho \"$*\" >> '{log}'\ncase \"$1\" in\n  login) echo \"{text}\" >&2; exit {code} ;;\n  debug) cat '{cat}'; exit 0 ;;\nesac\nexit 2\n");
        std::fs::write(&p, s).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        p
    }
}

struct Env {
    _tmp: tempfile::TempDir,
    root: PathBuf,
}

impl Env {
    fn new() -> Env {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_path_buf();
        std::fs::create_dir_all(root.join("repo")).unwrap();
        std::fs::create_dir_all(root.join("home")).unwrap();
        std::fs::write(root.join("config.toml"), "").unwrap();
        Env { _tmp: tmp, root }
    }

    /// `throng doctor` with `codex` as THRONG_CODEX and `extra` variables set:
    /// (exit code, stdout).
    fn doctor(&self, codex: &Path, extra: &[(&str, String)]) -> (i32, String) {
        let repo = self.root.join("repo").display().to_string();
        self.run(&["doctor", "--repo", &repo], codex, extra)
    }

    /// `throng <args>` isolated the same way: (exit code, stdout).
    fn run(&self, args: &[&str], codex: &Path, extra: &[(&str, String)]) -> (i32, String) {
        let (code, out, _) = self.run_err(args, codex, extra);
        (code, out)
    }

    /// Like `run`, with stderr: (exit code, stdout, stderr).
    fn run_err(&self, args: &[&str], codex: &Path, extra: &[(&str, String)]) -> (i32, String, String) {
        let mut c = Command::new(EXE);
        c.args(args)
            .env("THRONG_HOME", self.root.join("home"))
            .env("THRONG_CONFIG", self.root.join("config.toml"))
            .env("THRONG_CODEX", codex)
            .env("THRONG_CLAUDE", self.root.join("no-claude").join(if cfg!(windows) { "claude.exe" } else { "claude" }))
            .env("CLAUDE_CONFIG_DIR", self.root.join("no-claude"))
            .env("OLLAMA_HOST", "127.0.0.1:9")
            .env_remove("CLAUDE_CODE_OAUTH_TOKEN")
            .env_remove("CODEX_API_KEY")
            .env_remove("GOOGLE_API_KEY")
            .env_remove("THRONG_TEST_SCRIPT")
            .env_remove("THRONG_NO_SETUP")
            .stdin(Stdio::null());
        for (k, _) in std::env::vars() {
            if k.ends_with("_API_KEY") {
                c.env_remove(k);
            }
        }
        for (k, v) in extra {
            c.env(k, v);
        }
        let o = c.output().unwrap();
        (o.status.code().unwrap_or(-1), String::from_utf8_lossy(&o.stdout).into_owned(), String::from_utf8_lossy(&o.stderr).into_owned())
    }
}

#[test]
fn doctor_finds_a_chatgpt_signed_in_codex_and_uses_its_default_model() {
    let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let e = Env::new();
    let codex = fake_codex(&e.root, true);
    let (code, out) = e.doctor(&codex, &[]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("ok  Codex: signed in with ChatGPT (codex/gpt-6.3-astra uses your ChatGPT plan"), "{out}");
    assert!(out.contains("Model: codex/gpt-6.3-astra (Codex is signed in with ChatGPT: your ChatGPT plan, no API key)"), "{out}");
}

#[test]
fn doctor_says_how_to_sign_in_when_codex_is_signed_out() {
    let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let e = Env::new();
    let codex = fake_codex(&e.root, false);
    let (code, out) = e.doctor(&codex, &[]);
    assert_eq!(code, 1, "nothing usable: {out}");
    assert!(out.contains("--  Codex: installed (") && out.contains("but not signed in: run `codex login`"), "{out}");
    assert!(out.contains("Model: none found"), "{out}");
    let (code, out) = e.doctor(&e.root.join("missing").join("codex.exe"), &[]);
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("--  Codex: THRONG_CODEX points to"), "{out}");
}

#[test]
fn keys_and_the_claude_plan_come_before_the_chatgpt_plan() {
    let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let e = Env::new();
    let codex = fake_codex(&e.root, true);
    // A signed-in Claude Code: the executable exists and has a login token.
    let claude = e.root.join("claude-bin").join(if cfg!(windows) { "claude.exe" } else { "claude" });
    std::fs::create_dir_all(claude.parent().unwrap()).unwrap();
    std::fs::write(&claude, "").unwrap();
    let (code, out) = e.doctor(&codex, &[("THRONG_CLAUDE", claude.display().to_string()), ("CLAUDE_CODE_OAUTH_TOKEN", "token".into())]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("Model: claude-code/"), "the Claude plan wins over the ChatGPT plan: {out}");
    assert!(out.contains("ok  Codex: signed in with ChatGPT"), "Codex is still reported: {out}");
    let (code, out) = e.doctor(&codex, &[("OPENAI_API_KEY", "sk-test".into())]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("Model: openai/") && out.contains("OPENAI_API_KEY is set"), "a key wins: {out}");
}

/// Local stays local (SEC-6): with Ollama running, Ollama is the model even
/// when Codex is signed in with ChatGPT.
#[test]
fn a_running_ollama_comes_before_the_chatgpt_plan() {
    let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let e = Env::new();
    let codex = fake_codex(&e.root, true);
    let ollama = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let (code, out) = e.doctor(&codex, &[("OLLAMA_HOST", ollama.local_addr().unwrap().to_string())]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("Model: ollama/") && out.contains("Ollama is running"), "Ollama wins over the ChatGPT plan: {out}");
    assert!(out.contains("ok  Codex: signed in with ChatGPT"), "Codex is still reported: {out}");
}

/// When detection hands a session to Codex, throng says so once, on stderr:
/// prompts and repository content now go to OpenAI.
#[test]
fn the_first_automatic_codex_pick_prints_a_notice_once() {
    let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let e = Env::new();
    let codex = fake_codex(&e.root, true);
    let repo = e.root.join("repo").display().to_string();
    let args = ["-p", "say hello", "--json", "--mode", "ask", "--repo", &repo];
    let (_, out, err) = e.run_err(&args, &codex, &[]);
    assert!(err.contains("using your ChatGPT plan through Codex") && err.contains("OpenAI"), "stderr: {err}\nstdout: {out}");
    assert!(!out.contains("ChatGPT plan through Codex"), "the notice is not on stdout: {out}");
    let (_, _, err) = e.run_err(&args, &codex, &[]);
    assert!(!err.contains("using your ChatGPT plan through Codex"), "shown once: {err}");
}

#[test]
fn a_run_with_a_configured_model_starts_no_codex_process() {
    let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let e = Env::new();
    let codex = fake_codex(&e.root, true);
    // The lead is configured: nothing needs detecting, so Codex is never asked.
    std::fs::write(e.root.join("config.toml"), "[models]\nlead = \"mock-cli/lead\"\n").unwrap();
    let script = e.root.join("script.json");
    std::fs::write(&script, r#"{"kind": "mock-cli", "scripts": [{"match": "", "replies": [{"text": "hello"}]}]}"#).unwrap();
    let repo = e.root.join("repo").display().to_string();
    let (_, out) = e.run(&["-p", "say hello", "--json", "--repo", &repo], &codex, &[("THRONG_TEST_SCRIPT", script.display().to_string())]);
    assert!(out.lines().any(|l| l.contains("\"type\":\"result\"")), "the run finished: {out}");
    let calls = std::fs::read_to_string(e.root.join("codex-calls.log")).unwrap_or_default();
    assert_eq!(calls, "", "codex was started: {calls}");
}
