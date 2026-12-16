"""Summarize benchmark results: python report.py results/<name>.jsonl [more.jsonl ...]"""

import json
import sys
from collections import defaultdict

rows = []
for p in sys.argv[1:]:
    for l in open(p, encoding="utf-8"):
        if l.strip():
            rows.append(json.loads(l))

arms = sorted({r["arm"] for r in rows}, key=lambda a: ("ABCD".find(a[0]), a))
tasks = sorted({r["task"] for r in rows})


def frac(r):
    n = (r.get("hidden_passed") or 0) + (r.get("hidden_failed") or 0)
    return (r.get("hidden_passed") or 0) / n if n else 0.0


by = defaultdict(list)
for r in rows:
    by[r["arm"]].append(r)

print("## Verified outcome completion (held-out tests, independent verifier)\n")
print("| arm | runs | resolved | rate | mean hidden-test pass | tokens/run | $/run | $ per success | tokens per success | wall s/run |")
print("|---|---|---|---|---|---|---|---|---|---|")
for a in arms:
    rs = by[a]
    k = sum(1 for r in rs if r.get("resolved"))
    tok = sum(r.get("tokens") or 0 for r in rs)
    usd = sum(r.get("usd") or 0 for r in rs)
    sec = sum(r.get("seconds") or 0 for r in rs)
    n = len(rs)
    print(f"| {a} | {n} | {k} | {k / n:.0%} | {sum(frac(r) for r in rs) / n:.1%} | {tok / n:,.0f} | {usd / n:.4f} | {(usd / k) if k else float('nan'):.4f} | {(tok / k) if k else float('nan'):,.0f} | {sec / n:.0f} |")

print("\n## Per task (resolved trials / trials; mean hidden pass)\n")
print("| task | category | " + " | ".join(arms) + " |")
print("|---|---|" + "---|" * len(arms))
for t in tasks:
    cat = next(r["category"] for r in rows if r["task"] == t)
    cells = []
    for a in arms:
        rs = [r for r in rows if r["task"] == t and r["arm"] == a]
        if not rs:
            cells.append("-")
            continue
        k = sum(1 for r in rs if r.get("resolved"))
        cells.append(f"{k}/{len(rs)} ({sum(frac(r) for r in rs) / len(rs):.0%})")
    print(f"| {t} | {cat} | " + " | ".join(cells) + " |")

# Objectives conventional arms failed: no B or C trial resolved them.
failed = [t for t in tasks if not any(r.get("resolved") for r in rows if r["task"] == t and r["arm"] in ("B", "C"))]
print(f"\n## Objectives no conventional agent or swarm run resolved ({len(failed)}): {', '.join(failed) or 'none'}\n")
for a in arms:
    rs = [r for r in rows if r["task"] in failed and r["arm"] == a]
    if rs:
        k = sum(1 for r in rs if r.get("resolved"))
        print(f"- {a}: {k}/{len(rs)} resolved, mean hidden pass {sum(frac(r) for r in rs) / len(rs):.1%}")

print("\n## Changing conditions (Converger sees the change mid-run; others start after it)\n")
for a in arms:
    rs = [r for r in rows if r["category"] == "changing_conditions" and r["arm"] == a]
    if rs:
        k = sum(1 for r in rs if r.get("resolved"))
        print(f"- {a}: {k}/{len(rs)} resolved, mean hidden pass {sum(frac(r) for r in rs) / len(rs):.1%}")

print("\n## Converger internals\n")
for a in arms:
    rs = [r for r in by[a] if r.get("prediction_accuracy")]
    if not rs:
        continue
    right = sum(r["prediction_accuracy"][0] for r in rs)
    scored = sum(r["prediction_accuracy"][1] for r in rs)
    refuted = sum(r.get("variables_refuted") or 0 for r in rs)
    drifts = sum(r.get("drifts") or 0 for r in rs)
    stops = defaultdict(int)
    for r in rs:
        stops[(r.get("stop") or "?").split(":")[0]] += 1
    print(f"- {a}: causal prediction accuracy {right}/{scored} ({(right / scored) if scored else 0:.0%}), variables refuted {refuted}, drifts detected {drifts}, stops {dict(stops)}")
