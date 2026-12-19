"""Measure proof strength on the swe-dev development tasks: the examiner one rung above a haiku worker
(claude-code/sonnet), K = 3 tests, the keep rule with and without its "raised inside the code under test"
extension, then every kept test against the reference fix (gold), the untouched base and hand-written wrong fixes.

python -I run_strength.py --swe-dev <bench-060/swe-dev> --out-dir <dir> --exe <proof_bench.exe> --trial N
    [--only <iid> ...] [--reuse-replies] [--max-calls N]

Never the 24 pre-registered benchmark tasks (refused). Reads swe-dev read-only; writes only under --out-dir.
One task at a time; waits for 5000 MB of free RAM before each run. Gold overlays: the files the gold patch
changes, after applying it to a copy of the base (made once per task). Wrong fixes: <script dir>/wrong/<iid>/<name>/.
"""
from __future__ import annotations

import argparse
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

BENCHMARK_24 = set("""sympy__sympy-12096 django__django-14404 django__django-16950 django__django-16667 django__django-13794
django__django-12209 django__django-15987 django__django-14534 django__django-14155 django__django-11603
sphinx-doc__sphinx-8638 django__django-15278 django__django-11951 pylint-dev__pylint-6386 sympy__sympy-21847
django__django-12406 django__django-11749 sphinx-doc__sphinx-9602 sympy__sympy-24443 sympy__sympy-24661
sympy__sympy-20590 django__django-13513 sphinx-doc__sphinx-8035 psf__requests-2931""".split())
NO_WINDOW = 0x08000000 if os.name == "nt" else 0
HERE = Path(__file__).resolve().parent


def free_mb() -> float:
    r = subprocess.run(["powershell", "-NoProfile", "-c", "(Get-Counter '\\Memory\\Available MBytes').CounterSamples.CookedValue"],
                       capture_output=True, text=True, timeout=120, creationflags=NO_WINDOW)
    try:
        return float(r.stdout.strip().splitlines()[-1].replace(",", "."))
    except Exception:
        return -1.0


def ram_ok(what: str) -> bool:
    for i in range(16):
        mb = free_mb()
        if mb >= 5000 or mb < 0:
            return True
        if i == 15:
            print(f"RAM {mb:.0f} MB < 5000 MB after 15 rechecks; skipping {what}", flush=True)
            return False
        print(f"RAM {mb:.0f} MB < 5000 MB before {what}; waiting 60 s", flush=True)
        time.sleep(60)
    return False


def git(cwd: Path, *args: str) -> subprocess.CompletedProcess:
    return subprocess.run(["git", "-c", "core.autocrlf=false", *args], cwd=cwd, capture_output=True, creationflags=NO_WINDOW)


def gold_overlay(base: Path, patch: Path, dest: Path) -> list[str]:
    with tempfile.TemporaryDirectory(dir=dest.parent) as tmp:
        work = Path(tmp) / "w"
        shutil.copytree(base, work, ignore=shutil.ignore_patterns("__pycache__"))
        r = git(work, "apply", "--whitespace=nowarn", str(patch))
        if r.returncode != 0:
            raise RuntimeError(f"gold patch does not apply: {r.stderr.decode()[-400:]}")
        changed = [l for l in git(work, "diff", "--name-only").stdout.decode().splitlines() if l.strip()]
        for rel in changed:
            src = work / rel
            if src.exists():
                (dest / rel).parent.mkdir(parents=True, exist_ok=True)
                shutil.copy2(src, dest / rel)
        return changed


def check_command(repo: str, py: Path) -> str:
    if repo == "django/django":
        return f"{py.as_posix()} tests/runtests.py"
    if repo == "sympy/sympy":
        return f"{py.as_posix()} bin/test"
    return f"{py.as_posix()} -m pytest"


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--swe-dev", required=True)
    ap.add_argument("--out-dir", required=True)
    ap.add_argument("--exe", required=True)
    ap.add_argument("--trial", type=int, default=1)
    ap.add_argument("--examiner", default="claude-code/sonnet")
    ap.add_argument("--k", default="3")
    ap.add_argument("--only", nargs="*")
    ap.add_argument("--reuse-replies", action="store_true")
    ap.add_argument("--max-calls", type=int, default=16)
    a = ap.parse_args()
    dev = Path(a.swe_dev)
    out = Path(a.out_dir)
    out.mkdir(parents=True, exist_ok=True)
    rows = {}
    with open(dev / "dataset" / "verified.jsonl", encoding="utf-8") as f:
        for line in f:
            r = json.loads(line)
            rows[r["instance_id"]] = r
    cands = json.loads((dev / "candidates.json").read_text(encoding="utf-8"))
    tasks = [i for i, c in cands.items() if c.get("status") == "validated" and (not a.only or i in a.only)]
    ledger = out / "calls.json"
    calls = json.loads(ledger.read_text()) if ledger.exists() else []
    for iid in tasks:
        if iid in BENCHMARK_24:
            raise SystemExit(f"{iid} is one of the 24 pre-registered benchmark tasks: refusing")
        r = rows[iid]
        td = out / iid
        gold = out / "_gold" / iid
        tdir = td / f"trial{a.trial}"
        if (tdir / "result.json").exists() and not a.reuse_replies:
            print(f"{iid} trial {a.trial}: done already", flush=True)
            continue
        reuse = a.reuse_replies and (tdir / "reply.txt").exists()
        if not reuse and len(calls) >= a.max_calls:
            print(f"{iid}: the {a.max_calls}-call budget is spent; stopping", flush=True)
            break
        if not ram_ok(iid):
            continue
        tdir.mkdir(parents=True, exist_ok=True)
        base = dev / "tasks" / iid / "base"
        py = dev / "envs" / iid / "agent" / "Scripts" / "python.exe"
        (td / "goal.txt").write_text(r["problem_statement"], encoding="utf-8")
        if not gold.exists():
            gold.mkdir(parents=True)
            gold_overlay(base, dev / "hidden" / iid / "gold.patch", gold)
        empty = out / "_empty"
        empty.mkdir(exist_ok=True)
        home = Path(tempfile.mkdtemp(prefix="th-home-", dir=out))
        cfg = home / "config.toml"
        cfg.write_text("", encoding="utf-8")
        data = Path(tempfile.mkdtemp(prefix="engine-", dir=out))
        cmd = [a.exe, "--repo", str(base), "--goal-file", str(td / "goal.txt"), "--examiner", a.examiner, "--k", a.k,
               "--check", check_command(r["repo"], py), "--data", str(data), "--out", str(tdir / "result.json"),
               "--candidate", f"gold={gold}", "--candidate", f"base={empty}"]
        for w in sorted((HERE / "wrong" / iid).glob("*")) if (HERE / "wrong" / iid).exists() else []:
            cmd += ["--candidate", f"wrong-{w.name}={w}"]
        if reuse:
            cmd += ["--reply-file", str(tdir / "reply.txt")]
        else:
            cmd += ["--save-reply", str(tdir / "reply.txt")]
        env = {k: v for k, v in os.environ.items() if k.upper() not in ("PYTHONPATH", "VIRTUAL_ENV", "ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN")}
        env.update(THRONG_HOME=str(home), THRONG_CONFIG=str(cfg))
        t0 = time.time()
        print(f"{iid} trial {a.trial}: running ({r['repo']})", flush=True)
        p = subprocess.run(cmd, capture_output=True, text=True, encoding="utf-8", errors="replace", env=env, timeout=3600, creationflags=NO_WINDOW)
        (tdir / "stdout.txt").write_text(p.stdout + "\n--- stderr ---\n" + p.stderr, encoding="utf-8")
        if not reuse:
            calls.append({"task": iid, "trial": a.trial, "exit": p.returncode})
            ledger.write_text(json.dumps(calls, indent=1), encoding="utf-8")
        print(f"{iid}: exit {p.returncode} in {time.time() - t0:.0f}s {p.stdout.strip()[-400:]}", flush=True)
        shutil.rmtree(data, ignore_errors=True)
        shutil.rmtree(home, ignore_errors=True)
        if p.returncode != 0:
            print(p.stderr[-1500:], flush=True)
            if "auth" in p.stderr.lower() or "login" in p.stderr.lower():
                print("auth failure: stopping", flush=True)
                return 2
    return 0


if __name__ == "__main__":
    sys.exit(main())
