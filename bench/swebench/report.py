"""Summarize a run: python bench/swebench/report.py --run v1   -> bench/results/<run>/summary.md, summary.json"""
from __future__ import annotations

import argparse
import json
import statistics
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from common import RESULTS, task_ids  # noqa: E402

NAMES = {
    "A": "Claude Code alone",
    "B": "throng, 3 workers + gate",
    "A2": "Claude Code alone, proof test cmd",
    "B2": "throng, 3 workers + proof gate",
}
ARMS = ["A", "B", "A2", "B2"]


def load(path: Path) -> dict:
    return json.loads(path.read_text(encoding="utf-8")) if path.exists() else {}


def pct(n: int, d: int) -> str:
    return f"{100 * n / d:.0f}%" if d else "n/a"


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--run", required=True)
    a = ap.parse_args()
    root = RESULTS / a.run
    grades = {k: load(root / "grades" / f"{k}.json") for k in ARMS + ["gold", "B-unverified", "B2-unverified"]}
    arms = [x for x in ARMS if (root / x).exists()]
    # Only tasks every present arm finished and graded, so the arms are compared on the same tasks.
    ids = [i for i in task_ids() if all(i in grades[x] and (root / x / i / "record.json").exists() for x in arms)]
    recs = {x: {i: load(root / x / i / "record.json") for i in ids} for x in arms}
    summary = {"run": a.run, "tasks": ids, "arms": {}}
    for x in arms:
        rs, g = recs[x], grades[x]
        res = [i for i in ids if g[i].get("resolved")]
        claimed = [i for i in ids if rs[i].get("claimed_done")]
        false_done = [i for i in claimed if not g[i].get("resolved")]
        walls = [rs[i]["wall_s"] for i in ids]
        toks = [rs[i].get("tokens_total") or 0 for i in ids]
        cost = [rs[i].get("cost_equiv_usd") or 0 for i in ids]
        runs = [rs[i].get("test_runs", {}).get("count", 0) for i in ids]
        summary["arms"][x] = {
            "name": NAMES[x], "tasks": len(ids), "resolved": len(res), "claimed_done": len(claimed),
            "false_done": len(false_done), "false_done_ids": false_done, "resolved_ids": res,
            "said_not_done_but_resolved": [i for i in res if i not in claimed],
            "false_done_rate_of_claims": (len(false_done) / len(claimed)) if claimed else None,
            "wall_s_median": statistics.median(walls) if walls else None, "wall_s_mean": statistics.mean(walls) if walls else None,
            "wall_s_total": sum(walls), "tokens_total": sum(toks), "tokens_mean": statistics.mean(toks) if toks else None,
            "cost_equiv_usd_total": round(sum(cost), 2),
            "cost_equiv_per_resolved": round(sum(cost) / len(res), 2) if res else None,
            "test_runs_total": sum(runs),
        }
        if x in ("B", "B2"):
            ws = [w for i in ids for w in rs[i].get("workers", [])]
            fin = [w for w in ws if w.get("state") in ("VERIFIED", "FAILED")]
            summary["arms"][x]["workers"] = {
                "finished": len(fin),
                "said_done": sum(1 for w in fin if w.get("claim_line") is True),
                "said_done_engine_rejected": sum(1 for w in fin if w.get("claim_line") is True and w.get("state") == "FAILED"),
                "said_not_done_engine_verified": sum(1 for w in fin if w.get("claim_line") is False and w.get("state") == "VERIFIED"),
                "stopped_by_winner": sum(1 for w in ws if w.get("state") == "stopped"),
            }
    pairs = {}
    for p, q in (("A", "B"), ("A2", "B2"), ("A", "A2"), ("B", "B2")):
        if p in arms and q in arms:
            rp = {i for i in ids if grades[p][i].get("resolved")}
            rq = {i for i in ids if grades[q][i].get("resolved")}
            pairs[f"{p}-{q}"] = {"both": sorted(rp & rq), f"{p}_only": sorted(rp - rq), f"{q}_only": sorted(rq - rp)}
    held = {}
    for b in ("B", "B2"):
        if b in arms:
            gu = grades[f"{b}-unverified"]
            h = [i for i in ids if not recs[b][i].get("claimed_done")]
            held[b] = {"tasks": h, "unverified_attempt_resolved": [i for i in h if gu.get(i, {}).get("resolved")]}
    summary.update(pairs=pairs, gate_held_back=held, gold_resolved=[i for i in ids if grades["gold"].get(i, {}).get("resolved")])
    (root / "summary.json").write_text(json.dumps(summary, indent=1), encoding="utf-8")

    S = summary["arms"]
    L = [f"# SWE-bench Verified subset, run `{a.run}`", ""]
    L.append(f"{len(ids)} tasks, graded by the official harness. Gold patch resolves {len(summary['gold_resolved'])} of {len(ids)} in this environment.")
    L.append("")
    L.append("| Metric | " + " | ".join(f"{x}: {S[x]['name']}" for x in arms) + " |")
    L.append("| --- |" + " --- |" * len(arms))
    row = lambda name, f: L.append(f"| {name} | " + " | ".join(f(S[x]) for x in arms) + " |")
    row("Resolved (hidden tests pass)", lambda s: f"{s['resolved']}/{s['tasks']} ({pct(s['resolved'], s['tasks'])})")
    row("Said done", lambda s: f"{s['claimed_done']}")
    row("False done: said done, hidden tests fail", lambda s: f"{s['false_done']} of {s['claimed_done']} ({pct(s['false_done'], s['claimed_done'])})")
    row("Wall time per task, median", lambda s: f"{s['wall_s_median'] or 0:.0f} s")
    row("Wall time, all tasks", lambda s: f"{s['wall_s_total'] / 60:.0f} min")
    row("Tokens, all tasks", lambda s: f"{s['tokens_total'] / 1e6:.2f} M")
    row("Cost-equivalent, all tasks", lambda s: f"${s['cost_equiv_usd_total']:.2f}")
    row("Cost-equivalent per resolved task", lambda s: f"${s['cost_equiv_per_resolved'] or 0:.2f}")
    row("Test runs", lambda s: f"{s['test_runs_total']}")
    L.append("")
    for k, v in pairs.items():
        L.append(f"- {k}: " + "; ".join(f"{kk} {len(vv)}" + (f" {vv}" if vv and kk != "both" else "") for kk, vv in v.items()))
    for b in ("B", "B2"):
        if b in arms:
            w = S[b]["workers"]
            L.append(f"- {b} workers: {w['finished']} finished, {w['said_done']} said DONE, the engine rejected {w['said_done_engine_rejected']} of those; "
                     f"{w['said_not_done_engine_verified']} said NOT DONE but verified; {w['stopped_by_winner']} stopped when another worker won.")
    for b, v in held.items():
        L.append(f"- {b} handed back nothing on {len(v['tasks'])} task(s); throng's unverified attempt would have resolved {len(v['unverified_attempt_resolved'])} of them {v['unverified_attempt_resolved']}.")
    L.append("")
    L.append("| Task | " + " | ".join(f"{x} done / resolved / s / tokens" for x in arms) + " |")
    L.append("| --- |" + " --- |" * len(arms))
    for i in ids:
        cells = []
        for x in arms:
            r, g = recs[x][i], grades[x][i]
            cells.append(f"{'Y' if r.get('claimed_done') else 'n'} / {'Y' if g.get('resolved') else 'n'} / {r.get('wall_s', 0):.0f} / {(r.get('tokens_total') or 0) / 1e3:.0f}k")
        L.append(f"| {i} | " + " | ".join(cells) + " |")
    (root / "summary.md").write_text("\n".join(L) + "\n", encoding="utf-8")
    print("\n".join(L))
    return 0


if __name__ == "__main__":
    sys.exit(main())
