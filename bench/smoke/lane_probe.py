# Root-cause probe for the claude-code lane (0.6.0): one `claude -p` call with
# the lane's flags and the session lead's system prompt (LEAD_RULES + mode rules
# + a repository line), with or without the text-protocol tool list (1/0).
# Usage: lane_probe.py <crates/harness/src/session/context.rs> <out.json> <0|1> <model>
# Set PROBE_CLAUDE to the claude.exe path on Windows: through the npm .cmd shim
# (cmd.exe) a multi-line --system-prompt does not arrive intact.
import json, os, re, subprocess, sys, tempfile, time
src = open(sys.argv[1], encoding="utf-8").read()
def rust_str(name):
    m = re.search(r'pub const %s: &str = "(.*?)";\n' % name, src, re.S)
    return m.group(1).replace('\\"', '"').replace('\\\\', '\\')
lead = rust_str("LEAD_RULES")
proto = rust_str("TEXT_PROTOCOL")
if os.environ.get("PROBE_PROTO_FILE"):
    proto = open(os.environ["PROBE_PROTO_FILE"], encoding="utf-8").read()
mode = "Mode: verified. Each change set is applied to the user's files automatically once the engine check passes on it. Make sure the check passes."
tools = [
 ("read_file", "path, start, end", "Read a file with line numbers."),
 ("edit_file", "path, old, new", "Replace text that occurs exactly once in a file."),
 ("write_file", "path, content", "Create or overwrite a file."),
 ("search", "pattern, path", "Search file contents with a regex."),
 ("list_files", "path", "List files under a folder."),
 ("check", "profile", "Run the project's build and tests through the verification engine."),
 ("run", "command", "Run a shell command in a sandboxed copy of the workspace."),
]
system = lead + "\n\n" + mode + "\n"
if sys.argv[3] == "1":
    system += "\n" + proto + "".join("- %s(%s): %s\n" % t for t in tools)
system += "\nRepository: repo (3 files; python 2). Check profiles: test (default test). Commands run with cmd.exe on Windows.\n"
d = tempfile.mkdtemp(prefix="lane-probe-")
cmd = ["claude", "-p", "--output-format", "json", "--model", sys.argv[4], "--tools", "", "--max-turns", "1",
       "--no-session-persistence", "--strict-mcp-config", "--disable-slash-commands",
       "--settings", json.dumps({"disableAllHooks": True, "enabledPlugins": {}}), "--system-prompt", system] + (["--debug-file", os.environ["PROBE_DEBUG"]] if os.environ.get("PROBE_DEBUG") else [])
env = dict(os.environ, CLAUDE_CODE_DISABLE_CLAUDE_MDS="1", CLAUDE_CODE_DISABLE_AUTO_MEMORY="1", CLAUDE_CODE_DISABLE_BACKGROUND_TASKS="1")
t0 = time.time()
exe = os.environ.get("PROBE_CLAUDE", "claude")
p = subprocess.run([exe] + cmd[1:], input="make the failing test pass", capture_output=True, text=True, encoding="utf-8", cwd=d, env=env, timeout=300)
out = {"with_protocol": sys.argv[3] == "1", "model": sys.argv[4], "exit": p.returncode, "wall_s": round(time.time() - t0, 1), "system_chars": len(system)}
try:
    r = json.loads([l for l in p.stdout.splitlines() if l.strip().startswith("{")][-1])
    out.update({"result": r.get("result"), "usage": r.get("usage"), "total_cost_usd": r.get("total_cost_usd"), "model_used": list((r.get("modelUsage") or {}).keys())})
except Exception as e:
    out.update({"parse_error": str(e), "stdout": p.stdout[-2000:], "stderr": p.stderr[-2000:]})
json.dump(out, open(sys.argv[2], "w", encoding="utf-8"), indent=1)
print(json.dumps({k: out.get(k) for k in ("with_protocol", "exit", "wall_s", "result")}, indent=1)[:3000])
