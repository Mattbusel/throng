"""Summarize a run: python bench/swebench/report.py --run v1   -> bench/results/<run>/summary.md, summary.json"""
from __future__ import annotations

import argparse
import json
import statistics
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from common import RESULTS, task_ids  # noqa: E402

NAMES = {"A": "Claude Code alone", "B": "throng fan-out x3 + engine gate"}


def load(path: Path) -> dict:
    return json.loads(path.read_text(encoding="utf-8")) if path.exists() else {}


def pct(n: int, d: int) -> str:
    return f"{100 * n / d:.0f}%" if d else "n/a"


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--run", required=True)
    a = ap.parse_args()
    root = RESULTS / a.run
    grades = {arm: load(root / "grades" / f"{arm}.json") for arm in ("A", "B", "gold", "B-unverified")}
    ids = [i for i in task_ids() if (root / "A" / i / "record.json").exists() or (root / "B" / i / "record.json").exists()]
    recs = {arm: {i: load(root / arm / i / "record.json") for i in ids} for arm in ("A", "B")}
    summary = {"run": a.run, "tasks": ids, "arms": {}}
    for arm in ("A", "B"):
        rs = {i: r for i, r in recs[arm].items() if r}
        done = [i for i in rs if i in grades[arm]]
        n = len(done)
        res = [i for i in done if grades[arm][i].get("resolved")]
        claimed = [i for i in done if rs[i].get("claimed_done")]
        false_done = [i for i in claimed if not grades[arm][i].get("resolved")]
        walls = [rs[i]["wall_s"] for i in done]
        toks = [rs[i].get("tokens_total") or 0 for i in done]
        cost = [rs[i].get("cost_equiv_usd") or 0 for i in done]
        runs = [rs[i].get("test_runs", {}).get("count", 0) for i in done]
        summary["arms"][arm] = {
            "name": NAMES[arm], "tasks": n, "resolved": len(res), "claimed_done": len(claimed), "false_done": len(false_done),
            "false_done_ids": false_done, "resolved_ids": res,
            "false_done_rate_of_claims": (len(false_done) / len(claimed)) if claimed else None,
            "wall_s_median": statistics.median(walls) if walls else None, "wall_s_mean": statistics.mean(walls) if walls else None,
            "wall_s_total": sum(walls), "tokens_total": sum(toks), "tokens_mean": statistics.mean(toks) if toks else None,
            "cost_equiv_usd_total": round(sum(cost), 2), "cost_equiv_per_resolved": round(sum(cost) / len(res), 2) if res else None,
            "test_runs_total": sum(runs),
        }
    # Paired outcomes.
    both = [i for i in ids if grades["A"].get(i, {}).get("resolved") and grades["B"].get(i, {}).get("resolved")]
    a_only = [i for i in ids if grades["A"].get(i, {}).get("resolved") and not grades["B"].get(i, {}).get("resolved")]
    b_only = [i for i in ids if grades["B"].get(i, {}).get("resolved") and not grades["A"].get(i, {}).get("resolved")]
    held = [i for i in ids if i in grades["B-unverified"]]
    held_correct = [i for i in held if grades["B-unverified"][i].get("resolved")]
    summary.update(paired={"both": both, "A_only": a_only, "B_only": b_only},
                   gate_held_back={"tasks": held, "would_have_resolved": held_correct},
                   gold_resolved=[i for i in ids if grades["gold"].get(i, {}).get("resolved")])
    (root / "summary.json").write_text(json.dumps(summary, indent=1), encoding="utf-8")

    A, B = summary["arms"]["A"], summary["arms"]["B"]
    L = [f"# SWE-bench Verified subset, run `{a.run}`", ""]
    L.append(f"{len(ids)} tasks. Gold patch resolves {len(summary['gold_resolved'])} of {len(ids)} in this environment.")
    L.append("")
    L.append("| Metric | A: Claude Code alone | B: throng (3 workers + gate) |")
    L.append("| --- | --- | --- |")
    L.append(f"| Resolved (hidden tests pass) | {A['resolved']}/{A['tasks']} ({pct(A['resolved'], A['tasks'])}) | {B['resolved']}/{B['tasks']} ({pct(B['resolved'], B['tasks'])}) |")
    L.append(f"| Said done | {A['claimed_done']} | {B['claimed_done']} (engine verified) |")
    L.append(f"| False done (said done, hidden tests fail) | {A['false_done']} of {A['claimed_done']} ({pct(A['false_done'], A['claimed_done'])}) | {B['false_done']} of {B['claimed_done']} ({pct(B['false_done'], B['claimed_done'])}) |")
    L.append(f"| Wall time per task, median | {A['wall_s_median'] or 0:.0f} s | {B['wall_s_median'] or 0:.0f} s |")
    L.append(f"| Wall time, all tasks | {A['wall_s_total'] / 60:.0f} min | {B['wall_s_total'] / 60:.0f} min |")
    L.append(f"| Tokens, all tasks | {A['tokens_total']:,} | {B['tokens_total']:,} |")
    L.append(f"| Cost-equivalent, all tasks (llm-prices list price) | ${A['cost_equiv_usd_total']:.2f} | ${B['cost_equiv_usd_total']:.2f} |")
    L.append(f"| Cost-equivalent per resolved task | ${A['cost_equiv_per_resolved'] or 0:.2f} | ${B['cost_equiv_per_resolved'] or 0:.2f} |")
    L.append(f"| Test runs (swebench-test / engine checks that ran) | {A['test_runs_total']} | {B['test_runs_total']} |")
    L.append("")
    L.append(f"Paired: both resolved {len(both)}, only A {len(a_only)} {a_only}, only B {len(b_only)} {b_only}.")
    L.append(f"Gate held back {len(held)} task(s) (throng returned nothing); {len(held_correct)} of those unverified attempts would have resolved: {held_correct}.")
    L.append("")
    L.append("| Task | A said done | A resolved | A wall s | A tokens | B status | B resolved | B wall s | B tokens | B workers (state, said done) |")
    L.append("| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |")
    for i in ids:
        ra, rb = recs["A"].get(i) or {}, recs["B"].get(i) or {}
        ga, gb = grades["A"].get(i, {}), grades["B"].get(i, {})
        ws = ", ".join(f"{w['agent']}:{w.get('state')}/{w.get('claim_line')}" for w in rb.get("workers", []))
        L.append(f"| {i} | {ra.get('claimed_done')} | {ga.get('resolved')} | {ra.get('wall_s', 0):.0f} | {ra.get('tokens_total', 0):,} | "
                 f"{rb.get('throng_status')} | {gb.get('resolved')} | {rb.get('wall_s', 0):.0f} | {rb.get('tokens_total', 0):,} | {ws} |")
    (root / "summary.md").write_text("\n".join(L) + "\n", encoding="utf-8")
    print("\n".join(L))
    return 0


if __name__ == "__main__":
    sys.exit(main())
