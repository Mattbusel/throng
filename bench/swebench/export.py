"""Package a run's artifacts in the SWE-bench experiments layout, per arm.

python bench/swebench/export.py --run v1
-> bench/results/<run>/submission/<arm>/all_preds.jsonl
   bench/results/<run>/submission/<arm>/logs/<id>/{patch.diff,report.json,test_output.txt}
   bench/results/<run>/submission/<arm>/trajs/<id>/*.jsonl.gz   (Claude Code transcripts)
   bench/results/<run>/submission/<arm>/metadata.yaml
`swebench submit verify` (or the harness with --rewrite_reports) can re-grade from these logs without Docker.
Large raw transcripts under <run>/<arm>/<id> are gzipped in place.
"""
from __future__ import annotations

import argparse
import gzip
import json
import shutil
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from common import RESULTS  # noqa: E402
from grade import MODEL  # noqa: E402

META = {
    "A": "Claude Code (claude -p, model sonnet = claude-sonnet-5-5), one session, tools Read/Write/Edit/Glob/Grep + swebench-test",
    "B": "throng fan-out: 3 Claude Code workers (same model and tools, test command = throng grade), engine-verified first result wins",
    "A2": "as A, test command in proof mode (a test must fail without the change and pass with it)",
    "B2": "as B, engine check in proof mode",
    "C": "throng solve (v0.3.0): 2 reproduction agents, 4 patch agents, selection matrix through the engine; Claude Code workers as in B",
}


def gz(p: Path) -> Path:
    out = p.with_name(p.name + ".gz")
    with open(p, "rb") as f, gzip.open(out, "wb", compresslevel=9) as g:
        shutil.copyfileobj(f, g)
    p.unlink()
    return out


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--run", required=True)
    a = ap.parse_args()
    root = RESULTS / a.run
    for arm in [x for x in META if (root / x).exists()]:
        sub = root / "submission" / arm
        (sub / "logs").mkdir(parents=True, exist_ok=True)
        (sub / "trajs").mkdir(parents=True, exist_ok=True)
        preds = []
        for d in sorted((root / arm).glob("*")):
            if not (d / "record.json").exists():
                continue
            iid = d.name
            patch = (d / "patch.diff").read_text(encoding="utf-8") if (d / "patch.diff").exists() else ""
            preds.append({"instance_id": iid, "model_name_or_path": MODEL[arm], "model_patch": patch})
            src = root / "grading" / "logs" / "run_evaluation" / f"{a.run}-{arm}" / MODEL[arm] / iid
            dst = sub / "logs" / iid
            dst.mkdir(parents=True, exist_ok=True)
            for f in ("patch.diff", "report.json", "test_output.txt"):
                if (src / f).exists():
                    shutil.copyfile(src / f, dst / f)
            for t in list(d.glob("*.jsonl")):
                gz(t)
            tdst = sub / "trajs" / iid
            tdst.mkdir(parents=True, exist_ok=True)
            for t in d.glob("*.jsonl.gz"):
                shutil.copyfile(t, tdst / t.name)
        (sub / "all_preds.jsonl").write_text("".join(json.dumps(p) + "\n" for p in preds), encoding="utf-8")
        (sub / "metadata.yaml").write_text(
            f"name: {MODEL[arm]}\nsystem: \"{META[arm]}\"\ndataset: SWE-bench/SWE-bench_Verified (fixed random subset, seed 20261210, bench/swebench/tasks.txt)\n"
            f"harness: swebench 5.0.2 run_evaluation, local Docker, Epoch optimized images\nattempts: 1 (pass@1; B's three workers are one attempt)\n",
            encoding="utf-8")
        print(f"{arm}: {len(preds)} predictions -> {sub}")
    # Harness logs: keep reports and patches; gzip large test outputs.
    for t in (root / "grading" / "logs").rglob("test_output.txt"):
        if t.stat().st_size > 200_000:
            gz(t)
    return 0


if __name__ == "__main__":
    sys.exit(main())
