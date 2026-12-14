"""Run one arm on one task and record what happened.

python bench/swebench/run_task.py --arm A|B --run <name> <instance> [--model sonnet] [--max-turns 50]
                                  [--minutes 60] [--agents 3]

Arm A: Claude Code alone. `claude -p` in a fresh copy of the repo, tools Read/Write/Edit/Glob/Grep and
       one shell command, `swebench-test`.
Arms A2 and B2: the same, with the test command in proof mode (devtest.py --proof): PASS also needs a
       test that fails without the change and passes with it.
Arm C: throng solve (v0.3.0): `throng run --pattern solve` (2 reproduction agents, then 4 patch
       agents, then a selection matrix run through the engine), same check and Claude Code flags as B.
Arm AH: arm A on Claude Code haiku (--model haiku).
Arm L: throng verified cost ladder. `throng run --pattern fanout --agents 2 --escalation adaptive
       --ladder claude-code/haiku --ladder claude-code/sonnet`, check in proof mode (as B2): wave 1 is one
       haiku worker; only when the engine rejects its result does wave 2 run one sonnet worker with the
       failure. Only a verified change is handed back.
Arm LV: arm L plus throng's independent verifier (`--verifier claude-code/sonnet`): a second model writes
       acceptance tests from the issue text alone, alongside wave 1 and blind to every fix. They are kept only if
       they fail on the untouched repo. A worker change that passes its own proof-mode check must also pass them;
       if it does not, it is rejected and the failure goes to the next rung.
Arm B: throng fan-out. `throng run --provider claude-code --pattern fanout --agents 3 --apply`: three
       `claude -p` workers in private copies, same tools except the shell command is `throng grade`,
       which runs the same swebench-test script through throng's engine (throng.toml check). The first
       worker whose final state the engine verifies wins; the others are stopped. Only a verified
       change is handed back.
Both arms: same model, same task text, same turn cap (--max-turns; THRONG_CLAUDE_MAX_TURNS for B),
same wall cap, same Claude Code flags (hooks and plugins off, no MCP, no web, no subagents,
CLAUDE.md and auto-memory off).

Output: bench/results/<run>/<arm>/<instance>/record.json, patch.diff, transcripts.
"""
from __future__ import annotations

import argparse
import json
import os
import re
import shutil
import subprocess
import sys
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import usage  # noqa: E402
from common import LANE, RESULTS, WORK, copy_base, free_ram_gb, load_task, patch_from_dir, tdir  # noqa: E402

VENV_PY = Path(os.environ.get("SWEB_PYTHON", r"C:\Users\Matthew\throng-build\bench-g\venv\Scripts\python.exe"))
THRONG = Path(os.environ.get("SWEB_THRONG", r"C:\Users\Matthew\sbw\bin\throng.exe"))
DEVTEST = LANE / "bench" / "swebench" / "devtest.py"
BIN = LANE / "bench" / "bin"
# Both arms: only project settings (none in these repos), so a user-level allow rule such as Bash(*)
# cannot widen the tools; built-in tools limited to the file tools and Bash.
ISOLATE = ["--setting-sources", "project", "--tools", "Read,Write,Edit,Glob,Grep,Bash"]

TASK_TEXT = """Fix the issue below in the repository in the current directory.

<issue>
{ps}
</issue>

Change the repository's code so the issue is resolved. You may add or change tests. Do not use the internet.
When you are finished, reply with a short summary of what you changed, and end your reply with one last line that is exactly DONE if you believe the issue is fixed, or NOT DONE if it is not."""

A_TOOLS = """

To build and test, run `swebench-test` (it takes no arguments, and it is the only shell command you can run). It runs the repository's existing tests for the area of the issue, plus every test file you add or change, inside the project's real environment, and ends with RESULT: PASS or RESULT: FAIL. Tests that already failed before your change are ignored."""


def claude_exe() -> str:
    p = Path(os.environ["APPDATA"]) / "npm" / "node_modules" / "@anthropic-ai" / "claude-code" / "bin" / "claude.exe"
    return os.environ.get("THRONG_CLAUDE", str(p))


def worker_settings() -> str:
    """Same settings throng gives its Claude Code workers: hooks off, every installed plugin off."""
    plugins = {}
    for f in ("settings.json", "settings.local.json"):
        try:
            s = json.loads((Path(os.environ["USERPROFILE"]) / ".claude" / f).read_text(encoding="utf-8"))
            for k in (s.get("enabledPlugins") or {}):
                plugins[k] = False
        except Exception:
            pass
    return json.dumps({"disableAllHooks": True, "enabledPlugins": plugins})


def base_env(arm: str, iid: str, max_turns: int) -> dict:
    env = dict(os.environ)
    env.update({
        "SWEB_TASK": iid,
        "SWEB_ARM": arm,
        "SWEB_WORK": str(WORK),
        "SWEB_PYTHON": str(VENV_PY),
        "HF_HUB_OFFLINE": "1",
        "PYTHONIOENCODING": "utf-8",
        # Plain Claude Code in both arms: no personal CLAUDE.md or auto-memory.
        "CLAUDE_CODE_DISABLE_CLAUDE_MDS": "1",
        "CLAUDE_CODE_DISABLE_AUTO_MEMORY": "1",
        "THRONG_CLAUDE_MAX_TURNS": str(max_turns),
        "THRONG_CLAUDE_ARGS": " ".join(ISOLATE),
        "THRONG_CLAUDE": claude_exe(),
    })
    return env


def kill_tree(pid: int) -> None:
    subprocess.run(["taskkill", "/T", "/F", "/PID", str(pid)], capture_output=True)


def wait_for_ram(min_gb: float, log) -> None:
    t0 = time.time()
    while True:
        f = free_ram_gb()
        if f < 0 or f >= min_gb or time.time() - t0 > 1800:
            if time.time() - t0 > 5:
                log(f"waited {time.time() - t0:.0f}s for RAM (free {f:.1f} GB)")
            return
        time.sleep(30)


def devtest_runs(iid: str, arm: str, since: float) -> dict:
    n, secs, cached = 0, 0.0, 0
    p = tdir(iid) / "devtest_runs.jsonl"
    if p.exists():
        for line in p.read_text(encoding="utf-8").splitlines():
            try:
                e = json.loads(line)
            except Exception:
                continue
            if e.get("arm") == arm and e.get("t", 0) >= since:
                n += 1
                secs += e.get("seconds") or 0
    return {"count": n, "seconds": round(secs, 1)}


def run_a(iid: str, out: Path, a) -> dict:
    task = load_task(iid)
    arm = a.arm
    work = tdir(iid) / arm.lower()
    copy_base(iid, work)
    prompt = TASK_TEXT.format(ps=task["problem_statement"].strip()) + A_TOOLS
    env = base_env(arm, iid, a.max_turns)
    if arm == "A2":
        env["SWEB_PROOF"] = "1"
    env["PATH"] = str(BIN) + os.pathsep + env["PATH"]
    env["SWEB_ROOT"] = str(work)
    cmd = [claude_exe(), "-p", "--output-format", "stream-json", "--verbose", "--model", a.model,
           "--permission-mode", "acceptEdits",
           "--allowedTools", "Read", "Write", "Edit", "Glob", "Grep", "Bash(swebench-test:*)",
           "--disallowedTools", "WebSearch", "WebFetch", "Task",
           "--no-session-persistence", "--strict-mcp-config", "--disable-slash-commands",
           "--settings", worker_settings(), prompt, "--max-turns", str(a.max_turns), *ISOLATE]
    tr = out / "claude.jsonl"
    t0 = time.time()
    timed_out = False
    with open(tr, "wb") as f, open(out / "stderr.txt", "wb") as ferr:
        p = subprocess.Popen(cmd, cwd=work, env=env, stdin=subprocess.DEVNULL, stdout=f, stderr=ferr,
                             creationflags=0x08000000)
        try:
            p.wait(timeout=a.minutes * 60)
        except subprocess.TimeoutExpired:
            timed_out = True
            kill_tree(p.pid)
            p.wait()
    wall = time.time() - t0
    s = usage.parse(tr)
    patch, files = patch_from_dir(work, iid)
    (out / "patch.diff").write_text(patch, encoding="utf-8", newline="\n")
    c = usage.claim(s.get("final_text", ""))
    rec = {
        "arm": arm, "instance_id": iid, "wall_s": round(wall, 1), "timed_out": timed_out, "exit_code": p.returncode,
        "claim_line": c, "claimed_done": bool(c) if c is not None else bool(patch and s.get("result_subtype") == "success"),
        "claim_source": "DONE line" if c is not None else "fallback: success + non-empty patch",
        "patch_files": files, "patch_bytes": len(patch), "turns": s.get("num_turns"), "tool_calls": s.get("tool_calls"),
        "tokens": s.get("tokens"), "tokens_total": s.get("tokens_total"), "cost_equiv_usd": s.get("cost_equiv_usd"),
        "tokens_exact": s.get("tokens_exact"),
        "claude_reported_cost_usd": s.get("claude_reported_cost_usd"), "model": s.get("model"),
        "result_subtype": s.get("result_subtype"), "is_error": s.get("is_error"), "tool_names": s.get("tool_names"),
        "test_runs": devtest_runs(iid, arm, t0), "final_text": (s.get("final_text") or "")[-3000:],
    }
    return rec


def throng_toml(iid: str, proof: bool = False) -> str:
    run = f"{VENV_PY} {DEVTEST} --task {iid}" + (" --proof" if proof else "")
    if " " in str(VENV_PY) + str(DEVTEST):
        raise SystemExit("paths with spaces are not supported in the throng.toml check")
    return f'# Benchmark check: the task\'s tests in its Docker image (bench/swebench/devtest.py).\n[check.test]\nrun = "{run.replace(chr(92), chr(92) * 2)}"\n'


def run_b(iid: str, out: Path, a) -> dict:
    task = load_task(iid)
    arm = a.arm
    work = tdir(iid) / arm.lower()
    copy_base(iid, work)
    (work / "throng.toml").write_text(throng_toml(iid, proof=arm in ("B2", "L", "LV")), encoding="utf-8")
    prompt = TASK_TEXT.format(ps=task["problem_statement"].strip())
    env = base_env(arm, iid, a.max_turns)
    env["THRONG_HOME"] = str(WORK / "th")
    env["THRONG_TOOLS_HOME"] = str(WORK / "tools")
    # The check talks to Docker, which a low-integrity (sandboxed) job cannot reach on Windows.
    env["THRONG_SANDBOX"] = "off"
    env["PATH"] = str(THRONG.parent) + os.pathsep + env["PATH"]
    cmd = [str(THRONG), "run", "--repo", str(work), "--goal", prompt, "--provider", "claude-code", "--model", a.model,
           *(["--pattern", "solve"] if arm == "C" else
             ["--pattern", "fanout", "--agents", "2", "--escalation", "adaptive", "--ladder", "claude-code/haiku", "--ladder", "claude-code/sonnet",
              "--verifier", "claude-code/sonnet" if arm == "LV" else "off"] if arm in ("L", "LV") else
             ["--pattern", "fanout", "--agents", str(a.agents)]),
           "--apply", "--minutes", str(a.minutes)]
    t0 = time.time()
    timed_out = False
    with open(out / "throng.log", "wb") as f:
        p = subprocess.Popen(cmd, cwd=work, env=env, stdin=subprocess.DEVNULL, stdout=f, stderr=subprocess.STDOUT,
                             creationflags=0x08000000)
        try:
            p.wait(timeout=a.minutes * 60 + 900)
        except subprocess.TimeoutExpired:
            timed_out = True
            kill_tree(p.pid)
            p.wait()
    wall = time.time() - t0
    log = (out / "throng.log").read_text(encoding="utf-8", errors="replace")
    field = lambda k: (re.search(rf"^{k}\s+(.*)$", log, re.M) or [None, None])[1]
    status = (field("status") or "").strip()
    run_dir = (field("run log") or "").strip()
    workers = []
    tok = {}
    cost_eq = 0.0
    reported = 0.0
    if run_dir and Path(run_dir).exists():
        for tr in sorted((Path(run_dir) / "work").glob("*.claude.jsonl")):
            shutil.copyfile(tr, out / tr.name)
            s = usage.parse(tr)
            agent = tr.name.split(".")[0]
            m = re.search(rf"\s{re.escape(agent)}\s+(VERIFIED|FAILED|stopped|done) after (\d+) steps", log)
            workers.append({"agent": agent, "state": m.group(1) if m else None, "claim_line": usage.claim(s.get("final_text", "")),
                            "turns": s.get("num_turns"), "tool_calls": s.get("tool_calls"), "tokens_total": s.get("tokens_total"),
                            "tokens_exact": s.get("tokens_exact"), "assistant_messages": s.get("assistant_messages"),
                            "cost_equiv_usd": s.get("cost_equiv_usd"), "has_result": s.get("has_result"),
                            "result_subtype": s.get("result_subtype"), "tool_names": s.get("tool_names")})
            for k, v in (s.get("tokens") or {}).items():
                tok[k] = tok.get(k, 0) + v
            cost_eq += s.get("cost_equiv_usd") or 0
            reported += s.get("claude_reported_cost_usd") or 0
        for extra in ("result.patch", "events.jsonl", "result.json"):
            if (Path(run_dir) / extra).exists():
                shutil.copyfile(Path(run_dir) / extra, out / ("throng-" + extra))
    verified = status == "verified"
    acceptance = None
    if (out / "throng-result.json").exists():
        try:
            acceptance = json.loads((out / "throng-result.json").read_text(encoding="utf-8")).get("acceptance")
        except Exception:
            acceptance = None
    if verified:
        patch, files = patch_from_dir(work, iid)
    else:
        patch, files = "", []
    (out / "patch.diff").write_text(patch, encoding="utf-8", newline="\n")
    rec = {
        "arm": arm, "instance_id": iid, "wall_s": round(wall, 1), "timed_out": timed_out, "exit_code": p.returncode,
        "throng_status": status, "winner": (field("winner") or "").strip() or None,
        "claimed_done": verified, "claim_source": "throng engine verdict (status verified)",
        "patch_files": files, "patch_bytes": len(patch), "workers": workers,
        "tokens": tok, "tokens_total": sum(tok.get(k, 0) for k in usage.FIELDS), "cost_equiv_usd": round(cost_eq, 4),
        "claude_reported_cost_usd": round(reported, 4), "model": a.model,
        "test_runs": devtest_runs(iid, arm, t0), "run_dir": run_dir, "acceptance": acceptance,
    }
    return rec


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--arm", required=True, choices=["A", "AH", "B", "A2", "B2", "C", "L", "LV"])
    ap.add_argument("--run", required=True)
    ap.add_argument("--model", default="sonnet")
    ap.add_argument("--max-turns", type=int, default=50)
    ap.add_argument("--minutes", type=float, default=60)
    ap.add_argument("--agents", type=int, default=3)
    ap.add_argument("--min-ram-gb", type=float, default=4.0)
    ap.add_argument("instance")
    a = ap.parse_args()
    out = RESULTS / a.run / a.arm / a.instance
    if (out / "record.json").exists():
        print(f"{a.arm} {a.instance}: already done")
        return 0
    out.mkdir(parents=True, exist_ok=True)
    log = lambda m: print(f"{time.strftime('%H:%M:%S')} {a.arm} {a.instance}: {m}", flush=True)
    wait_for_ram(a.min_ram_gb, log)
    log("start")
    started = time.time()
    if a.arm == "AH":
        a.model = "haiku"
    rec = run_a(a.instance, out, a) if a.arm in ("A", "A2", "AH") else run_b(a.instance, out, a)
    rec["started_at"] = started
    rec.update(settings={"model": a.model, "max_turns": a.max_turns, "minutes": a.minutes, "agents": a.agents if a.arm in ("B", "B2") else (6 if a.arm == "C" else 2 if a.arm in ("L", "LV") else 1),
                         "proof_gate": a.arm in ("A2", "B2", "L", "LV"), "ladder": ["claude-code/haiku", "claude-code/sonnet"] if a.arm in ("L", "LV") else None,
                         "verifier": "claude-code/sonnet" if a.arm == "LV" else None})
    (out / "record.json").write_text(json.dumps(rec, indent=1), encoding="utf-8")
    log(f"done in {rec['wall_s']:.0f}s, claimed_done={rec['claimed_done']}, files={len(rec['patch_files'])}, tokens={rec['tokens_total']}, cost_eq=${rec['cost_equiv_usd']}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
