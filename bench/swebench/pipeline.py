"""Run the whole SWE-bench comparison one task at a time (keeps disk use to one or two task images).

python bench/swebench/pipeline.py --run v1 [--arms A B] [--keep-images] [instance ...]

Per task: pull + tag the image -> prepare (base tree, baseline) -> grade the gold patch (environment
check) -> arm A -> arm B -> grade A, B and B's unverified attempt -> remove the image.
Stops on a Claude usage-limit error, or when C: has less than --min-disk-gb free.
"""
from __future__ import annotations

import argparse
import json
import shutil
import subprocess
import sys
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from common import RESULTS, WORK, task_ids, tdir  # noqa: E402

HERE = Path(__file__).resolve().parent
PY = sys.executable


def log(m: str) -> None:
    print(f"{time.strftime('%H:%M:%S')} {m}", flush=True)


def image_names(iid: str) -> tuple[str, str]:
    src = f"ghcr.io/epoch-research/swe-bench.eval.x86_64.{iid}:latest"
    dst = f"swebench/sweb.eval.x86_64.{iid.replace('__', '_1776_').lower()}:latest"
    return src, dst


def ensure_image(iid: str) -> None:
    src, dst = image_names(iid)
    if subprocess.run(["docker", "image", "inspect", dst], capture_output=True).returncode == 0:
        return
    t0 = time.time()
    subprocess.run(["docker", "pull", "-q", src], check=True, capture_output=True)
    subprocess.run(["docker", "tag", src, dst], check=True)
    log(f"{iid}: pulled in {time.time() - t0:.0f}s")


def remove_image(iid: str) -> None:
    for n in image_names(iid):
        subprocess.run(["docker", "rmi", "-f", n], capture_output=True)


def limit_hit(rec_path: Path) -> bool:
    if not rec_path.exists():
        return False
    rec = json.loads(rec_path.read_text(encoding="utf-8"))
    texts = [rec.get("final_text") or ""]
    for f in rec_path.parent.glob("*.jsonl"):
        try:
            tail = f.read_text(encoding="utf-8", errors="replace")[-4000:]
        except Exception:
            tail = ""
        texts.append(tail)
    blob = " ".join(texts).lower()
    return any(k in blob for k in ("usage limit", "rate_limit_error", "you've hit your limit", "limit reached", "5-hour limit", "weekly limit"))


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--run", required=True)
    ap.add_argument("--arms", nargs="+", default=["A", "B"])
    ap.add_argument("--keep-images", action="store_true")
    ap.add_argument("--min-disk-gb", type=float, default=95)
    ap.add_argument("--max-turns", type=int, default=50)
    ap.add_argument("--minutes", type=float, default=60)
    ap.add_argument("instances", nargs="*")
    a = ap.parse_args()
    ids = a.instances or task_ids()
    for iid in ids:
        free = shutil.disk_usage("C:\\").free / 1e9
        if free < a.min_disk_gb:
            log(f"STOP: C: has {free:.0f} GB free (< {a.min_disk_gb})")
            return 3
        done = all((RESULTS / a.run / arm / iid / "record.json").exists() for arm in a.arms)
        graded = all(iid in json.loads(p.read_text(encoding="utf-8")) for p in [RESULTS / a.run / "grades" / f"{arm}.json" for arm in a.arms] if p.exists()) and all((RESULTS / a.run / "grades" / f"{arm}.json").exists() for arm in a.arms)
        if done and graded:
            log(f"{iid}: done already")
            continue
        ensure_image(iid)
        for attempt in range(3):
            if (tdir(iid) / "baseline.json").exists():
                break
            p = subprocess.Popen([PY, str(HERE / "prepare.py"), iid])
            try:
                if p.wait(timeout=1200) != 0:
                    log(f"{iid}: prepare exited {p.returncode}, attempt {attempt + 1}")
            except subprocess.TimeoutExpired:
                subprocess.run(["taskkill", "/T", "/F", "/PID", str(p.pid)], capture_output=True)
                log(f"{iid}: prepare hung, killed, attempt {attempt + 1}")
        if not (tdir(iid) / "baseline.json").exists():
            log(f"SKIP: {iid} could not be prepared")
            continue
        gold = RESULTS / a.run / "grades" / "gold.json"
        if not gold.exists() or iid not in json.loads(gold.read_text(encoding="utf-8")):
            subprocess.run([PY, str(HERE / "grade.py"), "--run", a.run, "--arm", "gold", iid], capture_output=True)
            g = json.loads(gold.read_text(encoding="utf-8")).get(iid, {})
            log(f"{iid}: gold resolved={g.get('resolved')}")
        for arm in a.arms:
            subprocess.run([PY, str(HERE / "run_task.py"), "--arm", arm, "--run", a.run, "--max-turns", str(a.max_turns),
                            "--minutes", str(a.minutes), iid])
            if limit_hit(RESULTS / a.run / arm / iid / "record.json"):
                log(f"STOP: Claude usage limit reached during {arm} {iid}")
                return 4
        for arm in a.arms + [f"{b}-unverified" for b in ("B", "B2", "C") if b in a.arms]:
            r = subprocess.run([PY, str(HERE / "grade.py"), "--run", a.run, "--arm", arm, iid], capture_output=True, text=True, encoding="utf-8", errors="replace")
            line = [l for l in r.stdout.splitlines() if l.startswith(f"{arm} {iid}:")]
            log(line[0] if line else f"{arm} {iid}: (not graded) {r.stdout[-300:]} {r.stderr[-300:]}")
        if not a.keep_images:
            remove_image(iid)
        # throng keeps a snapshot and slot copies of every worker's repo copy in THRONG_HOME and never
        # deletes them (about 1 GB per Django task); drop them between tasks.
        th = WORK / "th"
        for sub in ["projects", "snapshots"] + [f"instances/{d.name}" for d in (th / "instances").glob("i*") if d.is_dir()]:
            shutil.rmtree(th / sub, ignore_errors=True)
        # Arm working copies (results and patches are already in bench/results); the base stays.
        for arm in a.arms:
            shutil.rmtree(tdir(iid) / arm.lower(), ignore_errors=True)
    log("all tasks done")
    return 0


if __name__ == "__main__":
    sys.exit(main())
