"""Head-to-head over SWE-bench trial runs: Claude Code + haiku (AH), Claude Code + sonnet (A), throng ladder (L).

python bench/swebench/h2h_ladder.py v3t1 v3t2
Per arm over every (trial, task) graded in all three arms: resolved, said done, false done
(said done and not resolved), cost-equivalent (tokens x list price), $ per resolved task.
"""
import json, sys
from pathlib import Path

R = Path(__file__).resolve().parent.parent / "results"
ARMS = [("A", "Claude Code + sonnet"), ("AH", "Claude Code + haiku"), ("L", "throng ladder (haiku, then sonnet; proof gate)")]


def load(run, arm):
    g = R / run / "grades" / f"{arm}.json"
    grades = json.loads(g.read_text(encoding="utf-8")) if g.exists() else {}
    out = {}
    for iid, gr in grades.items():
        rec = R / run / arm / iid / "record.json"
        if rec.exists():
            r = json.loads(rec.read_text(encoding="utf-8"))
            out[iid] = (bool(gr.get("resolved")), bool(r.get("claimed_done")), float(r.get("cost_equiv_usd") or 0))
    return out


runs = sys.argv[1:]
data = {a: {} for a, _ in ARMS}
for run in runs:
    per = {a: load(run, a) for a, _ in ARMS}
    common = set.intersection(*(set(v) for v in per.values()))
    for a in per:
        for iid in common:
            data[a][(run, iid)] = per[a][iid]
print(f"Runs {', '.join(runs)}; {len(data['A'])} (trial, task) pairs graded in every arm.\n")
print("| arm | resolved | said done | false done | cost-equivalent | $ per resolved |")
print("|---|---|---|---|---|---|")
for a, name in ARMS:
    v = list(data[a].values())
    n = len(v)
    res = sum(x[0] for x in v)
    done = sum(x[1] for x in v)
    fd = sum(1 for x in v if x[1] and not x[0])
    cost = sum(x[2] for x in v)
    print(f"| {name} | {res}/{n} | {done} | {fd}/{done} | ${cost:.2f} | {('$%.3f' % (cost / res)) if res else '-'} |")
ref = data["A"]
for a, name in ARMS[1:]:
    w = sum(1 for k in ref if data[a][k][0] and not ref[k][0])
    l = sum(1 for k in ref if ref[k][0] and not data[a][k][0])
    print(f"\n{name} vs Claude Code + sonnet: {w} wins, {l} losses on resolved.", end="")
print()
