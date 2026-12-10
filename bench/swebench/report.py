"""Summarize a run: python bench/swebench/report.py --run v2   -> bench/results/<run>/summary.md, summary.json

Each arm is measured on the tasks it finished; pairs are also compared on the tasks both finished.
"""
from __future__ import annotations

import argparse
import json
import statistics
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from common import RESULTS, task_ids, tdir  # noqa: E402

NAMES = {
    "A": "Claude Code alone",
    "C": "throng solve",
    "B": "throng fan-out x3 + gate",
    "A2": "Claude Code alone, proof test cmd",
    "B2": "throng fan-out x3 + proof gate",
}
ARMS = ["A", "C", "B", "A2", "B2"]
PAIRS = [("A", "C"), ("A", "B"), ("A2", "B2"), ("A", "A2"), ("B", "B2"), ("B", "C")]


def load(path: Path) -> dict:
    return json.loads(path.read_text(encoding="utf-8")) if path.exists() else {}


def pct(n: int, d: int) -> str:
    return f"{100 * n / d:.0f}%" if d else "n/a"


def stats(ids, rs, g, held_g):
    res = [i for i in ids if g[i].get("resolved")]
    claimed = [i for i in ids if rs[i].get("claimed_done")]
    false_done = [i for i in claimed if not g[i].get("resolved")]
    walls = [rs[i]["wall_s"] for i in ids]
    toks = [rs[i].get("tokens_total") or 0 for i in ids]
    cost = [rs[i].get("cost_equiv_usd") or 0 for i in ids]
    runs = [rs[i].get("test_runs", {}).get("count", 0) for i in ids]
    held = [i for i in ids if not rs[i].get("claimed_done")]
    return {
        "tasks": len(ids), "resolved": len(res), "claimed_done": len(claimed), "false_done": len(false_done),
        "false_done_ids": false_done, "resolved_ids": res,
        "said_not_done_but_resolved": [i for i in res if i not in claimed],
        "false_done_rate_of_claims": (len(false_done) / len(claimed)) if claimed else None,
        "wall_s_median": statistics.median(walls) if walls else None, "wall_s_total": sum(walls),
        "tokens_total": sum(toks), "cost_equiv_usd_total": round(sum(cost), 2),
        "cost_equiv_per_resolved": round(sum(cost) / len(res), 2) if res else None,
        "test_runs_total": sum(runs),
        "held_back": held, "held_back_unverified_resolved": [i for i in held if held_g.get(i, {}).get("resolved")],
    }


def gate_reasons(iid: str, arm: str, t0: float, t1: float) -> dict:
    """Why the test command said FAIL during one arm's run of one task (from devtest_runs.jsonl)."""
    out = {"runs": 0, "pass": 0, "regression": 0, "new_test_failing": 0, "no_proof": 0, "did_not_run": 0, "broke_tests": {}}
    p = tdir(iid) / "devtest_runs.jsonl"
    if not p.exists():
        return out
    for line in p.read_text(encoding="utf-8").splitlines():
        try:
            e = json.loads(line)
        except Exception:
            continue
        if e.get("arm") != arm or not (t0 <= e.get("t", 0) <= t1):
            continue
        out["runs"] += 1
        if not e.get("ran"):
            out["did_not_run"] += 1
        elif e.get("ok"):
            out["pass"] += 1
        elif e.get("broke"):
            out["regression"] += 1
            for t in e["broke"]:
                out["broke_tests"][t] = out["broke_tests"].get(t, 0) + 1
        elif e.get("new_failures"):
            out["new_test_failing"] += 1
        else:
            out["no_proof"] += 1
    return out


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--run", required=True)
    a = ap.parse_args()
    root = RESULTS / a.run
    grades = {k: load(root / "grades" / f"{k}.json") for k in ARMS + ["gold"] + [f"{x}-unverified" for x in ARMS]}
    arms = [x for x in ARMS if (root / x).exists()]
    all_ids = task_ids()
    done = {x: [i for i in all_ids if i in grades[x] and (root / x / i / "record.json").exists()] for x in arms}
    recs = {x: {i: load(root / x / i / "record.json") for i in done[x]} for x in arms}
    S = {x: dict(name=NAMES[x], **stats(done[x], recs[x], grades[x], grades.get(f"{x}-unverified", {}))) for x in arms}
    for x in arms:
        if x in ("B", "B2", "C"):
            ws = [w for i in done[x] for w in recs[x][i].get("workers", [])]
            fin = [w for w in ws if w.get("state") in ("VERIFIED", "FAILED")]
            S[x]["workers"] = {
                "finished": len(fin),
                "said_done": sum(1 for w in fin if w.get("claim_line") is True),
                "said_done_engine_rejected": sum(1 for w in fin if w.get("claim_line") is True and w.get("state") == "FAILED"),
                "stopped_by_winner": sum(1 for w in ws if w.get("state") == "stopped"),
            }
    pairs = {}
    for p, q in PAIRS:
        if p in arms and q in arms:
            common = [i for i in all_ids if i in done[p] and i in done[q]]
            if not common:
                continue
            sp = stats(common, recs[p], grades[p], {})
            sq = stats(common, recs[q], grades[q], {})
            pairs[f"{p} vs {q}"] = {"tasks": len(common), p: {k: sp[k] for k in ("resolved", "claimed_done", "false_done", "cost_equiv_usd_total", "wall_s_total")},
                                    q: {k: sq[k] for k in ("resolved", "claimed_done", "false_done", "cost_equiv_usd_total", "wall_s_total")},
                                    f"{p}_only": [i for i in sp["resolved_ids"] if i not in sq["resolved_ids"]],
                                    f"{q}_only": [i for i in sq["resolved_ids"] if i not in sp["resolved_ids"]]}
    # Gate rejections: tasks where a gated arm handed back nothing.
    rejections = {}
    for x in ("B", "B2", "C"):
        if x not in arms:
            continue
        for i in S[x]["held_back"]:
            r = recs[x][i]
            t0 = r.get("started_at") or ((root / x / i / "record.json").stat().st_mtime - r["wall_s"] - 30)
            t1 = t0 + r["wall_s"] + 60
            rejections.setdefault(x, {})[i] = {
                "unverified_attempt_resolved": grades.get(f"{x}-unverified", {}).get(i, {}).get("resolved"),
                "test_command_runs": gate_reasons(i, x, t0, t1),
                "workers": [(w["agent"], w.get("state"), w.get("claim_line")) for w in r.get("workers", [])],
            }
    summary = {"run": a.run, "arms": S, "pairs": pairs, "rejections": rejections,
               "gold_resolved": [i for i in all_ids if grades["gold"].get(i, {}).get("resolved")],
               "tasks": {x: done[x] for x in arms}}
    (root / "summary.json").write_text(json.dumps(summary, indent=1), encoding="utf-8")

    L = [f"# SWE-bench Verified subset, run `{a.run}`", ""]
    L.append(f"Graded by the official harness. Gold patch resolves {len(summary['gold_resolved'])} of the tasks it was run on. Each arm is measured on the tasks it finished (row Tasks).")
    L.append("")
    L.append("| Metric | " + " | ".join(f"{x}: {S[x]['name']}" for x in arms) + " |")
    L.append("| --- |" + " --- |" * len(arms))
    row = lambda name, f: L.append(f"| {name} | " + " | ".join(f(S[x]) for x in arms) + " |")
    row("Tasks", lambda s: f"{s['tasks']}")
    row("Resolved (hidden tests pass)", lambda s: f"{s['resolved']} ({pct(s['resolved'], s['tasks'])})")
    row("Said done", lambda s: f"{s['claimed_done']}")
    row("False done: said done, hidden tests fail", lambda s: f"{s['false_done']} of {s['claimed_done']} ({pct(s['false_done'], s['claimed_done'])})")
    row("Said not done, but resolved", lambda s: f"{len(s['said_not_done_but_resolved'])}")
    row("Wall time per task, median", lambda s: f"{s['wall_s_median'] or 0:.0f} s")
    row("Tokens, all tasks", lambda s: f"{s['tokens_total'] / 1e6:.2f} M")
    row("Cost-equivalent, all tasks", lambda s: f"${s['cost_equiv_usd_total']:.2f}")
    row("Cost-equivalent per resolved task", lambda s: f"${s['cost_equiv_per_resolved'] or 0:.2f}")
    row("Test runs", lambda s: f"{s['test_runs_total']}")
    L.append("")
    L.append("Paired, on the tasks both arms finished:")
    L.append("")
    L.append("| Pair | Tasks | Resolved | Said done | False done | Cost-eq | Only first resolved | Only second resolved |")
    L.append("| --- | --- | --- | --- | --- | --- | --- | --- |")
    for k, v in pairs.items():
        p, q = k.split(" vs ")
        L.append(f"| {k} | {v['tasks']} | {v[p]['resolved']} vs {v[q]['resolved']} | {v[p]['claimed_done']} vs {v[q]['claimed_done']} | "
                 f"{v[p]['false_done']} vs {v[q]['false_done']} | ${v[p]['cost_equiv_usd_total']:.2f} vs ${v[q]['cost_equiv_usd_total']:.2f} | "
                 f"{', '.join(v[f'{p}_only']) or '-'} | {', '.join(v[f'{q}_only']) or '-'} |")
    L.append("")
    for x in ("B", "B2", "C"):
        if x in arms and "workers" in S[x]:
            w = S[x]["workers"]
            L.append(f"- {x} workers: {w['finished']} finished, {w['said_done']} said DONE, the engine rejected {w['said_done_engine_rejected']} of those; {w['stopped_by_winner']} stopped when another won.")
    for x, rej in rejections.items():
        fn = [i for i, v in rej.items() if v["unverified_attempt_resolved"]]
        L.append(f"- {x} handed back nothing on {len(rej)} task(s); {len(fn)} of those were false negatives (the held-back attempt resolves the task): {', '.join(fn) or '-'}.")
        for i, v in rej.items():
            g = v["test_command_runs"]
            top = ", ".join(f"{t} x{n}" for t, n in sorted(g["broke_tests"].items(), key=lambda kv: -kv[1])[:3])
            L.append(f"  - {i}: held-back attempt {'resolves' if v['unverified_attempt_resolved'] else 'does not resolve'}; "
                     f"{g['runs']} test runs: {g['pass']} pass, {g['regression']} regression, {g['new_test_failing']} new test failing, "
                     f"{g['no_proof']} no proof, {g['did_not_run']} did not run" + (f"; most broken: {top}" if top else ""))
    L.append("")
    L.append("| Task | " + " | ".join(f"{x} done / resolved / s / tokens" for x in arms) + " |")
    L.append("| --- |" + " --- |" * len(arms))
    for i in all_ids:
        cells = []
        for x in arms:
            if i not in done[x]:
                cells.append("-")
                continue
            r, g = recs[x][i], grades[x][i]
            cells.append(f"{'Y' if r.get('claimed_done') else 'n'} / {'Y' if g.get('resolved') else 'n'} / {r.get('wall_s', 0):.0f} / {(r.get('tokens_total') or 0) / 1e3:.0f}k")
        L.append(f"| {i} | " + " | ".join(cells) + " |")
    (root / "summary.md").write_text("\n".join(L) + "\n", encoding="utf-8")
    print("\n".join(L))
    return 0


if __name__ == "__main__":
    sys.exit(main())
