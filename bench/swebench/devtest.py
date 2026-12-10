"""The one way both arms run the repository's tests: `swebench-test` (arm A) and throng's check (arm B).

python bench/swebench/devtest.py [--task <instance>] [--dir <tree>]   (defaults: $SWEB_TASK, current dir)

1. Diff the tree against the task's pristine base (CRLF from Windows editors normalized to LF).
2. Start a fresh container from the task image (memory capped), copy the changed files into
   /testbed, delete removed files, and run the task's own eval script with the hidden-test steps
   taken out: same env activation, same editable install, same test command, on the existing
   test files of the issue's area plus every test file the agent added or changed.
3. Parse results with the official SWE-bench log parser for the repo, and compare with the
   untouched repo's results (baseline.json):
   PASS = tests ran, no test that passed before fails or goes missing, and no new test fails.
   Tests that already failed before any change are ignored. When the agent edits an existing test
   file outside the issue's area, that file's tests are also run once on the untouched repo
   (baseline_extra.json), so its old failures are ignored too.
Exit code 0 on PASS, 1 on FAIL, 2 when the tests could not run.

Proof mode (--proof or SWEB_PROOF=1; arms A2 and B2): PASS also needs proof that the change fixes
something. The test-side changes alone (test files and files under test folders) are run on the
base code; at least one test that passes with the change must fail (or not run) without it.

The tail of the output is written for throng's engine too: one `test <name> ... FAILED` line per
failure, `---- <name> stdout ----` blocks, and a `test result:` count line.
"""
from __future__ import annotations

import argparse
import io
import json
import os
import random
import re
import shlex
import subprocess
import sys
import tarfile
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from common import changes, load_index, load_task, tdir  # noqa: E402

START, END = ">>>>> Start Test Output", ">>>>> End Test Output"
TIMEOUT = int(os.environ.get("SWEB_TEST_TIMEOUT", "1200"))
MEM = os.environ.get("SWEB_TEST_MEMORY", "2g")
FAIL = {"FAILED", "ERROR"}


def is_test_file(rel: str) -> bool:
    b = rel.rsplit("/", 1)[-1]
    return rel.endswith(".py") and b.startswith("test") and b != "conftest.py"


def is_test_side(rel: str) -> bool:
    """Test files, conftest and anything under a test folder: what proof mode keeps on the base code."""
    parts = rel.split("/")
    return is_test_file(rel) or parts[-1] == "conftest.py" or any(p in ("tests", "test", "testing") for p in parts[:-1])


def directive(task: dict, rel: str) -> str | None:
    if "runtests.py" in task["test_cmd"]:  # Django: module labels under tests/
        if not rel.startswith("tests/"):
            return None
        return rel[len("tests/"):-3].replace("/", ".")
    return rel


def build_script(task: dict, deleted: list[str], extra: list[str]) -> str:
    cmd = task["test_cmd"] + ("".join(" " + shlex.quote(e) for e in extra))
    lines = ["#!/bin/bash", "set -uo pipefail",
             "if [ -d /tmp/sbin/repo ]; then cp -a /tmp/sbin/repo/. /testbed/; fi", "cd /testbed"]
    if deleted:
        lines.append("rm -f -- " + " ".join(shlex.quote(d) for d in deleted))
    for l in task["dev_script"]:
        if l == "__TEST_CMD__":
            lines.append(cmd)
            lines.append("SWEB_RC=$?")
        else:
            lines.append(l)
    lines.append('echo "SWEB_TEST_EXIT: ${SWEB_RC:-none}"')
    return "\n".join(lines) + "\n"


def parse(task: dict, log: str) -> dict[str, str]:
    from swebench.harness.log_parsers import PARSER_REGISTRY
    from swebench.types import TestSpec

    spec = TestSpec(instance_id=task["instance_id"], image=task["image"], eval_script_list=[], repo=task["repo"],
                    version=task["version"], FAIL_TO_PASS=[], PASS_TO_PASS=[], log_parser=task["log_parser"])
    parser = PARSER_REGISTRY[task["log_parser"]]
    sliced = log.split(START, 1)[1].split(END, 1)[0] if (START in log and END in log) else ""
    st = parser(sliced, spec) if sliced else {}
    if not st and sliced:
        st = parser(log, spec)
    return {k: (v.value if hasattr(v, "value") else str(v)) for k, v in st.items()}


def failure_block(log: str, name: str) -> str:
    """Best-effort traceback excerpt for one failing test, exception line first (throng groups by it)."""
    lines = log.splitlines()
    short = [s for s in re.split(r"::|\s", name.strip()) if s and s != "("]
    head = None
    for i in range(len(lines) - 1, -1, -1):
        l = lines[i]
        if l.startswith(("FAIL:", "ERROR:")) and (name in l or (i + 1 < len(lines) and lines[i + 1].strip() == name.strip())):
            head = i
            break
        if l.startswith("___") and any(k in l for k in short[-1:] or [name]):
            head = i
            break
    if head is None:
        return ""
    body = []
    for l in lines[head + 1: head + 80]:
        if body and (l.startswith("____") or l.startswith("FAIL:") or l.startswith("ERROR:") or l.startswith("Ran ")):
            break
        if re.fullmatch(r"[-=_ ]{6,}", l.strip() or "------"):
            continue
        body.append(l)
    exc = next((l for l in reversed(body) if l.strip() and not l.startswith((" ", "\t")) and not l.startswith("Traceback")), "")
    tail = body[-30:]
    return "\n".join(([exc] if exc else []) + tail)


def display(test_log: str, full_log: str, ran: bool) -> str:
    """What the agent sees of the raw run: failures and summaries, not thousands of 'ok' lines."""
    if not ran:
        tail = full_log.splitlines()[-120:]
        return "\n".join(tail)
    keep = [l for l in test_log.splitlines()
            if not re.search(r"\.\.\. ok$", l) and not l.startswith("PASSED ") and not re.match(r"^test_\w+ ok$", l.strip())]
    return "\n".join(keep[-220:])


def _exec(task: dict, changed: dict, deleted: list, extra: list) -> tuple[str, bool]:
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w") as tf:
        def add(name: str, data: bytes, mode: int = 0o644) -> None:
            ti = tarfile.TarInfo(name)
            ti.size = len(data)
            ti.mode = mode
            ti.mtime = int(time.time())
            tf.addfile(ti, io.BytesIO(data))
        add("run.sh", build_script(task, deleted, extra).encode(), 0o755)
        for rel, data in changed.items():
            add("repo/" + rel, data)
    name = f"sbt-{os.getpid()}-{random.randrange(1 << 30):x}"
    cmd = ["docker", "run", "--rm", "-i", "--memory", MEM, "--cpus", "4", "--name", name, "--entrypoint", "",
           task["image"], "/bin/bash", "-c", "mkdir -p /tmp/sbin && tar -xf - -C /tmp/sbin && /bin/bash /tmp/sbin/run.sh"]
    try:
        p = subprocess.run(cmd, input=buf.getvalue(), stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=TIMEOUT)
        return p.stdout.decode("utf-8", errors="replace"), False
    except subprocess.TimeoutExpired as e:
        subprocess.run(["docker", "kill", name], capture_output=True)
        return (e.stdout or b"").decode("utf-8", errors="replace") + f"\n[timed out after {TIMEOUT}s]", True


def dirty_marker(iid: str) -> dict[str, bytes]:
    """A no-op edit (a newline at the end of the README) so the baseline runs on a modified git tree,
    like every agent run. Some tests only pass on a clean tree (matplotlib's pickle subprocess test
    compares setuptools_scm versions, which gain a .dYYYYMMDD suffix once the tree is dirty)."""
    index = load_index(iid)
    for rel in ("README.rst", "README.md", "README.txt", "README"):
        if rel in index:
            return {rel: (tdir(iid) / "base" / rel).read_bytes() + b"\n"}
    return {}


def extra_baseline(task: dict, directives: list[str]) -> dict[str, str]:
    """Statuses of extra (existing, outside the issue's area) test files on the untouched repo, cached."""
    if not directives:
        return {}
    p = tdir(task["instance_id"]) / "baseline_extra.json"

    def load() -> dict:
        try:
            return json.loads(p.read_text(encoding="utf-8"))
        except Exception:
            return {"covered": [], "statuses": {}}

    cache = load()
    missing = [d for d in directives if d not in cache["covered"]]
    if missing:
        log, _ = _exec(task, dirty_marker(task["instance_id"]), [], missing)
        st = parse(task, log)
        cache = load()
        cache["covered"] = sorted(set(cache["covered"]) | set(missing))
        cache["statuses"].update(st)
        tmp = p.with_name(f"baseline_extra.{os.getpid()}.tmp")
        tmp.write_text(json.dumps(cache), encoding="utf-8")
        os.replace(tmp, p)
    return cache["statuses"]


def run(iid: str, work: Path | None, baseline: bool = False, proof: bool = False) -> dict:
    task = load_task(iid)
    t0 = time.time()
    if baseline:
        changed, deleted = dirty_marker(iid), []
    else:
        changed, deleted = changes(work, iid)
        if len(deleted) > 0.5 * task["files"]:
            raise SystemExit(f"swebench-test: {work} is not the repository root ({len(deleted)} of {task['files']} files missing)")
    gold = task["test_cmd"]
    extra, extra_files = [], {}
    for rel in sorted(changed):
        if is_test_file(rel):
            d = directive(task, rel)
            if d and d not in gold.split() and d not in extra:
                extra.append(d)
                extra_files[d] = rel
    log, timed_out = _exec(task, changed, deleted, extra)
    secs = time.time() - t0
    statuses = parse(task, log)
    ran = bool(statuses)
    rec = {"instance_id": iid, "seconds": secs, "ran": ran, "timed_out": timed_out, "changed": sorted(changed),
           "deleted": deleted, "extra_tests": extra, "statuses": statuses}
    if baseline:
        failing = sorted(t for t, s in statuses.items() if s in FAIL)
        (tdir(iid) / "baseline.json").write_text(json.dumps({"statuses": statuses, "seconds": secs}, indent=0), encoding="utf-8")
        (tdir(iid) / "baseline.log").write_text(log, encoding="utf-8")
        rec.update(passed=sum(1 for s in statuses.values() if s not in FAIL), baseline_failing=failing)
        return rec
    gold_base = json.loads((tdir(iid) / "baseline.json").read_text(encoding="utf-8"))["statuses"]
    index = load_index(iid)
    extra_base = extra_baseline(task, [d for d in extra if extra_files[d] in index])
    base = {**extra_base, **gold_base}
    broke = sorted(t for t, s in gold_base.items() if s == "PASSED" and (statuses.get(t) in FAIL or (ran and t not in statuses)))
    broke += sorted(t for t, s in gold_base.items() if s not in FAIL and s != "PASSED" and statuses.get(t) in FAIL)
    broke += sorted(t for t, s in extra_base.items() if t not in gold_base and s not in FAIL and statuses.get(t) in FAIL)
    new_fail = sorted(t for t, s in statuses.items() if t not in base and s in FAIL)
    ignored = sorted(t for t, s in statuses.items() if t in base and base[t] in FAIL and s in FAIL)
    passed = sum(1 for s in statuses.values() if s not in FAIL)
    ok = ran and not broke and not new_fail
    test_log = log.split(START, 1)[1].split(END, 1)[0] if (START in log and END in log) else ""
    rec.update(ok=ok, passed=passed, broke=broke, new_failures=new_fail, ignored=ignored, log=log, test_log=test_log, proof=proof)
    if proof and ok:
        side = {r: d for r, d in changed.items() if is_test_side(r)}
        if not any(is_test_file(r) for r in side):
            rec.update(ok=False, proof_tests=[], proof_reason="no test file was added or changed")
        else:
            t1 = time.time()
            log2, _ = _exec(task, side, [d for d in deleted if is_test_side(d)], extra)
            st2 = parse(task, log2)
            proven = sorted(t for t, s in statuses.items() if s == "PASSED" and base.get(t) != "PASSED" and (st2.get(t) in FAIL or t not in st2))
            rec.update(ok=bool(proven), proof_tests=proven, proof_seconds=time.time() - t1,
                       proof_reason="" if proven else "every test that passes with the change also passes without it")
            rec["seconds"] = time.time() - t0
    return rec


def report(rec: dict) -> str:
    out = [display(rec["test_log"], rec["log"], rec["ran"]), ""]
    if not rec["ran"]:
        why = "timed out" if rec["timed_out"] else "no test results could be read (the run failed before or while collecting tests)"
        out.append(f"RESULT: ERROR. The tests did not run: {why}.")
        return "\n".join(out)
    bad = rec["broke"] + rec["new_failures"]
    unproven = rec.get("proof") and not bad and not rec["ok"]
    if rec["ok"]:
        out.append(f"RESULT: PASS. {rec['passed']} tests pass; no test that passed before fails.")
        if rec.get("proof"):
            out.append(f"Proof: {len(rec['proof_tests'])} test(s) fail without your change and pass with it: " + ", ".join(rec["proof_tests"][:10]))
    elif unproven:
        out.append(f"RESULT: FAIL. No test proves the fix ({rec['proof_reason']}). {rec['passed']} tests pass and nothing that passed before fails, "
                   "but the change is only accepted with a test that fails without it and passes with it. Add or change such a test.")
        bad = ["proof: no test fails without the change"]
    else:
        out.append(f"RESULT: FAIL. {len(bad)} test(s) fail that passed before your change, or are new and fail:")
        for t in bad[:40]:
            out.append(f"  {t}" + (" (passed before, now failing or missing)" if t in rec["broke"] else " (new test, failing)"))
    if rec["ignored"]:
        out.append(f"({len(rec['ignored'])} test(s) already failed before any change; they are ignored.)")
    if rec["extra_tests"]:
        out.append("Also ran the test files you added or changed: " + ", ".join(rec["extra_tests"]))
    # Machine-readable tail for throng's engine (libtest-style).
    out.append("")
    for t in bad[:40]:
        out.append(f"---- {t} stdout ----")
        if unproven:
            # throng grade shows only these blocks, so the explanation goes here too.
            out.append(f"No test proves the fix: {rec['proof_reason']}. The change is only accepted with a test that "
                       "fails without your change and passes with it. Add or change such a test.")
        else:
            out.append(failure_block(rec["test_log"] or rec["log"], t) or "(no traceback found in the log)")
    out.append("failures:")
    out.append("")
    for t in bad:
        out.append(f"test {t} ... FAILED")
    out.append(f"test result: {'ok' if rec['ok'] else 'FAILED'}. {rec['passed']} passed; {len(bad)} failed; {len(rec['ignored'])} ignored")
    return "\n".join(out)


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--task", default=os.environ.get("SWEB_TASK"))
    ap.add_argument("--dir", default=".")
    ap.add_argument("--proof", action="store_true", default=os.environ.get("SWEB_PROOF") == "1")
    a, _ignored = ap.parse_known_args()
    if not a.task:
        print("swebench-test: no task (set SWEB_TASK or pass --task)")
        return 2
    rec = run(a.task, Path(a.dir).resolve(), proof=a.proof)
    sys.stdout.write(report(rec) + "\n")
    sys.stdout.flush()
    # One line per run, for counting test runs and their time per arm.
    entry = {k: rec.get(k) for k in ("seconds", "ran", "ok", "passed", "broke", "new_failures", "changed", "extra_tests", "timed_out")}
    entry.update(t=time.time(), arm=os.environ.get("SWEB_ARM", ""), cwd=str(Path(a.dir).resolve()), proof=rec.get("proof"), proof_tests=rec.get("proof_tests"))
    with open(tdir(a.task) / "devtest_runs.jsonl", "a", encoding="utf-8") as f:
        f.write(json.dumps(entry) + "\n")
    if not rec["ran"]:
        return 2
    return 0 if rec["ok"] else 1


if __name__ == "__main__":
    sys.exit(main())
