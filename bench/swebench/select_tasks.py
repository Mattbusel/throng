"""Pick the fixed random subset of SWE-bench Verified used by the benchmark.

python bench/swebench/select_tasks.py [--n 20] [--seed 20261210]
Writes bench/swebench/tasks.txt (one instance id per line, in run order).
"""
import argparse
import random
from pathlib import Path

from swebench.harness.utils import load_swebench_dataset

ap = argparse.ArgumentParser()
ap.add_argument("--n", type=int, default=20)
ap.add_argument("--seed", type=int, default=20261210)
a = ap.parse_args()

ids = sorted(i["instance_id"] for i in load_swebench_dataset("SWE-bench/SWE-bench_Verified", "test"))
assert len(ids) == 500, len(ids)
pick = random.Random(a.seed).sample(ids, a.n)
out = Path(__file__).with_name("tasks.txt")
out.write_text("\n".join(pick) + "\n", encoding="utf-8")
print(f"{len(pick)} of {len(ids)} (seed {a.seed}) -> {out}")
print("\n".join(pick))
