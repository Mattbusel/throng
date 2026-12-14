"""Run the whole SWE-bench comparison one task at a time (keeps disk use to one or two task images).

python bench/swebench/pipeline.py --run v1 [--arms A B] [--keep-images] [instance ...]

Per task: pull + tag the image -> prepare (base tree, baseline) -> grade the gold patch (environment
check) -> arm A -> arm B -> grade A, B and B's unverified attempt -> remove the image.
Stops on a Claude usage-limit error, or when C: has less than --min-disk-gb free.
"""
from __future__ import annotations

import argparse
import json
import os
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
    for attempt in range(4):
        r = subprocess.run(["docker", "pull", "-q", src], capture_output=True, text=True)
        if r.returncode == 0:
            break
        log(f"{iid}: pull failed ({r.stderr.strip()[-200:]}), attempt {attempt + 1}")
        time.sleep(30)
    else:
        raise RuntimeError(f"could not pull {src}")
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


def engine_ok(max_wait_s: int = 7200) -> bool:
    """`throng --selftest` (the installed throng, own data dir) must pass before a throng arm runs.
    Dec 10 2026: another lane's sandbox change broke throng's hidden job desktop for a while and every
    engine job failed with "Access is denied (os error 5)"; those runs are not results."""
    t0 = time.time()
    while True:
        try:
            r = subprocess.run(["throng", "--data-dir", str(WORK / "st" / "selftest"), "--selftest"], capture_output=True,
                               text=True, encoding="utf-8", errors="replace", timeout=600)
            if r.returncode == 0 and "0 failed" in r.stdout:
                return True
            log(f"throng --selftest failed: {r.stdout.strip().splitlines()[-1:] if r.stdout.strip() else r.returncode}")
        except Exception as e:
            log(f"throng --selftest error: {e}")
        if time.time() - t0 > max_wait_s:
            return False
        time.sleep(120)


def engine_broken(out: Path) -> bool:
    for f in list(out.glob("throng.log")) + list(out.glob("*.jsonl")):
        try:
            t = f.read_text(encoding="utf-8", errors="replace")
        except Exception:
            continue
        if "Access is denied (os error 5)" in t:
            return True
    return False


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
            throng_arm = arm in ("B", "B2", "C", "L", "LV")
            for attempt in range(3):
                if throng_arm and not (RESULTS / a.run / arm / iid / "record.json").exists() and not engine_ok(max_wait_s=0):
                    log(f"HELD: {arm} {iid} (throng --selftest fails); run the pipeline again later")
                    break
                subprocess.run([PY, str(HERE / "run_task.py"), "--arm", arm, "--run", a.run, "--max-turns", str(a.max_turns),
                                "--minutes", str(a.minutes), iid])
                if limit_hit(RESULTS / a.run / arm / iid / "record.json"):
                    log(f"STOP: Claude usage limit reached during {arm} {iid}")
                    return 4
                if throng_arm and engine_broken(RESULTS / a.run / arm / iid):
                    log(f"{arm} {iid}: engine job failed with Access is denied; result discarded, retrying")
                    shutil.rmtree(RESULTS / a.run / arm / iid, ignore_errors=True)
                    continue
                break
        for arm in a.arms + [f"{b}-unverified" for b in ("B", "B2", "C", "L", "LV") if b in a.arms]:
            gp = RESULTS / a.run / "grades" / f"{arm}.json"
            if gp.exists() and iid in json.loads(gp.read_text(encoding="utf-8")):
                log(f"{arm} {iid}: graded already")
                continue
            r = subprocess.run([PY, str(HERE / "grade.py"), "--run", a.run, "--arm", arm, iid], capture_output=True, text=True, encoding="utf-8", errors="replace")
            line = [l for l in r.stdout.splitlines() if l.startswith(f"{arm} {iid}:")]
            log(line[0] if line else f"{arm} {iid}: (not graded) {r.stdout[-300:]} {r.stderr[-300:]}")
        if not a.keep_images:
            remove_image(iid)
            # Docker Desktop's VM disk only gives freed blocks back to Windows after a trim.
            subprocess.run(["docker", "run", "--rm", "--privileged", "--pid=host", "alpine:3", "nsenter", "-t", "1", "-m", "--", "fstrim", "-a"],
                           capture_output=True, env=dict(os.environ, MSYS_NO_PATHCONV="1"))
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
