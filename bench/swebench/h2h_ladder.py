"""Head-to-head over SWE-bench trial runs: Claude Code + sonnet (A), Claude Code + haiku (AH), throng ladder (L)
and, when present, the ladder with the independent verifier (LV).

python bench/swebench/h2h_ladder.py <run> [<run> ...]     e.g. swebench-indep-1214/t1 swebench-indep-1214/t2
Per arm over every (trial, task) graded in all arms: resolved, said done, false done (said done and not
resolved), cost-equivalent (tokens x list price), $ per resolved task; paired wins and losses; for LV, what the
independent verifier did.
"""
import json
import sys
from pathlib import Path

R = Path(__file__).resolve().parent.parent / "results"
ALL = [("A", "Claude Code + sonnet"), ("AH", "Claude Code + haiku"), ("L", "throng ladder (haiku, then sonnet; proof gate)"),
       ("LV", "throng ladder + independent verifier (sonnet writes acceptance tests)")]


def load(run, arm):
    g = R / run / "grades" / f"{arm}.json"
    grades = json.loads(g.read_text(encoding="utf-8")) if g.exists() else {}
    out = {}
    for iid, gr in grades.items():
        rec = R / run / arm / iid / "record.json"
        if rec.exists():
            r = json.loads(rec.read_text(encoding="utf-8"))
            out[iid] = (bool(gr.get("resolved")), bool(r.get("claimed_done")), float(r.get("cost_equiv_usd") or 0), r)
    return out


runs = sys.argv[1:]
arms = [(a, n) for a, n in ALL if any((R / run / "grades" / f"{a}.json").exists() for run in runs)]
data = {a: {} for a, _ in arms}
for run in runs:
    per = {a: load(run, a) for a, _ in arms}
    common = set.intersection(*(set(v) for v in per.values()))
    for a in per:
        for iid in common:
            data[a][(run, iid)] = per[a][iid]
n_pairs = len(next(iter(data.values())))
print(f"Runs {', '.join(runs)}; {n_pairs} (trial, task) pairs graded in every arm.\n")
print("| arm | resolved | said done | false done | false-done rate | cost-equivalent | $ per resolved |")
print("|---|---|---|---|---|---|---|")
for a, name in arms:
    v = list(data[a].values())
    n = len(v)
    res = sum(x[0] for x in v)
    done = sum(x[1] for x in v)
    fd = sum(1 for x in v if x[1] and not x[0])
    cost = sum(x[2] for x in v)
    rate = f"{100 * fd / done:.0f}%" if done else "-"
    print(f"| {name} | {res}/{n} | {done} | {fd}/{done} | {rate} | ${cost:.2f} | {('$%.3f' % (cost / res)) if res else '-'} |")
print()
for ref in ("A", "AH", "L"):
    for a, name in arms:
        if a == ref or a not in ("L", "LV") or (ref == "L" and a == "L"):
            continue
        w = sum(1 for k in data[ref] if data[a][k][0] and not data[ref][k][0])
        l = sum(1 for k in data[ref] if data[ref][k][0] and not data[a][k][0])
        print(f"- {a} vs {ref}: {w} wins, {l} losses on resolved.")
if "LV" in data:
    recs = [x[3] for x in data["LV"].values()]
    acc = [r.get("acceptance") or {} for r in recs]
    active = sum(1 for x in acc if x.get("active"))
    rej = sum(x.get("rejected", 0) for x in acc)
    ok = sum(x.get("accepted", 0) for x in acc)
    print(f"\nIndependent verifier: tests used as a gate on {active}/{len(acc)} runs; it rejected {rej} worker result(s) "
          f"that passed their own proof check and accepted {ok}.")
    # Rejections that were right: the ladder (same first rung) handed back a change that failed the hidden tests.
    notes = {}
    for x in acc:
        if not x.get("active"):
            k = x.get("note") or "verifier did not finish"
            notes[k.split(" (")[0]] = notes.get(k.split(" (")[0], 0) + 1
    for k, c in sorted(notes.items(), key=lambda t: -t[1]):
        print(f"- gate off ({c}): {k}")
