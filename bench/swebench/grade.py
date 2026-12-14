"""Grade predictions with the official SWE-bench harness (swebench 5.0.2, local Docker).

python bench/swebench/grade.py --run <name> --arm A|B|gold|B-unverified [instance ...]

A, B          bench/results/<run>/<arm>/<id>/patch.diff (empty patch = no prediction = unresolved)
gold          the dataset's reference patch (checks that the environment can resolve the task at all)
B-unverified  for tasks where throng handed back nothing, the best unverified attempt throng kept
              (throng-result.patch); a diagnostic of what the gate held back, never counted for B
Writes bench/results/<run>/grades/<arm>.json: instance -> resolved, patch applied, tests.
"""
from __future__ import annotations

import argparse
import json
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from common import DATASET, RESULTS, WORK, _git, load_index, make_patch, task_ids, tdir  # noqa: E402

MODEL = {"A": "claude-code-alone", "B": "throng-fanout", "gold": "gold", "B-unverified": "throng-unverified",
         "A2": "claude-code-alone-proof", "B2": "throng-fanout-proof", "B2-unverified": "throng-proof-unverified",
         "C": "throng-solve", "C-unverified": "throng-solve-unverified",
         "AH": "claude-code-alone-haiku", "L": "throng-ladder-proof", "L-unverified": "throng-ladder-unverified",
         "LV": "throng-ladder-independent-verifier", "LV-unverified": "throng-ladder-independent-verifier-unverified"}


def throng_patch_to_git(iid: str, text: str) -> str:
    """throng's result.patch (a/ b/ unified diff without git headers) -> a git diff against the base."""
    if not text.strip():
        return ""
    index = load_index(iid)
    base = tdir(iid) / "base"
    files = [l[6:].strip() for l in text.splitlines() if l.startswith("+++ b/")]
    (WORK / "tmp").mkdir(parents=True, exist_ok=True)
    tmp = Path(tempfile.mkdtemp(dir=WORK / "tmp", prefix="u"))
    try:
        _git(tmp, "init", "-q")
        for rel in files:
            d = tmp / rel
            d.parent.mkdir(parents=True, exist_ok=True)
            if rel in index:
                shutil.copyfile(base / rel, d)
            else:
                d.write_bytes(b"")
        (tmp / "x.patch").write_text(text, encoding="utf-8", newline="\n")
        r = _git(tmp, "apply", "--recount", "--whitespace=nowarn", "x.patch", check=False)
        if r.returncode != 0:
            r = subprocess.run(["patch", "-p1", "-i", "x.patch"], cwd=tmp, capture_output=True)
            if r.returncode != 0:
                return ""
        changed = {rel: (tmp / rel).read_bytes() for rel in files if (tmp / rel).exists()}
        return make_patch(iid, changed, [])
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--run", required=True)
    ap.add_argument("--arm", required=True, choices=list(MODEL))
    ap.add_argument("--workers", type=int, default=2)
    ap.add_argument("instances", nargs="*")
    a = ap.parse_args()
    ids = a.instances or task_ids()
    root = RESULTS / a.run
    gdir = root / "grading"
    gdir.mkdir(parents=True, exist_ok=True)
    preds = []
    for iid in ids:
        if a.arm == "gold":
            from swebench.harness.utils import load_swebench_dataset
            inst = load_swebench_dataset(DATASET, "test", [iid])[0]
            patch = inst["patch"]
        elif a.arm.endswith("-unverified"):
            barm = a.arm.split("-")[0]
            rec_p = root / barm / iid / "record.json"
            if not rec_p.exists():
                continue
            rec = json.loads(rec_p.read_text(encoding="utf-8"))
            if rec.get("claimed_done"):
                continue
            up = root / barm / iid / "throng-result.patch"
            patch = throng_patch_to_git(iid, up.read_text(encoding="utf-8")) if up.exists() else ""
            (root / barm / iid / "unverified.diff").write_text(patch, encoding="utf-8", newline="\n")
        else:
            p = root / a.arm / iid / "patch.diff"
            if not p.exists():
                continue
            patch = p.read_text(encoding="utf-8")
        preds.append({"instance_id": iid, "model_name_or_path": MODEL[a.arm], "model_patch": patch})
    if not preds:
        print("nothing to grade")
        return 0
    pf = gdir / f"preds-{a.arm}.jsonl"
    # Append-merge so per-task grading accumulates one predictions file per arm.
    old = {}
    if pf.exists():
        for line in pf.read_text(encoding="utf-8").splitlines():
            if line.strip():
                o = json.loads(line)
                old[o["instance_id"]] = o
    for p in preds:
        old[p["instance_id"]] = p
    pf.write_text("".join(json.dumps(o) + "\n" for o in old.values()), encoding="utf-8")
    # Docker container names allow [a-zA-Z0-9_.-] only (runs may be nested, e.g. suite/t1).
    run_id = f"{a.run}-{a.arm}".replace("/", "_").replace("\\", "_")
    to_run = [p["instance_id"] for p in preds if p["model_patch"].strip()]
    if to_run:
        cmd = [sys.executable, str(Path(__file__).with_name("harness_win.py")), "-d", DATASET, "-s", "test",
               "-p", str(pf), "-id", run_id, "--max_workers", str(a.workers), "--report_dir", str(gdir),
               "-t", "1800", "-i", *to_run]
        env = dict(os.environ, HF_HUB_OFFLINE="1", PYTHONIOENCODING="utf-8", PYTHONUTF8="1")
        subprocess.run(cmd, cwd=gdir, env=env)
    gp = root / "grades" / f"{a.arm}.json"
    gp.parent.mkdir(parents=True, exist_ok=True)
    grades = json.loads(gp.read_text(encoding="utf-8")) if gp.exists() else {}
    for p in preds:
        iid = p["instance_id"]
        rp = gdir / "logs" / "run_evaluation" / run_id / MODEL[a.arm] / iid / "report.json"
        if not p["model_patch"].strip():
            grades[iid] = {"resolved": False, "empty_patch": True}
        elif rp.exists():
            r = json.loads(rp.read_text(encoding="utf-8")).get(iid, {})
            ts = r.get("tests_status", {})
            grades[iid] = {
                "resolved": bool(r.get("resolved")), "patch_applied": r.get("patch_successfully_applied"),
                "f2p_pass": len(ts.get("FAIL_TO_PASS", {}).get("success", [])), "f2p_fail": len(ts.get("FAIL_TO_PASS", {}).get("failure", [])),
                "p2p_pass": len(ts.get("PASS_TO_PASS", {}).get("success", [])), "p2p_fail": len(ts.get("PASS_TO_PASS", {}).get("failure", [])),
            }
        else:
            grades[iid] = {"resolved": False, "error": "no report (harness error; see grading logs)"}
        print(f"{a.arm} {iid}: {grades[iid]}")
    gp.write_text(json.dumps(grades, indent=1), encoding="utf-8")
    return 0


if __name__ == "__main__":
    sys.exit(main())
