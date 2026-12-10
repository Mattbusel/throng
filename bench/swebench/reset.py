"""Forget one arm's result for some tasks so the pipeline runs and grades them again.

python bench/swebench/reset.py --run v1 --arm B2 sympy__sympy-12096 [...]
Removes bench/results/<run>/<arm>/<id>, its grade entries (arm and arm-unverified) and its harness logs.
"""
from __future__ import annotations

import argparse
import json
import shutil
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from common import RESULTS  # noqa: E402
from grade import MODEL  # noqa: E402

ap = argparse.ArgumentParser()
ap.add_argument("--run", required=True)
ap.add_argument("--arm", required=True)
ap.add_argument("instances", nargs="+")
a = ap.parse_args()
root = RESULTS / a.run
for iid in a.instances:
    shutil.rmtree(root / a.arm / iid, ignore_errors=True)
    for arm in (a.arm, f"{a.arm}-unverified"):
        if arm not in MODEL:
            continue
        gp = root / "grades" / f"{arm}.json"
        if gp.exists():
            g = json.loads(gp.read_text(encoding="utf-8"))
            g.pop(iid, None)
            gp.write_text(json.dumps(g, indent=1), encoding="utf-8")
        shutil.rmtree(root / "grading" / "logs" / "run_evaluation" / f"{a.run}-{arm}" / MODEL[arm] / iid, ignore_errors=True)
    print(f"reset {a.arm} {iid}")
