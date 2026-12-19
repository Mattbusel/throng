"""Summarize the proof-strength runs: one JSONL row per task trial, then totals.

python -I summarize.py <runs dir> <out.jsonl>
"""
import json
import sys
from pathlib import Path

runs = Path(sys.argv[1])
rows = []
for res in sorted(runs.glob("*/trial*/result.json")):
    iid = res.parent.parent.name
    trial = int(res.parent.name.replace("trial", ""))
    r = json.loads(res.read_text(encoding="utf-8"))
    kept = r.get("kept", [])
    disc = r.get("discarded", [])
    examiner_level = [d for d in disc if d["name"] == "examiner"]
    cands = r.get("candidates", {})
    def per(name):
        c = cands.get(name)
        if not c:
            return None
        return {"failures": len(c["failures"]), "tests": c.get("tests", [])}
    gold = per("gold")
    base = per("base")
    wrongs = {k: per(k) for k in cands if k.startswith("wrong-")}
    call = r.get("call", {})
    # A re-graded reply (no new call) keeps the cost record of the run that made the call.
    if "reused_reply" in call and (res.parent / "result-build1.json").exists():
        call = json.loads((res.parent / "result-build1.json").read_text(encoding="utf-8")).get("call", {})
    row = {
        "task": iid,
        "trial": trial,
        "examiner": r.get("examiner"),
        "k": r.get("k"),
        "runner": r.get("runner"),
        "requirements": len(r.get("requirements", [])),
        "files_written": len(r.get("files", [])),
        "tests_seen": len(kept) + len([d for d in disc if d["name"] != "examiner"]),
        "kept_by_assertion": sum(1 for k in kept if not k.get("reason")),
        "kept_raised_inside": sum(1 for k in kept if k.get("reason")),
        "kept": len(kept),
        "kept_reasons": [k.get("reason") for k in kept if k.get("reason")],
        "discarded": [{"name": d["name"], "reason": d["reason"][:200]} for d in disc],
        "gold_pass": sum(1 for t in (gold or {}).get("tests", []) if t["passed"]),
        "gold_fail": sum(1 for t in (gold or {}).get("tests", []) if not t["passed"]),
        "gold_fail_tests": [(t["name"], t.get("reason", "")) for t in (gold or {}).get("tests", []) if not t["passed"]],
        "base_fail": sum(1 for t in (base or {}).get("tests", []) if not t["passed"]),
        "wrong": {k: {"rejected": v["failures"] > 0, "failing_kept": v["failures"], "rejected_by_assertion_kept": any((not t["passed"]) and not t.get("reason") for t in v["tests"])} for k, v in wrongs.items()},
        "usd_list_equivalent": call.get("total_cost_usd"),
        "examiner_ms": call.get("ms"),
        "usage": call.get("usage"),
    }
    rows.append(row)
with open(sys.argv[2], "w", encoding="utf-8") as f:
    for row in rows:
        f.write(json.dumps(row) + "\n")
tot = lambda k: sum(r[k] for r in rows)
print(f"rows {len(rows)}; tests seen {tot('tests_seen')}; kept before (c) {tot('kept_by_assertion')}; kept after (c) {tot('kept')}; tasks with a kept test before {sum(1 for r in rows if r['kept_by_assertion'])} after {sum(1 for r in rows if r['kept'])}")
print(f"gold: {tot('gold_pass')} pass / {tot('gold_pass') + tot('gold_fail')} kept; base fails {tot('base_fail')}")
w = [(r["task"], r["trial"], k, v) for r in rows for k, v in r["wrong"].items()]
print("wrong fixes:", [(t, tr, k, v["rejected"]) for t, tr, k, v in w])
print("usd", sum(r["usd_list_equivalent"] or 0 for r in rows))
