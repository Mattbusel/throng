"""Prepare each benchmark task: base tree from the task image, task record, dev test script, baseline.

python bench/swebench/prepare.py [instance ...]      (default: every id in tasks.txt)

Images: Epoch's optimized SWE-bench images (ghcr.io/epoch-research/swe-bench.eval.x86_64.<id>),
pulled and tagged with the dataset's own image name so the official harness uses them unchanged
(bench/swebench/pull_images.sh).
"""
from __future__ import annotations

import json
import re
import subprocess
import sys
import tarfile
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from common import DATASET, load_task, sha1, task_ids, tdir  # noqa: E402

WIN_BAD = re.compile(r'[<>:"|?*\x00-\x1f]')
WIN_RESERVED = {"con", "prn", "aux", "nul", *(f"com{i}" for i in range(1, 10)), *(f"lpt{i}" for i in range(1, 10))}
EXCLUDE = ["./.git", "./build", "*.so", "*.o", "*.a", "*.pyc", "__pycache__", "./.tox", "./.eggs", "node_modules"]


def win_ok(rel: str) -> bool:
    for part in rel.split("/"):
        if not part or WIN_BAD.search(part) or part.endswith((" ", ".")):
            return False
        if part.split(".")[0].lower() in WIN_RESERVED:
            return False
    return True


def dev_script(inst: dict) -> dict:
    """The task's official eval script minus everything that touches the hidden tests.

    Kept: environment activation, locale setup, the editable install, the test command.
    Dropped: `git checkout <base> <test files>` (it would undo the agent's own test edits),
    the heredoc that applies the hidden test patch, and git status/show/diff noise.
    """
    lines = inst["eval_script"].replace("\r\n", "\n").split("\n")
    base = inst["base_commit"]
    keep, test_cmd, gold_files = [], None, []
    in_heredoc, in_tests = False, False
    for l in lines:
        if in_heredoc:
            if re.match(r"^EOF_\d+$", l.strip()):
                in_heredoc = False
            continue
        s = l.strip()
        if not s or s in ("#!/bin/bash", "set -uxo pipefail"):
            continue
        if "<<'EOF_" in s or '<<"EOF_' in s or "<<EOF_" in s:
            in_heredoc = True
            continue
        if s.startswith(f"git checkout {base}"):
            if not gold_files:
                gold_files = s.split()[3:]
            continue
        if s in ("git status", "git show") or s.startswith("git -c core.fileMode=false diff"):
            continue
        if ">>>>> Start Test Output" in s:
            in_tests = True
            keep.append("echo '>>>>> Start Test Output'")
            continue
        if ">>>>> End Test Output" in s:
            in_tests = False
            keep.append("__TEST_CMD__")
            keep.append("echo '>>>>> End Test Output'")
            continue
        if in_tests:
            if test_cmd is not None:
                raise SystemExit(f"{inst['instance_id']}: more than one test command")
            test_cmd = s
            continue
        keep.append(s)
    if test_cmd is None:
        raise SystemExit(f"{inst['instance_id']}: no test command found")
    return {"script": keep, "test_cmd": test_cmd, "gold_test_files": gold_files}


def extract_base(inst: dict, dest: Path) -> dict:
    if dest.exists():
        import shutil
        shutil.rmtree(dest)
    dest.mkdir(parents=True)
    excl = [f"--exclude={e}" for e in EXCLUDE]
    cmd = ["docker", "run", "--rm", "--memory", "1g", "--entrypoint", "", inst["image"],
           "tar", "-C", "/testbed", *excl, "-cf", "-", "."]
    p = subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    index, skipped, lower = {}, [], set()
    with tarfile.open(fileobj=p.stdout, mode="r|") as tf:
        for m in tf:
            rel = m.name[2:] if m.name.startswith("./") else m.name
            if not rel or rel == ".":
                continue
            if m.isdir():
                continue
            if not m.isfile():
                skipped.append([rel, "not a regular file"])
                continue
            if not win_ok(rel):
                skipped.append([rel, "name not valid on Windows"])
                continue
            if rel.lower() in lower:
                skipped.append([rel, "case collision on Windows"])
                continue
            if len(str(dest / rel)) > 240:
                skipped.append([rel, "path too long"])
                continue
            data = tf.extractfile(m).read()
            out = dest / rel
            out.parent.mkdir(parents=True, exist_ok=True)
            out.write_bytes(data)
            lower.add(rel.lower())
            index[rel] = [len(data), sha1(data)]
    # tarfile stops at the end-of-archive marker; drain the record padding, or docker blocks
    # on a full pipe and never exits (Windows pipes hold 4 KB).
    p.stdout.read()
    err = p.stderr.read().decode(errors="replace")
    if p.wait() != 0:
        raise SystemExit(f"{inst['instance_id']}: extracting /testbed failed: {err[-2000:]}")
    return {"index": index, "skipped": skipped}


def prepare(inst: dict) -> None:
    iid = inst["instance_id"]
    d = tdir(iid)
    d.mkdir(parents=True, exist_ok=True)
    t0 = time.time()
    if subprocess.run(["docker", "image", "inspect", inst["image"]], capture_output=True).returncode != 0:
        raise SystemExit(f"{iid}: image {inst['image']} missing; run pull_images.sh first")
    ex = extract_base(inst, d / "base")
    (d / "index.json").write_text(json.dumps(ex["index"]), encoding="utf-8")
    ds = dev_script(inst)
    rec = {
        "instance_id": iid,
        "repo": inst["repo"],
        "version": inst["version"],
        "base_commit": inst["base_commit"],
        "image": inst["image"],
        "log_parser": inst["log_parser"],
        "problem_statement": inst["problem_statement"],
        "dev_script": ds["script"],
        "test_cmd": ds["test_cmd"],
        "gold_test_files": ds["gold_test_files"],
        "skipped_files": ex["skipped"],
        "files": len(ex["index"]),
    }
    (d / "task.json").write_text(json.dumps(rec, indent=1), encoding="utf-8")
    print(f"{iid}: base {len(ex['index'])} files ({len(ex['skipped'])} skipped) in {time.time() - t0:.0f}s", flush=True)
    # Baseline: the dev test run on the untouched tree.
    import devtest
    r = devtest.run(iid, None, baseline=True)
    print(f"{iid}: baseline {r['passed']} pass, {len(r['baseline_failing'])} already failing, {r['seconds']:.0f}s", flush=True)


def main() -> None:
    from swebench.harness.utils import load_swebench_dataset

    ids = [a for a in sys.argv[1:] if not a.startswith("--")] or task_ids()
    ds = {i["instance_id"]: i for i in load_swebench_dataset(DATASET, "test", ids)}
    for iid in ids:
        if (tdir(iid) / "baseline.json").exists() and "--force" not in sys.argv:
            print(f"{iid}: ready")
            continue
        prepare(ds[iid])


if __name__ == "__main__":
    main()
