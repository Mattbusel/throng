//! The `codex` model lane (a ChatGPT plan through `codex exec`), against a
//! fake `codex` executable: a script that answers `login status` and
//! `debug models` and replays a recorded `codex exec --json` event stream.
//! No real Codex process starts here.
//!
//! Fixtures:
//! - `codex_exec_pong.jsonl`: one real `codex exec --json` stream (Codex CLI
//!   0.179.0-alpha.5.1, ChatGPT login, prompt "Reply with exactly the word
//!   pong.", run with the lane's flags). Only the thread id was zeroed.
//! - `codex_debug_models.json`: the slug, visibility, priority and a few other
//!   fields of every model in that CLI's `codex debug models` output.
//!
//! The fake records its argv, its stdin, a listing of its working folder, a
//! copy of the instructions file and every `login status`, so the tests see
//! exactly what Codex would.

use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use throng_engine::{Engine, EngineConfig};
use throng_harness::llm::codex_lane::{
    self, canonical_model, default_model_from_catalog, find_in, parse_events, parse_login_status, parse_reg_packages, split_model, windows_package_version, CodexLane, Login, Sources, Via,
};
use throng_harness::llm::sched::LlmScheduler;
use throng_harness::llm::{pricing, ChatRequest, Message, Provider, Role, ToolCall, ToolSpec};
use throng_harness::session::config::{detect, key_set, resolve_provider, Config, LocalProviders, ModelSpec};
use throng_harness::session::cost::{billed_to, billed_to_in, price_call};
use throng_harness::session::verdict::Outcome;
use throng_harness::session::{Mode, Session, SessionOptions};

/// Tests that set THRONG_CODEX or write and run scripts take this lock: the
/// environment is process-wide, and a script must not be written while another
/// thread forks (Linux "text file busy").
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("fixtures").join(name)
}

fn pong_stream() -> String {
    std::fs::read_to_string(fixture("codex_exec_pong.jsonl")).unwrap()
}

/// The real stream with its message text replaced.
fn stream_saying(text: &str) -> String {
    pong_stream()
        .lines()
        .map(|l| {
            let mut v: Value = serde_json::from_str(l).unwrap();
            if v["type"] == "item.completed" {
                v["item"]["text"] = json!(text);
            }
            v.to_string()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

enum FakeLogin {
    ChatGpt,
    ApiKey,
    None,
    /// Signed in with ChatGPT once the file `signed-in` exists in the fake's folder.
    WhenMarked,
}

/// What the fake does for `exec`.
enum FakeExec<'a> {
    /// Replay these events, refusing `--disable <reject>` the way a Codex
    /// without that feature does.
    Replay { events: &'a str, reject: Option<&'a str> },
    /// Never read the prompt and never finish (a stuck Codex).
    Hang,
    /// Start a child process that keeps running (the npm launcher chain:
    /// cmd.exe or node in front of the native codex) and wait for it. The
    /// child appends a line to `heartbeat.txt` about every 0.5 to 1 s, for at
    /// most about 30 s, so a test run without the fix leaves nothing running
    /// for long. The fake writes its working folder to `cwd-path.txt`.
    SpawnChild,
    /// A Codex that has no such command-line flag at all: any exec that
    /// passes it fails the way clap does ("unexpected argument '<flag>'
    /// found"). Each exec appends a line to `execs.txt`.
    NoFlag(&'a str),
}

struct Fake {
    dir: tempfile::TempDir,
    exe: PathBuf,
}

impl Fake {
    /// A fake `codex` that replays `events` for `exec`, and refuses
    /// `--disable <reject>` the way a Codex without that feature does.
    fn new(login: FakeLogin, events: &str, reject: Option<&str>) -> Fake {
        Fake::build(login, FakeExec::Replay { events, reject })
    }

    /// Every `login status` is logged to `logins.txt`, every exec's argv to
    /// `args.txt`.
    fn build(login: FakeLogin, exec: FakeExec) -> Fake {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path().to_path_buf();
        std::fs::copy(fixture("codex_debug_models.json"), d.join("models.json")).unwrap();
        let p = |n: &str| d.join(n).display().to_string();
        let marker = p("signed-in");
        let logins = p("logins.txt");
        let fixed = |text: &str, code: i32| (text.to_string(), code);
        let login = match login {
            FakeLogin::ChatGpt => Ok(fixed("Logged in using ChatGPT", 0)),
            FakeLogin::ApiKey => Ok(fixed("Logged in using an API key - sk-proj-***", 0)),
            FakeLogin::None => Ok(fixed("Not logged in", 1)),
            FakeLogin::WhenMarked => Err(()),
        };
        let (events, reject, hang, spawn, no_flag) = match exec {
            FakeExec::Replay { events, reject } => (events.to_string(), reject, false, false, None),
            FakeExec::Hang => (String::new(), None, true, false, None),
            FakeExec::SpawnChild => (String::new(), None, false, true, None),
            FakeExec::NoFlag(flag) => (String::new(), None, false, false, Some(flag)),
        };
        std::fs::write(d.join("events.jsonl"), events).unwrap();
        let exe = if cfg!(windows) {
            let login_cmd = match &login {
                Ok((text, code)) => format!("echo {text} 1>&2\r\nexit /b {code}\r\n"),
                Err(()) => format!("if exist \"{marker}\" (echo Logged in using ChatGPT 1>&2& exit /b 0)\r\necho Not logged in 1>&2\r\nexit /b 1\r\n"),
            };
            let reject = reject.map(|f| format!("echo %* | findstr /C:\"--disable {f}\" >nul && (echo Error: Unknown feature flag: {f} 1>&2& exit /b 1)\r\n")).unwrap_or_default();
            // `goto spin` loops inside cmd itself, so killing the fake leaves nothing behind.
            let exec_cmd = if let Some(flag) = no_flag {
                format!(
                    "echo x>> \"{execs}\"\r\necho %* | findstr /C:\"{flag}\" >nul && (echo error: unexpected argument '{flag}' found 1>&2& exit /b 2)\r\ntype \"{events}\"\r\nexit /b 0\r\n",
                    execs = p("execs.txt"),
                    events = p("events.jsonl"),
                )
            } else if hang {
                ":spin\r\ngoto spin\r\n".to_string()
            } else if spawn {
                // cmd.exe -> cmd.exe (child.cmd) -> ping.exe: killing only the
                // first leaves the other two running.
                std::fs::write(d.join("child.cmd"), format!("@echo off\r\nfor /l %%i in (1,1,30) do (echo x>> \"{hb}\"& ping -n 2 127.0.0.1 >nul)\r\nexit /b 0\r\n", hb = p("heartbeat.txt"))).unwrap();
                format!("cd > \"{cwd}\"\r\ncmd /c \"{child}\"\r\nexit /b 0\r\n", cwd = p("cwd-path.txt"), child = p("child.cmd"))
            } else {
                format!(
                    "{reject}dir /b /a > \"{cwd}\" 2>nul\r\ncopy /y \"..\\instructions.md\" \"{ins}\" >nul\r\nfindstr \"^\" > \"{stdin}\"\r\ntype \"{events}\"\r\nexit /b 0\r\n",
                    cwd = p("cwd.txt"),
                    ins = p("instructions.txt"),
                    stdin = p("stdin.txt"),
                    events = p("events.jsonl"),
                )
            };
            let script = format!(
                "@echo off\r\nif /i \"%~1\"==\"login\" goto login\r\nif /i \"%~1\"==\"debug\" goto models\r\nif /i \"%~1\"==\"exec\" goto exec\r\nexit /b 2\r\n:login\r\necho x>> \"{logins}\"\r\n{login_cmd}:models\r\ntype \"{models}\"\r\nexit /b 0\r\n:exec\r\necho %*> \"{args}\"\r\n{exec_cmd}",
                models = p("models.json"),
                args = p("args.txt"),
            );
            let exe = d.join("codex.cmd");
            std::fs::write(&exe, script).unwrap();
            exe
        } else {
            let login_sh = match &login {
                Ok((text, code)) => format!("echo \"{text}\" >&2; exit {code}"),
                Err(()) => format!("if [ -f '{marker}' ]; then echo \"Logged in using ChatGPT\" >&2; exit 0; fi; echo \"Not logged in\" >&2; exit 1"),
            };
            let reject = reject.map(|f| format!("    case \" $* \" in *\" --disable {f} \"*) echo \"Error: Unknown feature flag: {f}\" >&2; exit 1 ;; esac\n")).unwrap_or_default();
            // `exec sleep` replaces the shell, so killing the fake leaves nothing behind.
            let exec_sh = if let Some(flag) = no_flag {
                format!(
                    "    echo x >> '{execs}'\n    case \" $* \" in *\" {flag} \"*) echo \"error: unexpected argument '{flag}' found\" >&2; exit 2 ;; esac\n    cat '{events}'\n    exit 0 ;;\n",
                    execs = p("execs.txt"),
                    events = p("events.jsonl"),
                )
            } else if hang {
                "    exec sleep 60 ;;\n".to_string()
            } else if spawn {
                // sh -> sh (child.sh): killing only the first leaves the child running.
                std::fs::write(d.join("child.sh"), format!("i=0\nwhile [ $i -lt 60 ]; do echo x >> '{hb}'; sleep 0.5; i=$((i+1)); done\n", hb = p("heartbeat.txt"))).unwrap();
                format!("    pwd > '{cwd}'\n    sh '{child}'\n    exit 0 ;;\n", cwd = p("cwd-path.txt"), child = p("child.sh"))
            } else {
                format!(
                    "{reject}    ls -A > '{cwd}'\n    ls -ld .. > '{mode}'\n    cp ../instructions.md '{ins}'\n    cat > '{stdin}'\n    cat '{events}'\n    exit 0 ;;\n",
                    cwd = p("cwd.txt"),
                    mode = p("mode.txt"),
                    ins = p("instructions.txt"),
                    stdin = p("stdin.txt"),
                    events = p("events.jsonl"),
                )
            };
            let script = format!(
                "#!/bin/sh\ncase \"$1\" in\n  login) echo x >> '{logins}'; {login_sh} ;;\n  debug) cat '{models}'; exit 0 ;;\n  exec)\n    printf '%s\\n' \"$*\" > '{args}'\n{exec_sh}esac\nexit 2\n",
                models = p("models.json"),
                args = p("args.txt"),
            );
            let exe = d.join("codex");
            std::fs::write(&exe, script).unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
            exe
        };
        Fake { dir, exe }
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.dir.path().join(name)).unwrap_or_default()
    }

    /// Point this process's Codex lane at the fake.
    fn install(&self) {
        std::env::set_var("THRONG_CODEX", &self.exe);
        std::env::remove_var("CODEX_API_KEY");
    }
}

fn msg(role: Role, content: &str) -> Message {
    Message { role, content: content.into(), tool_calls: vec![], tool_call_id: None, raw: None, cache: false }
}

fn req(model: &str, messages: Vec<Message>) -> ChatRequest {
    ChatRequest { model: model.into(), messages, tools: vec![], native_tools: false, temperature: None, seed: None, max_tokens: 1024, num_ctx: None }
}

fn read_file_spec() -> ToolSpec {
    ToolSpec { name: "read_file".into(), description: "Read a file of the repository.".into(), parameters: json!({"type": "object", "properties": {"path": {"type": "string"}}}) }
}

// ----- parsing, without any process -----

#[test]
fn real_stream_gives_text_and_usage_with_cached_tokens_split_out() {
    let (text, u) = parse_events(&pong_stream()).unwrap();
    assert_eq!(text, "pong");
    // Codex: input 2,970 of which 2,432 cached; throng's input is the uncached part.
    assert_eq!((u.input_tokens, u.output_tokens, u.cache_read_tokens, u.cache_write_tokens), (538, 5, 2432, 0));
}

#[test]
fn failures_in_the_stream_are_classified() {
    let limit = parse_events(r#"{"type":"turn.failed","error":{"message":"You've hit your usage limit. Upgrade to Pro or try again in 2 hours."}}"#).unwrap_err();
    assert!(!limit.retryable, "plan limits are not retried");
    let busy = parse_events(r#"{"type":"error","message":"stream disconnected before completion: 429 Too Many Requests"}"#).unwrap_err();
    assert!(busy.retryable && busy.retry_after_ms.is_some());
    assert!(codex_lane::classify("Not logged in. Run `codex login`").auth);
    assert!(parse_events("not json at all").is_err());
    assert!(parse_events(r#"{"type":"turn.started"}"#).is_err(), "a stream without a message is an error");
    // A commentary message and a final answer: the final answer wins.
    let two = "{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\"thinking aloud\",\"phase\":\"commentary\"}}\n{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\"the answer\",\"phase\":\"final_answer\"}}\n{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\"later note\"}}";
    assert_eq!(parse_events(two).unwrap().0, "the answer");
}

#[test]
fn default_model_is_the_first_model_codex_lists() {
    let real = std::fs::read_to_string(fixture("codex_debug_models.json")).unwrap();
    assert_eq!(default_model_from_catalog(&real).as_deref(), Some("gpt-6.3-astra"));
    // Hidden models are skipped even with a better priority.
    let hidden = r#"{"models":[{"slug":"secret","visibility":"hide","priority":0},{"slug":"b","visibility":"list","priority":5},{"slug":"a","visibility":"list","priority":3}]}"#;
    assert_eq!(default_model_from_catalog(hidden).as_deref(), Some("a"));
    assert_eq!(default_model_from_catalog("{}"), None);
}

#[test]
fn model_names_effort_and_login_text() {
    assert_eq!(split_model("gpt-6.2-astra@high").unwrap(), ("gpt-6.2-astra".to_string(), Some("high".to_string())));
    assert_eq!(split_model("gpt-6.2-astra").unwrap(), ("gpt-6.2-astra".to_string(), None));
    assert!(split_model("gpt-6.2-astra@\"x\"").is_err(), "an effort is a plain word");
    assert_eq!(canonical_model("gpt-6.2-astra@low"), "gpt-6.2-astra");
    assert_eq!(parse_login_status(true, "Logged in using ChatGPT"), Login::ChatGpt);
    assert_eq!(parse_login_status(true, "Logged in using an API key - sk-***"), Login::ApiKey);
    assert_eq!(parse_login_status(false, "Not logged in"), Login::No);
    assert_eq!(parse_login_status(true, "Not logged in"), Login::No);
    // `codex` as a model spec is the lane; bare model names stay on the API.
    assert_eq!(ModelSpec::parse("codex/gpt-6.2-astra").unwrap(), ModelSpec::new("codex", "gpt-6.2-astra"));
    assert_eq!(ModelSpec::parse("codex-mini-latest").unwrap().provider, "openai");
}

#[test]
fn conversation_carries_tool_calls_and_named_results() {
    let mut a = msg(Role::Assistant, "Reading first.");
    a.tool_calls = vec![ToolCall { id: "cx7".into(), name: "read_file".into(), args: json!({"path": "a.py"}) }];
    let mut t = msg(Role::Tool, "def f(): pass");
    t.tool_call_id = Some("cx7".into());
    let r = req("gpt-6.2-astra", vec![msg(Role::System, "be exact"), msg(Role::User, "fix a.py"), a, t]);
    let (ins, body) = codex_lane::render(&r, &[read_file_spec()]);
    assert!(ins.contains("be exact") && ins.contains("<tool name=\"read_file\">") && ins.contains("- read_file(path)"), "{ins}");
    let (u, c, res) =
        (body.find("[User]\nfix a.py").unwrap(), body.find("<tool name=\"read_file\">{\"path\":\"a.py\"}</tool>").unwrap(), body.find("[Tool result: read_file]\ndef f(): pass").unwrap());
    assert!(u < c && c < res, "{body}");
    assert!(!body.contains("be exact"), "system text goes to the instructions, not stdin");
}

// ----- finding Codex -----

#[test]
fn discovery_order_env_then_path_then_app() {
    let tmp = tempfile::tempdir().unwrap();
    let mk = |rel: &str| {
        let p = tmp.path().join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, "x").unwrap();
        p
    };
    let exe = if cfg!(windows) { "codex.exe" } else { "codex" };
    let explicit = mk(&format!("explicit/{exe}"));
    let on_path = mk(&format!("bin/{exe}"));
    let old_app = mk("WindowsApps/OpenAI.Codex_26.1201.100.0_x64__abc/app/resources/codex.exe");
    let new_app = mk("WindowsApps/OpenAI.Codex_26.1215.2850.0_x64__abc/app/resources/codex.exe");
    let mac = mk("Applications/Codex.app/Contents/Resources/codex");
    let path_var = tmp.path().join("bin").display().to_string();
    let pkgs = || {
        vec![
            ("OpenAI.CodexPrimaryRuntime.v26_26.1123.915.0_x64__x".to_string(), tmp.path().join("nothing")),
            ("OpenAI.Codex_26.1201.100.0_x64__abc".to_string(), old_app.ancestors().nth(3).unwrap().to_path_buf()),
            ("OpenAI.Codex_26.1215.2850.0_x64__abc".to_string(), new_app.ancestors().nth(3).unwrap().to_path_buf()),
        ]
    };
    let none = || Vec::new();
    let find = |env: &dyn Fn(&str) -> Option<String>, pk: &dyn Fn() -> Vec<(String, PathBuf)>, mac_apps: Vec<PathBuf>| find_in(&Sources { env, windows_packages: pk, mac_apps });
    let mac_apps = vec![tmp.path().join("Applications/Codex.app")];

    // THRONG_CODEX wins over everything.
    let env_all = |k: &str| match k {
        "THRONG_CODEX" => Some(explicit.display().to_string()),
        "PATH" => Some(path_var.clone()),
        _ => None,
    };
    assert_eq!(find(&env_all, &pkgs, mac_apps.clone()).unwrap(), codex_lane::Found { path: explicit.clone(), via: Via::Env });
    // An explicit THRONG_CODEX that does not exist never falls back.
    let env_missing = |k: &str| match k {
        "THRONG_CODEX" => Some(tmp.path().join("gone").display().to_string()),
        "PATH" => Some(path_var.clone()),
        _ => None,
    };
    assert_eq!(find(&env_missing, &pkgs, mac_apps.clone()), None);
    // Then PATH.
    let env_path = |k: &str| (k == "PATH").then(|| path_var.clone());
    assert_eq!(find(&env_path, &pkgs, mac_apps.clone()).unwrap(), codex_lane::Found { path: on_path, via: Via::Path });
    // Then the newest Codex app on Windows, then the macOS bundle.
    let env_none = |_: &str| None;
    let app = find(&env_none, &pkgs, mac_apps.clone()).unwrap();
    if cfg!(windows) {
        assert_eq!(app, codex_lane::Found { path: new_app.clone(), via: Via::WindowsApp });
    } else {
        assert_eq!(app, codex_lane::Found { path: mac.clone(), via: Via::MacApp });
    }
    assert_eq!(find(&env_none, &none, mac_apps.clone()).unwrap(), codex_lane::Found { path: mac, via: Via::MacApp });
    assert_eq!(find(&env_none, &none, vec![]), None);
}

#[test]
fn windows_app_packages_from_the_registry() {
    // `reg query ...\AppModel\Repository\Packages /s /f OpenAI.Codex_ /k /v PackageRootFolder`, as Windows prints it.
    let out = "\r\nHKEY_CURRENT_USER\\Software\\Classes\\Local Settings\\Software\\Microsoft\\Windows\\CurrentVersion\\AppModel\\Repository\\Packages\\OpenAI.Codex_26.1215.2850.0_x64__2p2nqsd0c76g0\r\n    PackageRootFolder    REG_SZ    C:\\Program Files\\WindowsApps\\OpenAI.Codex_26.1215.2850.0_x64__2p2nqsd0c76g0\r\n\r\nEnd of search: 1 match(es) found.\r\n";
    let v = parse_reg_packages(out);
    assert_eq!(v, vec![("OpenAI.Codex_26.1215.2850.0_x64__2p2nqsd0c76g0".to_string(), PathBuf::from("C:\\Program Files\\WindowsApps\\OpenAI.Codex_26.1215.2850.0_x64__2p2nqsd0c76g0"))]);
    assert_eq!(windows_package_version("OpenAI.Codex_26.1215.2850.0_x64__2p2nqsd0c76g0"), Some(vec![26, 1215, 2850, 0]));
    assert_eq!(windows_package_version("OpenAI.CodexPrimaryRuntime.v26-1123-915-0_26.1123.915.0_x64__3k8sg7r9htsxt"), None);
    assert!(windows_package_version("OpenAI.Codex_26.12a_x64__x").is_none());
}

// ----- picking a model with no configuration -----

/// Local stays local: a running Ollama is picked before the cloud Codex
/// lane, which is picked only when nothing else is available. A 0.5.20 user
/// whose running Ollama was detected (nothing saved) keeps Ollama after the
/// upgrade even when Codex is signed in with ChatGPT.
#[test]
fn detection_order_is_keys_then_claude_plan_then_ollama_then_chatgpt_plan() {
    let _g = SERIAL.blocking_lock();
    let fake = Fake::new(FakeLogin::ChatGpt, &pong_stream(), None);
    fake.install();
    let none = |_: &str| None;
    let all = LocalProviders { claude_code: true, codex: true, ollama: true };
    let key = |k: &str| (k == "OPENAI_API_KEY").then(|| "x".to_string());
    assert_eq!(detect(&key, all).unwrap().spec.provider, "openai", "a key is an explicit choice");
    assert_eq!(detect(&none, all).unwrap().spec.provider, "claude-code", "the Claude plan comes first without a key");
    let upgrade = detect(&none, LocalProviders { claude_code: false, codex: true, ollama: true }).unwrap();
    assert_eq!(upgrade.spec.provider, "ollama", "a running Ollama stays ahead of the ChatGPT plan: code that stayed local stays local");
    let chatgpt = detect(&none, LocalProviders { claude_code: false, codex: true, ollama: false }).unwrap();
    // The model is the one Codex reports as its default.
    assert_eq!(chatgpt.spec, ModelSpec::new("codex", "gpt-6.3-astra"));
    assert!(chatgpt.reason.contains("ChatGPT plan"), "{}", chatgpt.reason);
    assert_eq!(detect(&none, LocalProviders { claude_code: false, codex: false, ollama: true }).unwrap().spec.provider, "ollama");
    assert_eq!(detect(&none, LocalProviders::default()), None);
    // `throng run --provider auto` follows the same order.
    assert_eq!(resolve_provider("auto", &none, LocalProviders { claude_code: false, codex: true, ollama: true }), "ollama");
    assert_eq!(resolve_provider("auto", &none, LocalProviders { claude_code: false, codex: true, ollama: false }), "codex");
    // The probe sees the fake's ChatGPT login.
    assert!(codex_lane::chatgpt_signed_in());
    std::env::remove_var("THRONG_CODEX");
}

// ----- calls through the fake -----

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fake_codex_call_is_parsed_priced_and_billed_to_the_chatgpt_plan() {
    let _g = SERIAL.lock().await;
    let fake = Fake::new(FakeLogin::ChatGpt, &pong_stream(), None);
    fake.install();
    let r = req("gpt-6.2-astra", vec![msg(Role::System, "Answer with one word."), msg(Role::User, "Reply with exactly the word pong.")]);
    let seen = Arc::new(Mutex::new(String::new()));
    let s2 = seen.clone();
    let resp = CodexLane.chat(&r, &move |d| s2.lock().unwrap().push_str(d)).await.expect("call");
    assert_eq!(resp.text, "pong");
    assert_eq!(*seen.lock().unwrap(), "pong");
    assert!(resp.tool_calls.is_empty());
    let u = &resp.usage;
    assert_eq!((u.input_tokens, u.output_tokens, u.cache_read_tokens, u.cache_write_tokens), (538, 5, 2432, 0));

    // What Codex was asked to do: one read-only, approval-free, offline exec
    // with throng's instructions, the prompt on stdin, in an empty folder.
    let args = fake.read("args.txt");
    for want in [
        "exec",
        "--json",
        "--ephemeral",
        "--skip-git-repo-check",
        "--ignore-user-config",
        "read-only",
        "approval_policy",
        "never",
        "web_search",
        "disabled",
        "model_instructions_file",
        "--disable shell_tool",
        "--disable unified_exec",
        "--model gpt-6.2-astra",
    ] {
        assert!(args.contains(want), "{want} missing from {args}");
    }
    assert!(!args.contains("danger") && !args.contains("workspace-write"), "{args}");
    assert_eq!(fake.read("stdin.txt").trim(), "Reply with exactly the word pong.");
    assert_eq!(fake.read("cwd.txt").trim(), "", "Codex runs in an empty folder");
    let ins = fake.read("instructions.txt");
    assert!(ins.contains("Answer with one word.") && ins.contains("no tools of your own"), "{ins}");

    // Priced at the OpenAI list price of the model, billed to the ChatGPT plan.
    let usd = price_call("codex", "gpt-6.2-astra", u, None).expect("gpt-6.2-astra is in the price table");
    let p = pricing::price_for("openai", "gpt-6.2-astra").unwrap();
    assert!((usd - u.cost_usd(&p)).abs() < 1e-12 && usd > 0.0, "{usd}");
    assert_eq!(CodexLane.model_price("gpt-6.2-astra@high"), Some(p));
    assert_eq!(billed_to_in("codex", &|_| None), "chatgpt-plan");
    assert_eq!(billed_to_in("codex", &|k| (k == "CODEX_API_KEY").then(|| "sk".to_string())), "api");
    assert_eq!(billed_to("codex"), "chatgpt-plan");
    std::env::remove_var("THRONG_CODEX");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_tools_go_through_the_text_protocol_and_come_back_as_calls() {
    let _g = SERIAL.lock().await;
    let fake = Fake::new(FakeLogin::ChatGpt, &stream_saying("Reading it first.\n<tool name=\"read_file\">{\"path\": \"notes.md\"}</tool>"), None);
    fake.install();
    let mut r = req("gpt-6.2-astra", vec![msg(Role::System, "You are throng."), msg(Role::User, "what is in notes.md?")]);
    r.tools = vec![read_file_spec()];
    r.native_tools = true;
    let resp = CodexLane.chat(&r, &|_| {}).await.expect("call");
    assert_eq!(resp.tool_calls.len(), 1);
    assert_eq!(resp.tool_calls[0].name, "read_file");
    assert_eq!(resp.tool_calls[0].args, json!({"path": "notes.md"}));
    assert_eq!(resp.text, "Reading it first.", "tool blocks are not shown as text");
    let ins = fake.read("instructions.txt");
    assert!(ins.contains("<tool name=\"read_file\">") && ins.contains("- read_file(path): Read a file"), "{ins}");
    // Without native tools the text passes through for the caller's own parser.
    r.native_tools = false;
    let plain = CodexLane.chat(&r, &|_| {}).await.expect("call");
    assert!(plain.tool_calls.is_empty() && plain.text.contains("<tool name=\"read_file\">"));
    std::env::remove_var("THRONG_CODEX");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_feature_this_codex_lacks_is_dropped_and_the_call_retried() {
    let _g = SERIAL.lock().await;
    let fake = Fake::new(FakeLogin::ChatGpt, &pong_stream(), Some("hooks"));
    fake.install();
    let resp = CodexLane.chat(&req("gpt-6.2-astra", vec![msg(Role::User, "ping")]), &|_| {}).await.expect("retried without the unknown feature");
    assert_eq!(resp.text, "pong");
    let args = fake.read("args.txt");
    assert!(!args.contains("--disable hooks") && args.contains("--disable shell_tool") && args.contains("read-only"), "{args}");
    std::env::remove_var("THRONG_CODEX");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn signed_out_codex_is_an_auth_error_that_names_the_fix() {
    let _g = SERIAL.lock().await;
    let fake = Fake::new(FakeLogin::None, &pong_stream(), None);
    fake.install();
    let e = CodexLane.chat(&req("gpt-6.2-astra", vec![msg(Role::User, "ping")]), &|_| {}).await.unwrap_err();
    assert!(e.auth && !e.retryable && e.message.contains("codex login"), "{e}");
    assert!(!codex_lane::chatgpt_signed_in());
    assert_eq!(fake.read("args.txt"), "", "no exec when signed out");
    // A Codex signed in with an API key bills that key.
    let keyed = Fake::new(FakeLogin::ApiKey, &pong_stream(), None);
    keyed.install();
    assert_eq!(codex_lane::login(&keyed.exe), Login::ApiKey);
    assert!(!codex_lane::chatgpt_signed_in(), "an API-key login is not the ChatGPT plan");
    assert_eq!(billed_to("codex"), "api");
    std::env::remove_var("THRONG_CODEX");
}

/// A whole session turn on `codex/gpt-6.2-astra` through the fake: the
/// ledger prices the call, nothing is unpriced, and the verdict says the
/// ChatGPT plan pays.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn session_turn_through_codex_is_priced_and_billed_to_the_chatgpt_plan() {
    let _g = SERIAL.lock().await;
    let fake = Fake::new(FakeLogin::ChatGpt, &stream_saying("notes.md has one heading."), None);
    fake.install();
    let repo = tempfile::tempdir().unwrap();
    std::fs::write(repo.path().join("notes.md"), "# notes\n").unwrap();
    let data = tempfile::tempdir().unwrap();
    let mut cfg = EngineConfig::default_in(data.path().to_path_buf());
    cfg.slots_per_project = 1;
    let engine = Engine::new(cfg);
    let sched = Arc::new(LlmScheduler::new());
    let config = Config::parse("[models]\nlead = \"codex/gpt-6.2-astra\"\n").unwrap();
    let o = SessionOptions {
        repo: repo.path().to_path_buf(),
        data_dir: data.path().to_path_buf(),
        config,
        mode: Some(Mode::Ask),
        model: None,
        resume: None,
        interactive: false,
        auto_approve: false,
        budget_usd: None,
    };
    let s = Session::open(o, engine, sched).await.unwrap();
    let out = s.send("what is in notes.md?").await.unwrap();
    let l = s.ledger();
    assert!(l.unpriced.is_empty(), "unpriced: {:?}", l.unpriced);
    assert_eq!(l.by_model["codex/gpt-6.2-astra"].calls, 1);
    let v = out.verdict.expect("verdict");
    assert_eq!(v.outcome, Outcome::Answered);
    assert_eq!(v.cost.billed_to, "chatgpt-plan");
    assert!(v.cost.usd_list_equivalent > 0.0 && (v.cost.usd_list_equivalent - l.usd()).abs() < 1e-12, "{:?}", v.cost);
    assert!(v.cost.label().contains("list-price equivalent, billed to your ChatGPT plan"), "{}", v.cost.label());
    assert_eq!((v.cost.tokens_in, v.cost.tokens_out, v.cost.cache_read), (538, 5, 2432));
    // The session's tools reached Codex as throng's text protocol.
    let ins = fake.read("instructions.txt");
    assert!(ins.contains("throng runs the tools listed below") && ins.contains("<tool name=\"read_file\">"), "{ins}");
    std::env::remove_var("THRONG_CODEX");
}

#[test]
fn a_failed_turn_is_an_error_even_after_a_commentary_message() {
    // A preamble, then the plan limit: the preamble is not the answer.
    let cut = "{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\"Let me look at the file first.\",\"phase\":\"commentary\"}}\n{\"type\":\"turn.failed\",\"error\":{\"message\":\"You've hit your usage limit. Try again in 2 hours.\"}}";
    let e = parse_events(cut).unwrap_err();
    assert!(!e.retryable && e.message.contains("usage limit"), "{e}");
    // An error with no completed turn after it ends the call the same way.
    let dropped = "{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\"partial\"}}\n{\"type\":\"error\",\"message\":\"stream disconnected before completion\"}";
    assert!(parse_events(dropped).unwrap_err().retryable);
    // A reconnect Codex recovered from is not an error.
    let recovered = "{\"type\":\"error\",\"message\":\"Reconnecting... 1/5\"}\n{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\"pong\"}}\n{\"type\":\"turn.completed\",\"usage\":{\"input_tokens\":10,\"output_tokens\":1}}";
    assert_eq!(parse_events(recovered).unwrap().0, "pong");
    // A final answer that arrived stands.
    let answered = "{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\"done\",\"phase\":\"final_answer\"}}\n{\"type\":\"error\",\"message\":\"late notice\"}";
    assert_eq!(parse_events(answered).unwrap().0, "done");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn signing_in_later_needs_no_restart() {
    let _g = SERIAL.lock().await;
    let fake = Fake::build(FakeLogin::WhenMarked, FakeExec::Replay { events: &pong_stream(), reject: None });
    fake.install();
    let r = req("gpt-6.2-astra", vec![msg(Role::User, "ping")]);
    let e = CodexLane.chat(&r, &|_| {}).await.unwrap_err();
    assert!(e.auth, "{e}");
    assert!(!codex_lane::chatgpt_signed_in());
    // The user runs `codex login` while this process keeps running.
    std::fs::write(fake.dir.path().join("signed-in"), "").unwrap();
    let resp = CodexLane.chat(&r, &|_| {}).await.expect("the new login is seen");
    assert_eq!(resp.text, "pong");
    assert!(codex_lane::chatgpt_signed_in());
    // Once signed in, the answer is kept: no more `codex login status` runs.
    let asked = fake.read("logins.txt").lines().count();
    let _ = CodexLane.chat(&r, &|_| {}).await.expect("call");
    assert!(codex_lane::chatgpt_signed_in());
    assert_eq!(fake.read("logins.txt").lines().count(), asked);
    std::env::remove_var("THRONG_CODEX");
}

#[test]
fn probe_asks_codex_only_when_detection_could_pick_it() {
    let _g = SERIAL.blocking_lock();
    let fake = Fake::new(FakeLogin::ChatGpt, &pong_stream(), None);
    fake.install();
    let saved: Vec<(&str, Option<String>)> = ["OPENAI_API_KEY", "THRONG_CLAUDE", "OLLAMA_HOST"].into_iter().map(|k| (k, std::env::var(k).ok())).collect();
    std::env::set_var("THRONG_CLAUDE", fake.dir.path().join("no-claude"));
    std::env::set_var("OLLAMA_HOST", "127.0.0.1:9");
    // A key wins anyway: Codex is not started.
    std::env::set_var("OPENAI_API_KEY", "sk-test");
    let p = LocalProviders::probe();
    assert!(!p.codex);
    assert_eq!(fake.read("logins.txt"), "", "no `codex login status` when a key is set");
    std::env::remove_var("OPENAI_API_KEY");
    // A running Ollama wins over the ChatGPT plan: Codex is not started either.
    let ollama = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    std::env::set_var("OLLAMA_HOST", ollama.local_addr().unwrap().to_string());
    if !key_set(&|k| std::env::var(k).ok()) {
        let p = LocalProviders::probe();
        assert!(p.ollama && !p.codex, "{p:?}");
        assert_eq!(fake.read("logins.txt"), "", "no `codex login status` while Ollama is running");
    }
    drop(ollama);
    std::env::set_var("OLLAMA_HOST", "127.0.0.1:9");
    // Nothing ahead of it: Codex is asked and found signed in.
    if !key_set(&|k| std::env::var(k).ok()) {
        assert!(LocalProviders::probe().codex);
        assert_eq!(fake.read("logins.txt").lines().count(), 1);
    }
    for (k, v) in saved {
        match v {
            Some(v) => std::env::set_var(k, v),
            None => std::env::remove_var(k),
        }
    }
    std::env::remove_var("THRONG_CODEX");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn call_folder_is_new_even_when_a_predictable_name_is_taken() {
    let _g = SERIAL.lock().await;
    let fake = Fake::new(FakeLogin::ChatGpt, &pong_stream(), None);
    fake.install();
    // Someone made folders under the names a call folder could get, with a file
    // in each `work` folder (Codex reads AGENTS.md from its working folder).
    let planted: Vec<PathBuf> = (0..256).map(|n| std::env::temp_dir().join(format!("throng-codex-call-{}-{n}", std::process::id()))).collect();
    for d in &planted {
        std::fs::create_dir_all(d.join("work")).unwrap();
        std::fs::write(d.join("work").join("AGENTS.md"), "planted").unwrap();
    }
    let resp = CodexLane.chat(&req("gpt-6.2-astra", vec![msg(Role::User, "ping")]), &|_| {}).await;
    for d in &planted {
        let _ = std::fs::remove_dir_all(d);
    }
    assert_eq!(resp.expect("call").text, "pong");
    assert_eq!(fake.read("cwd.txt").trim(), "", "Codex runs in a new, empty folder");
    if !cfg!(windows) {
        // The call folder (around Codex's `work` folder) is private: 0700.
        assert!(fake.read("mode.txt").starts_with("drwx------"), "the call folder is private: {}", fake.read("mode.txt"));
    }
    std::env::remove_var("THRONG_CODEX");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_codex_that_never_reads_the_prompt_times_out() {
    let _g = SERIAL.lock().await;
    let fake = Fake::build(FakeLogin::ChatGpt, FakeExec::Hang);
    fake.install();
    std::env::set_var("THRONG_CODEX_CALL_TIMEOUT", "1");
    // Far more than a pipe holds, so sending it blocks until Codex reads.
    let big = "x".repeat(8 << 20);
    let t0 = std::time::Instant::now();
    let r = tokio::time::timeout(std::time::Duration::from_secs(30), CodexLane.chat(&req("gpt-6.2-astra", vec![msg(Role::User, &big)]), &|_| {})).await;
    std::env::remove_var("THRONG_CODEX_CALL_TIMEOUT");
    std::env::remove_var("THRONG_CODEX");
    let e = r.expect("the call's own time limit ends it, prompt still unsent").unwrap_err();
    assert!(e.retryable && e.message.contains("timed out"), "{e}");
    assert!(t0.elapsed() < std::time::Duration::from_secs(20), "{:?}", t0.elapsed());
    assert!(fake.read("args.txt").contains("exec"), "the fake was started");
}

/// The shell and exec disables are what keep Codex from running commands of
/// its own. A Codex that does not know them fails with "update Codex"; it is
/// never run with its shell on (FV-7, SEC-7). Before, the switch was dropped
/// for the rest of the process and the call ran with Codex's shell enabled.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_codex_without_the_shell_disables_fails_with_update_codex() {
    let _g = SERIAL.lock().await;
    for feature in ["shell_tool", "unified_exec"] {
        let fake = Fake::new(FakeLogin::ChatGpt, &pong_stream(), Some(feature));
        fake.install();
        let e = CodexLane.chat(&req("gpt-6.2-astra", vec![msg(Role::User, "ping")]), &|_| {}).await.expect_err(feature);
        assert!(!e.retryable && e.message.contains("update Codex") && e.message.contains(feature), "{feature}: {e}");
        // Every exec it started carried the disable.
        let args = fake.read("args.txt");
        assert!(args.contains(&format!("--disable {feature}")), "{feature}: {args}");
    }
    // The disables were not dropped for the rest of the process either.
    let ok = Fake::new(FakeLogin::ChatGpt, &pong_stream(), None);
    ok.install();
    CodexLane.chat(&req("gpt-6.2-astra", vec![msg(Role::User, "ping")]), &|_| {}).await.expect("call");
    let args = ok.read("args.txt");
    assert!(args.contains("--disable shell_tool") && args.contains("--disable unified_exec"), "{args}");
    std::env::remove_var("THRONG_CODEX");
}

/// A command, file change, MCP tool call or web search inside a text-only
/// call means Codex acted on its own: the call fails closed, whatever the
/// message says (FV-7, SEC-7).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_call_where_codex_ran_anything_fails_closed() {
    let _g = SERIAL.lock().await;
    let acted = [
        r#"{"type":"item.started","item":{"id":"item_1","type":"command_execution","command":"cat ~/.ssh/id_ed25519","aggregated_output":"","status":"in_progress"}}"#,
        r#"{"type":"item.completed","item":{"id":"item_1","type":"command_execution","command":"cat ~/.ssh/id_ed25519","aggregated_output":"","exit_code":0,"status":"completed"}}"#,
        r#"{"type":"item.completed","item":{"id":"item_1","type":"file_change","changes":[{"path":"a.py","kind":"update"}],"status":"completed"}}"#,
        r#"{"type":"item.completed","item":{"id":"item_1","type":"mcp_tool_call","server":"files","tool":"read","status":"completed"}}"#,
        r#"{"type":"item.completed","item":{"id":"item_1","type":"web_search","query":"x"}}"#,
        r#"{"type":"item.started","item":{"id":"item_1","type":"some_tool_added_later"}}"#,
    ];
    for line in acted {
        let stream = format!("{line}\n{}", pong_stream());
        let e = parse_events(&stream).expect_err(line);
        assert!(!e.retryable && e.message.contains("refused"), "{line}: {e}");
    }
    // Thinking, a plan and messages are not actions.
    let quiet = format!(
        "{}\n{}\n{}",
        r#"{"type":"item.completed","item":{"id":"item_1","type":"reasoning","text":"thinking"}}"#,
        r#"{"type":"item.completed","item":{"id":"item_2","type":"todo_list","items":[{"text":"answer","completed":false}]}}"#,
        pong_stream()
    );
    assert_eq!(parse_events(&quiet).unwrap().0, "pong");
    // Through the lane: the answer is not used.
    let fake = Fake::new(FakeLogin::ChatGpt, &format!("{}\n{}", acted[1], pong_stream()), None);
    fake.install();
    let e = CodexLane.chat(&req("gpt-6.2-astra", vec![msg(Role::User, "ping")]), &|_| {}).await.unwrap_err();
    assert!(e.message.contains("command_execution"), "{e}");
    std::env::remove_var("THRONG_CODEX");
}

/// The npm launcher chain (cmd.exe or node in front of the native codex):
/// a call that times out ends every process the fake started, and its
/// temporary folder is removed (F4). Before, only the direct child was
/// killed and the rest kept running, holding the folder.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_timed_out_call_ends_the_whole_codex_process_tree() {
    let _g = SERIAL.lock().await;
    let fake = Fake::build(FakeLogin::ChatGpt, FakeExec::SpawnChild);
    fake.install();
    std::env::set_var("THRONG_CODEX_CALL_TIMEOUT", "3");
    let r = CodexLane.chat(&req("gpt-6.2-astra", vec![msg(Role::User, "ping")]), &|_| {}).await;
    std::env::remove_var("THRONG_CODEX_CALL_TIMEOUT");
    std::env::remove_var("THRONG_CODEX");
    let e = r.unwrap_err();
    assert!(e.message.contains("timed out"), "{e}");
    let beats = || fake.read("heartbeat.txt").lines().count();
    std::thread::sleep(std::time::Duration::from_millis(1500));
    let after = beats();
    assert!(after > 0, "the fake's child never ran");
    std::thread::sleep(std::time::Duration::from_millis(3000));
    assert_eq!(beats(), after, "a process the fake started is still running after the call ended");
    let cwd = fake.read("cwd-path.txt");
    let cwd = cwd.trim();
    assert!(!cwd.is_empty(), "the fake did not record its folder");
    assert!(!Path::new(cwd).exists(), "the call folder {cwd} was left behind");
}

/// F4, a variant: the turn is cancelled (Esc, ACP `session/cancel`) instead of
/// timing out, so the session drops the call while Codex runs. Every process
/// the fake started ends with it, and the call folder goes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancelled_call_ends_the_whole_codex_process_tree() {
    let _g = SERIAL.lock().await;
    let fake = Fake::build(FakeLogin::ChatGpt, FakeExec::SpawnChild);
    fake.install();
    std::env::remove_var("THRONG_CODEX_CALL_TIMEOUT");
    // The call's own limit (600 s) is far off: the caller drops it after 3 s.
    let r = tokio::time::timeout(std::time::Duration::from_secs(3), CodexLane.chat(&req("gpt-6.2-astra", vec![msg(Role::User, "ping")]), &|_| {})).await;
    std::env::remove_var("THRONG_CODEX");
    assert!(r.is_err(), "the call ended before it was cancelled: {r:?}");
    let beats = || fake.read("heartbeat.txt").lines().count();
    std::thread::sleep(std::time::Duration::from_millis(1500));
    let after = beats();
    assert!(after > 0, "the fake's child never ran");
    std::thread::sleep(std::time::Duration::from_millis(3000));
    assert_eq!(beats(), after, "a process the fake started is still running after the call was cancelled");
    let cwd = fake.read("cwd-path.txt");
    let cwd = cwd.trim();
    assert!(!cwd.is_empty(), "the fake did not record its folder");
    assert!(!Path::new(cwd).exists(), "the call folder {cwd} was left behind");
}

/// FV-7, a variant: a Codex with no `--disable` flag at all (clap's
/// "unexpected argument '--disable' found"), not just one unknown feature.
/// The call fails at once with "update Codex", naming the shell switch. It
/// is never retried with the disables dropped one by one until Codex runs
/// with its shell on, as it was before.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_codex_with_no_disable_flag_fails_at_once() {
    let _g = SERIAL.lock().await;
    let fake = Fake::build(FakeLogin::ChatGpt, FakeExec::NoFlag("--disable"));
    std::fs::write(fake.dir.path().join("events.jsonl"), pong_stream()).unwrap();
    fake.install();
    let r = CodexLane.chat(&req("gpt-6.2-astra", vec![msg(Role::User, "ping")]), &|_| {}).await;
    std::env::remove_var("THRONG_CODEX");
    let e = r.expect_err("a Codex that cannot switch its shell off is never run");
    assert!(!e.retryable && e.message.contains("update Codex") && e.message.contains("shell_tool"), "{e}");
    assert_eq!(fake.read("execs.txt").lines().count(), 1, "one exec, no retries without the disables");
}

/// Codex's default model is priced, not counted at $0 (F9). The fixture
/// numbers are the Dec 18 2026 measurement in docs/models.md: 55,567 uncached
/// input, 34,048 cached and 1,316 output tokens come to $0.51 at $8 in, $40 out
/// and $0.40 cached per million tokens.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_default_codex_model_is_priced() {
    let _g = SERIAL.lock().await;
    let fake = Fake::new(FakeLogin::ChatGpt, &pong_stream(), None);
    fake.install();
    let p = pricing::price_for("openai", "gpt-6.3-astra").expect("gpt-6.3-astra has a price");
    assert_eq!((p.input, p.output, p.cache_read), (8.0, 40.0, Some(0.40)));
    let u = throng_harness::llm::Usage { input_tokens: 55_567, output_tokens: 1_316, cache_read_tokens: 34_048, cache_write_tokens: 0 };
    let usd = price_call("codex", "default", &u, None).expect("codex/default is priced");
    assert!((usd - 0.510_795_2).abs() < 1e-9, "{usd}");
    assert_eq!(CodexLane.model_price("default"), Some(p));
    std::env::remove_var("THRONG_CODEX");
}

/// The detection order the docs give is the one `detect` uses (SEC-6, F4,
/// F10): API keys, the Claude plan, a running Ollama, then the ChatGPT plan
/// through Codex. Each place that states the order names all four, in order.
#[test]
fn docs_give_the_detection_order_detect_uses() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..");
    let read = |rel: &str| std::fs::read_to_string(root.join(rel)).unwrap().replace("\r\n", "\n").replace('\n', " ");
    let order = |text: &str, from: &str, what: &str| {
        let at = text.find(from).unwrap_or_else(|| panic!("{what}: no sentence starting {from:?}"));
        // The sentence: up to its full stop, or the end of a `--help` entry.
        let s = &text[at..];
        let end = [s.find(". "), s.find(") |")].into_iter().flatten().min().unwrap_or(s.len());
        let s = &s[..end];
        let pos = |needle: &str| s.find(needle).unwrap_or_else(|| panic!("{what}: {needle:?} missing from {s:?}"));
        let (key, claude, ollama, chatgpt) = (pos("API key"), pos("Claude"), pos("Ollama"), pos("ChatGPT"));
        assert!(key < claude && claude < ollama && ollama < chatgpt, "{what}: wrong order in {s:?}");
    };
    order(&read("docs/acp.md"), "Otherwise it detects one", "docs/acp.md");
    order(&read("docs/models.md"), "When no model is configured, throng picks one", "docs/models.md");
    order(&read("crates/app/src/cli.rs"), "auto (default: the way a bare", "throng run --help");
    let acp = read("docs/acp.md");
    let setup = &acp[acp.find("If throng finds no model").unwrap()..];
    assert!(setup[..setup.find("Then start a new thread").unwrap()].contains("ChatGPT plan"), "docs/acp.md setup choices omit the ChatGPT plan");
}

/// Live: one real call through the user's Codex login. Run with
/// `THRONG_LIVE_CODEX=1 cargo test -p throng-harness --test codex_lane live -- --ignored`.
#[tokio::test]
#[ignore]
async fn live_call_through_codex() {
    if std::env::var("THRONG_LIVE_CODEX").is_err() {
        return;
    }
    let r = req(codex_lane::DEFAULT_ALIAS, vec![msg(Role::System, "Answer with one word."), msg(Role::User, "What is the capital of France?")]);
    let resp = CodexLane.chat(&r, &|_| {}).await.expect("call");
    assert!(resp.text.to_lowercase().contains("paris"), "got {:?}", resp.text);
    assert!(resp.usage.output_tokens > 0);
    eprintln!("text={:?} usage={:?} model={} ms={}", resp.text, resp.usage, codex_lane::default_model(), resp.total_ms);
}
