"""Assemble results/<problem>-<date>.json from a finished `throng evolve --json` run.

python collect.py --summary summary.json --run-dir .throng/evolve/<run> --problem circle_packing \
    --models a,b --max-samples 100 --seed 1 --wall-secs 12.5 --version 0.3.0 --git-sha abc --out results/x.json
"""
import argparse
import json
import os
import shutil

ap = argparse.ArgumentParser()
ap.add_argument("--summary", required=True)
ap.add_argument("--run-dir", required=True)
ap.add_argument("--problem", required=True)
ap.add_argument("--models", default="")
ap.add_argument("--max-samples", type=int, default=0)
ap.add_argument("--seed", type=int, default=0)
ap.add_argument("--wall-secs", type=float, default=0.0)
ap.add_argument("--version", default="unknown")
ap.add_argument("--git-sha", default="unknown")
ap.add_argument("--out", required=True)
a = ap.parse_args()

with open(a.summary, encoding="utf-8") as f:
    text = f.read()
s = json.loads(text[text.index("{"):])

best_dir = os.path.join(a.run_dir, "best")
best_file = ""
if os.path.isdir(best_dir):
    files = sorted(os.listdir(best_dir))
    if files:
        base = os.path.splitext(os.path.basename(a.out))[0]
        best_file = os.path.join(os.path.dirname(a.out), base + "-best-" + files[0])
        os.makedirs(os.path.dirname(os.path.abspath(a.out)), exist_ok=True)
        shutil.copyfile(os.path.join(best_dir, files[0]), best_file)

ledger = []
lp = os.path.join(a.run_dir, "ledger.jsonl")
if os.path.exists(lp):
    with open(lp, encoding="utf-8") as f:
        ledger = [json.loads(l) for l in f if l.strip()]
best_valid = bool(s.get("best_score") is not None and any(l.get("valid") and l.get("score") == s["best_score"] for l in ledger))

out = {
    "problem": a.problem,
    "run": s.get("run"),
    "best_score": s.get("best_score"),
    "valid": best_valid,
    "samples_to_best": s.get("samples_to_best"),
    "total_samples": s.get("samples"),
    "cost_usd": s.get("cost_usd"),
    "tokens": s.get("tokens"),
    "models": s.get("models"),
    "wall_clock_secs": a.wall_secs,
    "throng_version": a.version,
    "git_sha": a.git_sha,
    "settings": {"models": a.models, "max_samples": a.max_samples, "seed": a.seed},
    "stopped": s.get("stopped"),
    "best_program": best_file,
}
os.makedirs(os.path.dirname(os.path.abspath(a.out)), exist_ok=True)
with open(a.out, "w", encoding="utf-8") as f:
    json.dump(out, f, indent=2)
print(a.out)
