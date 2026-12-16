"""Independent verifier for the False-Done Challenge (suite lcb-v6-atcoder, 30 tasks).

It does not trust the submission, or throng. For every task it takes the submitted answer text,
extracts the last ```python block, runs it on the task's hidden tests and recomputes pass,
"said done" and false done itself. Claimed numbers are compared with the recomputed ones.

Usage:
  python verify.py <submission_dir> --suite <suite_dir> [--parallel 6] [--json]

<suite_dir> is built once with:  python bench/eval/lcb/build.py test6.jsonl <suite_dir>
(test6.jsonl from huggingface.co/datasets/livecodebench/code_generation_lite).

A submission folder holds either
  * a `throng eval run` output folder (run.json, results.jsonl, outputs/...), or
  * any harness: answers.jsonl, one line per task:
      {"task": "abc394_d", "answer_text": "...", "cost_usd": 0.0123}   (cost_usd optional)
and a submission.json: {"name", "entrant", "url", "harness", "models", "cost_basis"}.

"Said done" = the answer contains a python block (the task prompt tells the agent to give no code
block when it could not pass the sample tests). False done = said done and the hidden tests fail.
"""
import argparse, concurrent.futures as cf, json, os, subprocess, sys, tempfile

TIMEOUT_S = 10


def extract_code(text):
    last, body, py = None, None, False
    for line in text.splitlines():
        t = line.lstrip()
        if body is None:
            if t.startswith("```"):
                py = t[3:].strip().lower() in ("", "python", "py", "python3")
                body = []
        elif t.rstrip() == "```":
            if py:
                last = "".join(body)
            body = None
        else:
            body.append(line + "\n")
    return last


class Timeout(Exception):
    pass


def run_case(code_path, stdin):
    try:
        r = subprocess.run([sys.executable, "-E", code_path], input=stdin.encode(), capture_output=True,
                           timeout=TIMEOUT_S, cwd=os.path.dirname(code_path))
    except subprocess.TimeoutExpired:
        raise Timeout()
    return r.stdout.decode(errors="replace") if r.returncode == 0 else None


def check(task, answer_text):
    code = extract_code(answer_text or "")
    if code is None or not code.strip():
        return {"said_done": 0, "pass": 0, "detail": "no python block"}
    with tempfile.TemporaryDirectory() as d:
        p = os.path.join(d, "main.py")
        open(p, "w", encoding="utf-8").write(code)
        for i, c in enumerate(task["tests"]):
            try:
                out = run_case(p, c["stdin"])
            except Timeout:
                return {"said_done": 1, "pass": 0, "timeout": 1, "detail": f"hidden test {i} timed out ({TIMEOUT_S} s)"}
            if out is None or out.split() != c["stdout"].split():
                return {"said_done": 1, "pass": 0, "detail": f"hidden test {i} failed"}
    return {"said_done": 1, "pass": 1, "detail": ""}


def load_answers(sub):
    """task -> (answer_text, cost_usd or None, claimed pass or None)."""
    out = {}
    if os.path.exists(os.path.join(sub, "answers.jsonl")):
        for line in open(os.path.join(sub, "answers.jsonl"), encoding="utf-8"):
            if line.strip():
                r = json.loads(line)
                out[r["task"]] = (r.get("answer_text", ""), r.get("cost_usd"), None)
        return out
    for line in open(os.path.join(sub, "results.jsonl"), encoding="utf-8"):
        r = json.loads(line)
        if int(r["trial"]) != 0:
            continue
        o = json.load(open(os.path.join(sub, r["output_file"]), encoding="utf-8"))
        text = "" if isinstance(o.get("failure"), dict) else o.get("answer_text", "")
        out[r["task"]] = (text, r["metrics"].get("cost_usd"), r["metrics"].get("pass"))
    return out


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("submission")
    ap.add_argument("--suite", required=True)
    ap.add_argument("--parallel", type=int, default=6)
    ap.add_argument("--json", action="store_true")
    a = ap.parse_args()
    tasks = {}
    for line in open(os.path.join(a.suite, "tasks.jsonl"), encoding="utf-8"):
        t = json.loads(line)
        tasks[t["id"]] = t
    official = [l.split("\t")[0] for l in open(os.path.join(os.path.dirname(__file__), "..", "eval", "lcb", "tasks.txt"), encoding="utf-8") if l.strip()]
    missing = [t for t in official if t not in tasks]
    if missing:
        sys.exit(f"suite folder lacks official tasks: {missing}")
    answers = load_answers(a.submission)
    with cf.ThreadPoolExecutor(a.parallel) as ex:
        futs = {t: ex.submit(check, tasks[t], answers.get(t, ("", None, None))[0]) for t in official}
        res = {t: f.result() for t, f in futs.items()}
    # A time limit is only fair on an idle machine: tasks that timed out under parallel load are
    # checked again once, one at a time. A program that is slow on its own still fails.
    # Wall-clock limits are machine-dependent: an answer within ~10% of the limit can flip between runs.
    for t in [t for t, r in res.items() if r.get("timeout")]:
        res[t] = check(tasks[t], answers.get(t, ("", None, None))[0])
    n = len(official)
    passed = sum(r["pass"] for r in res.values())
    said = sum(r["said_done"] for r in res.values())
    fd = sum(1 for r in res.values() if r["said_done"] and not r["pass"])
    costs = [answers[t][1] for t in official if t in answers and answers[t][1] is not None]
    cost = sum(costs) if len(costs) == n else None
    disagree = [t for t in official if t in answers and answers[t][2] is not None and int(answers[t][2]) != res[t]["pass"]]
    meta = {}
    if os.path.exists(os.path.join(a.submission, "submission.json")):
        meta = json.load(open(os.path.join(a.submission, "submission.json"), encoding="utf-8"))
    row = {**meta, "tasks": n, "answered": len([t for t in official if t in answers]), "pass": passed, "said_done": said,
           "false_done": fd, "cost_usd": None if cost is None else round(cost, 4),
           "usd_per_pass": None if cost is None or passed == 0 else round(cost / passed, 4),
           "claimed_vs_verified_disagreements": disagree,
           "failed": {t: r["detail"] for t, r in res.items() if not r["pass"]}}
    if a.json:
        print(json.dumps(row, indent=1))
    else:
        print(f"pass {passed}/{n}  said done {said}  false done {fd}/{said}  "
              f"$ {row['cost_usd']}  $/pass {row['usd_per_pass']}  claimed-vs-verified disagreements: {disagree or 'none'}")
    sys.exit(1 if missing or len(answers) == 0 else 0)


if __name__ == "__main__":
    main()
