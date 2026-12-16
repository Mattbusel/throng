"""Run the four architectures (and Converger ablations) on the benchmark tasks.

Arms (all Claude Haiku, all through the user's Claude Code login):
  A   standalone Haiku: one model call, no tools; sees the objective, the repo
      and the visible test output; answers with whole-file replacements.
  B   one conventional throng agent:  throng run --agents 1
  C   a conventional throng swarm:    throng run --agents 4
  D   the Converger:                  throng converge (Haiku reasoner, Haiku throng agents)
  D-nocf / D-nomut / D-nofb   Converger ablations (no counterfactuals / no mutation / no feedback)

Matched caps for every agentic arm: 6M tokens, 30 minutes.
Changing-conditions tasks: the overlay (upstream change) lands after 2
experiments for the Converger arms; the other arms get the overlay BEFORE
they start (they see the final world from the beginning: an advantage, so
any Converger win there is conservative). Verification always uses verify.py
with the held-out tests, which no arm ever sees.

Usage: python run_arms.py --name pilot --split dev --arms A,B,C,D --trials 1 --jobs 3
"""

import argparse
import concurrent.futures as cf
import json
import os
import re
import shutil
import subprocess
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent
TASKS = ROOT / "tasks"
RUNS = Path.home() / "throng-build" / "converge-runs"
THRONG = Path.home() / "throng-build" / "target-converger" / "release" / "throng.exe"
ENV = dict(os.environ)
ENV["THRONG_CONFIG"] = str(RUNS / "empty-config.toml")
ENV["THRONG_HOME"] = str(RUNS / "home")
ENV["PYTHONDONTWRITEBYTECODE"] = "1"
ENV.update({"CLAUDE_CODE_DISABLE_CLAUDE_MDS": "1", "CLAUDE_CODE_DISABLE_AUTO_MEMORY": "1", "CLAUDE_CODE_DISABLE_BACKGROUND_TASKS": "1"})
CLAUDE = str(Path(os.environ["APPDATA"]) / "npm" / "node_modules" / "@anthropic-ai" / "claude-code" / "bin" / "claude.exe")
TOKENS_CAP = 6_000_000
MINUTES_CAP = 30
TIMEOUT = 40 * 60


def load_tasks(split, only):
    out = []
    for d in sorted(TASKS.iterdir()):
        if not (d / "task.json").exists():
            continue
        t = json.loads((d / "task.json").read_text(encoding="utf-8"))
        if split != "all" and t["split"] != split:
            continue
        if only and t["id"] not in only:
            continue
        t["dir"] = d
        out.append(t)
    return out


def run(cmd, cwd, timeout=TIMEOUT, stdin=None):
    t0 = time.time()
    try:
        p = subprocess.run(cmd, cwd=cwd, env=ENV, input=stdin, capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=timeout)
        return p.returncode, (p.stdout or "") + (p.stderr or ""), time.time() - t0
    except subprocess.TimeoutExpired as e:
        out = (e.stdout or b"").decode("utf-8", "replace") if isinstance(e.stdout, bytes) else (e.stdout or "")
        return -9, out + "\n[TIMEOUT]", time.time() - t0


def apply_overlay(task, repo):
    ov = task["dir"] / "overlay"
    if task.get("changing_conditions") and ov.exists():
        shutil.copytree(ov, repo, dirs_exist_ok=True)


def throng_spend(out):
    m = re.findall(r"(?m)^tokens\s+(\d+)\s+cost \$([\d.]+)", out)
    return (int(m[-1][0]), float(m[-1][1])) if m else (0, 0.0)


def repo_text(repo, budget=90_000):
    parts = []
    for p in sorted(repo.rglob("*")):
        if p.is_file() and "__pycache__" not in p.parts and ".pytest_cache" not in p.parts and p.suffix in {".py", ".toml", ".ini", ".cfg", ".md", ".json", ".txt"}:
            rel = p.relative_to(repo).as_posix()
            parts.append(f'<file path="{rel}">\n{p.read_text(encoding="utf-8", errors="replace")}\n</file>')
    s = "\n".join(parts)
    return s[:budget]


def arm_a(task, repo):
    code, vis, _ = run([sys.executable, "-m", "pytest", "-q", "tests"], repo, timeout=180)
    prompt = (
        f"OBJECTIVE:\n{task['objective']}\n\nREPOSITORY:\n{repo_text(repo)}\n\nCurrent test output (`python -m pytest -q tests`):\n{vis[-3000:]}\n\n"
        "Change the repository so the objective is fully achieved. Reply with the COMPLETE new contents of every file you change, "
        'each as <file path="relative/path.py">...full contents...</file>. Do not change files under tests/. No other text is needed.'
    )
    empty = RUNS / "empty-cwd"
    empty.mkdir(exist_ok=True)
    cmd = [CLAUDE, "-p", "--output-format", "json", "--model", "haiku", "--tools", "", "--max-turns", "1", "--no-session-persistence", "--strict-mcp-config", "--disable-slash-commands"]
    code, out, secs = run(cmd, empty, timeout=900, stdin=prompt)
    tokens, usd, text = 0, 0.0, ""
    try:
        j = json.loads(out[out.index("{"):])
        text = j.get("result", "")
        u = j.get("usage", {})
        tokens = sum(int(u.get(k, 0) or 0) for k in ("input_tokens", "output_tokens", "cache_read_input_tokens", "cache_creation_input_tokens"))
        usd = float(j.get("total_cost_usd", 0) or 0)
    except Exception:
        text = out
    written = 0
    for m in re.finditer(r'<file path="([^"]+)">\n?(.*?)</file>', text, re.S):
        rel = m.group(1).strip().lstrip("/")
        if rel.startswith("tests/") or ".." in rel:
            continue
        dst = repo / rel
        dst.parent.mkdir(parents=True, exist_ok=True)
        dst.write_text(m.group(2), encoding="utf-8")
        written += 1
    return {"tokens": tokens, "usd": usd, "seconds": secs, "exit": code, "files_written": written, "tail": out[-400:]}


def arm_throng(task, repo, agents):
    cmd = [str(THRONG), "run", "--repo", str(repo), "--goal", task["objective"], "--agents", str(agents), "--provider", "claude-code", "--model", "haiku", "--apply", "--budget-tokens", str(TOKENS_CAP), "--minutes", str(MINUTES_CAP)]
    code, out, secs = run(cmd, repo)
    tokens, usd = throng_spend(out)
    status = re.findall(r"(?m)^status\s+(\S+)", out)
    return {"tokens": tokens, "usd": usd, "seconds": secs, "exit": code, "status": status[-1] if status else None, "tail": out[-600:]}


def arm_d(task, repo, state, flags):
    cmd = [str(THRONG), "converge", "--repo", str(repo), "--objective", task["objective"], "--probe", task["visible_probe"], "--state", str(state), "--max-iterations", "5", "--parallel", "2", "--max-tokens", str(TOKENS_CAP), "--max-minutes", str(MINUTES_CAP), "--python", sys.executable, "--json"] + flags
    ov = task["dir"] / "overlay"
    if task.get("changing_conditions") and ov.exists():
        after = task["changing_conditions"].get("after_experiments", 2)
        marker = state.parent / (state.name + ".overlay-applied")
        hook = f'"{sys.executable}" "{ROOT / "overlay_hook.py"}" "{ov}" {after} "{marker}"'
        cmd += ["--world-hook", hook]
    code, out, secs = run(cmd, repo)
    j = {}
    try:
        j = json.loads(out[out.index("{\n"):out.rindex("}") + 1])
    except Exception:
        pass
    acc = j.get("prediction_accuracy", [0, 0])
    return {"tokens": j.get("tokens", 0), "usd": (j.get("usage") or {}).get("usd", 0.0), "seconds": secs, "exit": code, "stop": j.get("stop"), "iterations": j.get("iterations"), "trajectory": j.get("trajectory"), "prediction_accuracy": acc, "variables_refuted": j.get("variables_refuted"), "drifts": j.get("drifts"), "converger_distance": j.get("distance"), "tail": out[-600:] if not j else ""}


ARMS = {
    "A": lambda t, r, s: arm_a(t, r),
    "B": lambda t, r, s: arm_throng(t, r, 1),
    "C": lambda t, r, s: arm_throng(t, r, 4),
    "D": lambda t, r, s: arm_d(t, r, s, []),
    "D-nocf": lambda t, r, s: arm_d(t, r, s, ["--no-counterfactuals"]),
    "D-nomut": lambda t, r, s: arm_d(t, r, s, ["--no-mutation"]),
    "D-nofb": lambda t, r, s: arm_d(t, r, s, ["--no-feedback"]),
}


def available_mb():
    try:
        out = subprocess.run(["powershell", "-NoProfile", "-Command", "(Get-Counter '\\Memory\\Available MBytes').CounterSamples[0].CookedValue"], capture_output=True, text=True, timeout=30).stdout
        return float(out.strip().splitlines()[-1])
    except Exception:
        return 99999.0


def one(name, task, arm, trial):
    # Memory guard: do not start a run while the PC is short of RAM.
    for _ in range(40):
        if available_mb() >= 700:
            break
        time.sleep(15)
    base = RUNS / name / task["id"] / f"{arm}-t{trial}"
    if base.exists():
        shutil.rmtree(base, ignore_errors=True)
    repo = base / "repo"
    shutil.copytree(task["dir"] / "repo", repo)
    if not arm.startswith("D"):
        apply_overlay(task, repo)
    row = {"task": task["id"], "category": task["category"], "split": task["split"], "arm": arm, "trial": trial, "start": time.time()}
    try:
        row.update(ARMS[arm](task, repo, base / "state"))
    except Exception as e:
        row["error"] = repr(e)
    code, out, _ = run([sys.executable, str(ROOT / "verify.py"), str(task["dir"]), str(repo)], ROOT, timeout=300)
    try:
        v = json.loads(out.strip().splitlines()[-1])
    except Exception:
        v = {"resolved": False, "verify_error": out[-300:]}
    row.update({k: v.get(k) for k in ("resolved", "hidden_passed", "hidden_failed", "visible_passed", "visible_failed", "verify_error") if k in v})
    return row


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--name", required=True)
    ap.add_argument("--split", default="heldout")
    ap.add_argument("--arms", default="A,B,C,D")
    ap.add_argument("--trials", type=int, default=1)
    ap.add_argument("--jobs", type=int, default=3)
    ap.add_argument("--tasks", default="")
    a = ap.parse_args()
    tasks = load_tasks(a.split, set(x for x in a.tasks.split(",") if x))
    arms = a.arms.split(",")
    out = ROOT / "results" / f"{a.name}.jsonl"
    out.parent.mkdir(exist_ok=True)
    done = set()
    if out.exists():
        for l in out.read_text(encoding="utf-8").splitlines():
            r = json.loads(l)
            done.add((r["task"], r["arm"], r["trial"]))
    jobs = [(t, arm, k) for k in range(1, a.trials + 1) for t in tasks for arm in arms if (t["id"], arm, k) not in done]
    print(f"{len(jobs)} runs ({len(done)} already recorded) -> {out}", flush=True)
    with cf.ThreadPoolExecutor(max_workers=a.jobs) as ex:
        futs = {ex.submit(one, a.name, t, arm, k): (t["id"], arm, k) for (t, arm, k) in jobs}
        for f in cf.as_completed(futs):
            r = f.result()
            with out.open("a", encoding="utf-8") as fh:
                fh.write(json.dumps(r) + "\n")
            print(f"{r['task']:26} {r['arm']:8} t{r['trial']} resolved={r.get('resolved')} hidden={r.get('hidden_passed')}/{(r.get('hidden_passed') or 0) + (r.get('hidden_failed') or 0)} tokens={r.get('tokens')} ${r.get('usd', 0):.4f} {r.get('seconds', 0):.0f}s", flush=True)


if __name__ == "__main__":
    main()
