#!/usr/bin/env python
"""Driver of the GPU kernel benchmark (called by run.sh / run.ps1).

For each task of tasks.txt (one split): (a) single-turn: one model call, evaluated once; (b) `throng evolve`
with the same model(s) and a sample cap. Both final candidates are scored by the same evaluator with the same
settings (--trials 100) so the arms are compared on equal timing terms. Writes
bench/evolve/results/kernels-<date>.json and kernels-<date>.md.

Conventions (also written into the results):
  geomean_speedup : geometric mean over ALL tasks of the speedup, an incorrect or missing kernel counts 1.0
                    (the PyTorch reference is what you would fall back to)
  geomean_correct : the same over the correct tasks only
  fast_1          : share of ALL tasks that are correct and faster than the reference (speedup > 1.0); incorrect = 0
"""
import argparse
import datetime
import json
import math
import os
import shutil
import subprocess
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
VENDOR = os.path.join(HERE, "vendor", "kernelbench")
RESULTS = os.path.join(os.path.dirname(HERE), "results")
PY = os.environ.get("THRONG_KERNEL_PY", "python")
THRONG = os.environ.get("THRONG", "throng")


def read_tasks(split):
    out = []
    for line in open(os.path.join(HERE, "tasks.txt"), encoding="utf8"):
        line = line.strip()
        if not line or line.startswith("#"):
            continue
        rel, sp = line.split()
        if split in ("all", sp):
            out.append((rel, sp))
    return out


def evaluate(work, trials, level):
    """Run evaluator.py on work/task.py + work/cand.py -> result dict."""
    r = subprocess.run(PY.split() + [os.path.join(HERE, "evaluator.py"), "--task", "task.py", "--candidate", "cand.py", "--level", str(level), "--trials", str(trials)],
                       cwd=work, capture_output=True, text=True, timeout=3600)
    try:
        return json.loads(r.stdout.strip().splitlines()[-1])
    except Exception:  # noqa
        return {"score": 0.0, "valid": False, "metrics": {}, "feedback": ("evaluator crashed: " + (r.stderr or r.stdout)[-300:])}


def arm_row(res, samples, cost):
    ok = bool(res.get("valid")) and res.get("score", 0) > 0
    return {"correct": ok, "speedup": res["metrics"].get("speedup") if ok else None, "samples": samples, "cost_usd": cost, "feedback": res.get("feedback", "")[:300]}


def run_single(model, rel, work, trials, level):
    p = subprocess.run(PY.split() + [os.path.join(HERE, "single_turn.py"), "--model", model, "--task", os.path.join(work, "task.py"), "--out", os.path.join(work, "cand.py")], capture_output=True, text=True)
    try:
        info = json.loads(p.stdout.strip().splitlines()[-1])
    except Exception:  # noqa
        info = {"ok": False, "cost_usd": None, "error": (p.stderr or p.stdout)[-300:]}
    if not info.get("ok"):
        return {"correct": False, "speedup": None, "samples": 1, "cost_usd": info.get("cost_usd"), "feedback": info.get("error", "")}
    return arm_row(evaluate(work, trials, level), 1, info.get("cost_usd"))


def run_evolve(models, rel, work, trials, level, max_samples, rng_seed, eval_timeout, name):
    ev = f"{PY} evaluator.py --task task.py --candidate cand.py --level {level}"
    cmd = [THRONG, "evolve", "--repo", work, "--evaluator", ev, "--seed", "cand.py", "--problem", os.path.join(work, "problem.md"),
           "--models", models, "--max-samples", str(max_samples), "--rng-seed", str(rng_seed), "--eval-timeout", str(eval_timeout), "--name", name, "--json"]
    for root, _d, files in os.walk(os.path.join(work, "vendor")):
        for f in files:
            cmd += ["--support", os.path.relpath(os.path.join(root, f), work).replace("\\", "/")]
    p = subprocess.run(cmd, capture_output=True, text=True)
    if p.returncode != 0:
        return {"correct": False, "speedup": None, "samples": 0, "cost_usd": None, "feedback": "throng evolve failed: " + (p.stderr or p.stdout)[-300:]}
    s = json.loads(p.stdout[p.stdout.index("{"):])
    best = os.path.join(work, ".throng", "evolve", name, "best", "cand.py")
    if os.path.exists(best):
        shutil.copyfile(best, os.path.join(work, "cand.py"))
    row = arm_row(evaluate(work, trials, level), s.get("samples"), s.get("cost_usd"))
    row["best_file"] = best if os.path.exists(best) else ""
    return row


def geomean(xs):
    return math.exp(sum(math.log(x) for x in xs) / len(xs)) if xs else None


def summarize(rows, arm):
    sp = [(r[arm]["speedup"] if r[arm]["correct"] and r[arm]["speedup"] else None) for r in rows]
    n = len(rows)
    allv = [x if x else 1.0 for x in sp]
    cor = [x for x in sp if x]
    return {
        "tasks": n, "correct": sum(1 for r in rows if r[arm]["correct"]),
        "geomean_speedup": geomean(allv), "geomean_correct": geomean(cor),
        "fast_1": sum(1 for x in sp if x and x > 1.0) / n if n else None,
        "samples": sum((r[arm]["samples"] or 0) for r in rows), "cost_usd": sum((r[arm]["cost_usd"] or 0) for r in rows),
    }


def f(x, p=3):
    return "-" if x is None else f"{x:.{p}f}"


def render(res):
    m = res["meta"]
    L = [f"# Kernel benchmark {m['date']}", "",
         f"- GPU: **{m['gpu']}**, torch {m['torch']}, triton {m['triton']}, CUDA {m['cuda']}",
         f"- throng {m['throng_version']} @ {m['throng_sha']}; models: {m['models']}; single-turn model: {m['single_model']}; evolve sample cap: {m['max_samples']} per task; split: {m['split']}",
         "- speedup = PyTorch reference time / candidate time (CUDA events, median); `-` = incorrect. "
         "geomean_speedup counts an incorrect kernel as 1.0 (fall back to the reference); fast_1 = share of all tasks correct and faster than the reference.",
         "- Only compare with numbers measured on the same GPU.", "",
         "| task | split | single correct | single speedup | evolve correct | evolve speedup | evolve samples | single cost $ | evolve cost $ |", "|---|---|---|---|---|---|---|---|---|"]
    for r in res["tasks"]:
        s, e = r["single"], r["evolve"]
        L.append(f"| {r['task']} | {r['split']} | {'yes' if s['correct'] else 'no'} | {f(s['speedup'])} | {'yes' if e['correct'] else 'no'} | {f(e['speedup'])} | {e['samples']} | {f(s['cost_usd'], 4)} | {f(e['cost_usd'], 4)} |")
    L += ["", "| arm | correct | geomean speedup (incorrect = 1.0) | geomean (correct only) | fast_1 | samples | cost $ |", "|---|---|---|---|---|---|---|"]
    for arm in ("single", "evolve"):
        t = res["summary"][arm]
        L.append(f"| {arm} | {t['correct']}/{t['tasks']} | {f(t['geomean_speedup'])} | {f(t['geomean_correct'])} | {f(t['fast_1'], 2)} | {t['samples']} | {f(t['cost_usd'], 4)} |")
    return "\n".join(L) + "\n"


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--models", required=True, help="a,b: evolve uses all, single-turn uses the first")
    ap.add_argument("--split", choices=["dev", "test", "all"], default="dev")
    ap.add_argument("--max-samples", type=int, default=32)
    ap.add_argument("--rng-seed", type=int, default=1)
    ap.add_argument("--eval-timeout", type=int, default=900)
    ap.add_argument("--trials", type=int, default=100, help="timing trials of the final evaluation of both arms")
    ap.add_argument("--tasks", default="", help="comma list of task file names to run (default: the whole split)")
    ap.add_argument("--arms", default="single,evolve")
    ap.add_argument("--out-dir", default=RESULTS)
    a = ap.parse_args()
    if a.split == "test":
        print("note: the test split is for the final report only; tune on dev", file=sys.stderr)
    tasks = read_tasks(a.split)
    if a.tasks:
        want = set(a.tasks.split(","))
        tasks = [t for t in tasks if os.path.basename(t[0]) in want or t[0] in want]
    arms = a.arms.split(",")
    date = datetime.datetime.now().strftime("%Y%m%d-%H%M%S")
    info = subprocess.run(PY.split() + ["-c", "import torch,json;t=None\ntry:\n import triton;t=triton.__version__\nexcept Exception: pass\nprint(json.dumps({'gpu':torch.cuda.get_device_name(0) if torch.cuda.is_available() else 'no CUDA GPU','torch':torch.__version__,'triton':t,'cuda':torch.version.cuda}))"], capture_output=True, text=True)
    gi = json.loads(info.stdout.strip().splitlines()[-1]) if info.returncode == 0 else {"gpu": "unknown", "torch": "unknown", "triton": None, "cuda": None}
    sha = subprocess.run(["git", "-C", HERE, "rev-parse", "--short", "HEAD"], capture_output=True, text=True).stdout.strip() or "unknown"
    ver = subprocess.run([THRONG, "--version"], capture_output=True, text=True).stdout.split()
    meta = {"date": date, "split": a.split, "models": a.models, "single_model": a.models.split(",")[0], "max_samples": a.max_samples, "rng_seed": a.rng_seed, "trials": a.trials,
            "gpu": gi["gpu"], "torch": gi["torch"], "triton": gi["triton"], "cuda": gi["cuda"], "throng_sha": sha, "throng_version": ver[-1] if ver else "unknown",
            "convention": "geomean_speedup: incorrect counts 1.0; fast_1: incorrect counts 0"}
    if gi["gpu"] == "no CUDA GPU":
        sys.exit("no CUDA GPU: the kernel benchmark needs one")
    rows = []
    base = tempfile.mkdtemp(prefix="kbench-")
    for rel, split in tasks:
        level = 2 if rel.startswith("level2") else 1
        stem = os.path.splitext(os.path.basename(rel))[0]
        row = {"task": rel, "split": split}
        for arm in ("single", "evolve"):
            work = os.path.join(base, arm, stem)
            os.makedirs(work)
            shutil.copyfile(os.path.join(VENDOR, "tasks", rel), os.path.join(work, "task.py"))
            shutil.copyfile(os.path.join(HERE, "seeds", rel), os.path.join(work, "cand.py")) if arm == "evolve" else None
            if arm == "evolve":
                shutil.copyfile(os.path.join(HERE, "evaluator.py"), os.path.join(work, "evaluator.py"))
                shutil.copyfile(os.path.join(HERE, "problem.md"), os.path.join(work, "problem.md"))
                shutil.copytree(os.path.join(VENDOR, "src"), os.path.join(work, "vendor", "kernelbench", "src"), ignore=shutil.ignore_patterns("adversarial_kernels", "__pycache__"))
                shutil.copyfile(os.path.join(VENDOR, "LICENSE"), os.path.join(work, "vendor", "kernelbench", "LICENSE"))
            if arm not in arms:
                row[arm] = {"correct": False, "speedup": None, "samples": 0, "cost_usd": None, "feedback": "arm not run"}
                continue
            t0 = time.time()
            if arm == "single":
                row[arm] = run_single(a.models.split(",")[0], rel, work, a.trials, level)
            else:
                row[arm] = run_evolve(a.models, rel, work, a.trials, level, a.max_samples, a.rng_seed, a.eval_timeout, f"kernels-{stem}-{date}"[:60])
            row[arm]["wall_secs"] = round(time.time() - t0, 1)
            print(f"{rel} {arm}: correct={row[arm]['correct']} speedup={f(row[arm]['speedup'])} samples={row[arm]['samples']}", flush=True)
        rows.append(row)
    res = {"meta": meta, "tasks": rows, "summary": {"single": summarize(rows, "single"), "evolve": summarize(rows, "evolve")}}
    os.makedirs(a.out_dir, exist_ok=True)
    out = os.path.join(a.out_dir, f"kernels-{date}")
    json.dump(res, open(out + ".json", "w", encoding="utf8"), indent=2)
    open(out + ".md", "w", encoding="utf8").write(render(res))
    print(render(res))
    print(out + ".json")


if __name__ == "__main__":
    main()
