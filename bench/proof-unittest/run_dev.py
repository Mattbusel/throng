"""Measure the proof gate's unittest-style templates on SWE-bench Verified development tasks.

python -I bench/proof-unittest/run_dev.py --swe-dev <dev-tasks folder> --out-dir <dir> --exe <proof_bench.exe>
    [--only <iid> ...] [--reuse-replies]

Tasks: the validated rows of <dev-tasks folder>/candidates.json (never the 24 pre-registered benchmark tasks: the
driver refuses them). For each task, one examiner call (claude-code/haiku, k = 2) on the base tree, the keep
rule on the base, then the kept tests against two candidates: the gold patch (a kept test failing there is a
false reject) and the untouched base (every kept test should fail there). Reads that folder read-only; writes
only under --out-dir. One task at a time; checks available RAM before each run.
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
    """The files the gold patch changes, as they read after it applies to a copy of the base."""
    with tempfile.TemporaryDirectory(dir=dest.parent) as tmp:
        work = Path(tmp) / "w"
        shutil.copytree(base, work, ignore=shutil.ignore_patterns("__pycache__"))
        r = git(work, "apply", "--whitespace=nowarn", str(patch))
        if r.returncode != 0:
            raise RuntimeError(f"gold patch does not apply: {r.stderr.decode()[-400:]}")
        changed = [l for l in git(work, "diff", "--name-only").stdout.decode().splitlines() if l.strip()]
        changed += [l for l in git(work, "ls-files", "--others", "--exclude-standard").stdout.decode().splitlines() if l.strip()]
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
    ap.add_argument("--only", nargs="*")
    ap.add_argument("--reuse-replies", action="store_true", help="reuse saved examiner replies (no model call)")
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
    for iid in tasks:
        if iid in BENCHMARK_24:
            raise SystemExit(f"{iid} is one of the 24 pre-registered benchmark tasks: refusing")
        r = rows[iid]
        td = out / iid
        if (td / "result.json").exists() and not a.reuse_replies:
            print(f"{iid}: done already", flush=True)
            continue
        if not ram_ok(iid):
            continue
        td.mkdir(parents=True, exist_ok=True)
        base = dev / "tasks" / iid / "base"
        py = dev / "envs" / iid / "agent" / "Scripts" / "python.exe"
        (td / "goal.txt").write_text(r["problem_statement"], encoding="utf-8")
        gold = td / "gold"
        empty = td / "base-overlay"
        if not gold.exists():
            gold.mkdir()
            changed = gold_overlay(base, dev / "hidden" / iid / "gold.patch", gold)
            (td / "gold-files.json").write_text(json.dumps(changed), encoding="utf-8")
        empty.mkdir(exist_ok=True)
        home = Path(tempfile.mkdtemp(prefix="th-home-", dir=out))
        cfg = home / "config.toml"
        cfg.write_text("", encoding="utf-8")
        data = Path(tempfile.mkdtemp(prefix="engine-", dir=out))
        cmd = [a.exe, "--repo", str(base), "--goal-file", str(td / "goal.txt"), "--examiner", "claude-code/haiku", "--k", "2",
               "--check", check_command(r["repo"], py), "--data", str(data), "--out", str(td / "result.json"),
               "--candidate", f"gold={gold}", "--candidate", f"base={empty}"]
        if a.reuse_replies and (td / "reply.txt").exists():
            cmd += ["--reply-file", str(td / "reply.txt")]
            # Keep the examiner call's record: a replay's result.json has none.
            if (td / "result.json").exists() and not (td / "call.json").exists():
                prior = json.loads((td / "result.json").read_text(encoding="utf-8"))
                (td / "call.json").write_text(json.dumps(prior.get("call")), encoding="utf-8")
        else:
            cmd += ["--save-reply", str(td / "reply.txt")]
        env = {k: v for k, v in os.environ.items() if k.upper() not in ("PYTHONPATH", "VIRTUAL_ENV", "ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN")}
        env.update(THRONG_HOME=str(home), THRONG_CONFIG=str(cfg))
        t0 = time.time()
        print(f"{iid}: running ({r['repo']})", flush=True)
        p = subprocess.run(cmd, capture_output=True, text=True, encoding="utf-8", errors="replace", env=env, timeout=3600, creationflags=NO_WINDOW)
        (td / "stdout.txt").write_text(p.stdout + "\n--- stderr ---\n" + p.stderr, encoding="utf-8")
        print(f"{iid}: exit {p.returncode} in {time.time() - t0:.0f}s {p.stdout.strip()[-300:]}", flush=True)
        shutil.rmtree(data, ignore_errors=True)
        shutil.rmtree(home, ignore_errors=True)
        if p.returncode != 0:
            print(p.stderr[-1500:], flush=True)
    return 0


if __name__ == "__main__":
    sys.exit(main())
