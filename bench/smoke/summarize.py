"""Markdown tables from run_lane.py JSONL: one summary row per label and one row per run.

    python bench/smoke/summarize.py bench/results/lane-pilot-0.6.jsonl
"""

import json, sys
from collections import OrderedDict


def main(path):
    rows = [json.loads(l) for l in open(path, encoding="utf-8") if l.strip()]
    by = OrderedDict()
    for r in rows:
        by.setdefault(r["label"], []).append(r)
    hidden = any("hidden_pass" in r for r in rows)
    head = "| arm | runs | verified fixes | edited | ran check | exit 0 | tests pass after |" + (" hidden check passes | exit 0 with hidden check failing |" if hidden else " exit 0 with tests failing |") + " tokens (total) | tokens / run | list-price $ (total) | wall s (total) | markup leaks |"
    print(head)
    print("|" + "---|" * (head.count("|") - 1))
    for label, rs in by.items():
        n = len(rs)
        tok = sum(r["tokens"] for r in rs)
        cells = [
            label,
            n,
            f"{sum(r['verified_fix'] for r in rs)}/{n}",
            f"{sum(r['edit_made'] for r in rs)}/{n}",
            f"{sum(r['check_ran'] for r in rs)}/{n}",
            f"{sum(r['exit'] == 0 for r in rs)}/{n}",
            f"{sum(r['tests_pass_after'] for r in rs)}/{n}",
        ]
        if hidden:
            cells += [f"{sum(bool(r.get('hidden_pass')) for r in rs)}/{n}", sum(r["false_done"] for r in rs)]
        else:
            cells += [sum(r["false_done"] for r in rs)]
        cells += [f"{tok:,}", f"{tok / n:,.0f}", f"{sum(r['usd_list_equivalent'] for r in rs):.4f}", f"{sum(r['wall_s'] for r in rs):.1f}", sum(r["markup_leaks"] for r in rs)]
        print("| " + " | ".join(str(c) for c in cells) + " |")
    print()
    head = "| arm | fixture | exit | outcome | model (verdict) | edit | check | tests after |" + (" hidden check |" if hidden else "") + " tokens | list-price $ | wall s | leaks |"
    print(head)
    print("|" + "---|" * (head.count("|") - 1))
    for r in rows:
        models = ", ".join(s.get("verdict_model") or s.get("model_arg") or "" for s in r["stages"])
        cells = [r["label"], r["fixture"], r["exit"], r["outcome"], models, "yes" if r["edit_made"] else "no", "yes" if r["check_ran"] else "no", "pass" if r["tests_pass_after"] else "FAIL"]
        if hidden:
            cells.append("pass" if r.get("hidden_pass") else "FAIL")
        cells += [f"{r['tokens']:,}", f"{r['usd_list_equivalent']:.4f}", f"{r['wall_s']:.1f}", r["markup_leaks"]]
        print("| " + " | ".join(str(c) for c in cells) + " |")


if __name__ == "__main__":
    main(sys.argv[1])
