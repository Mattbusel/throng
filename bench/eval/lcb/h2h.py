"""Head-to-head table over separate `throng eval run` folders on the same suite.

Usage: python h2h.py <label>=<out_dir>[+<out_dir>...] ... (the first is the reference for paired rows)
Reads each folder's results.jsonl (trial 0). False done = answered and the hidden tests fail.
"""
import json, math, sys


def rows(dirs):
    out = {}
    for d in dirs.split("+"):
        out.update(rows1(d))
    return out


def rows1(d):
    out = {}
    for line in open(f"{d}/results.jsonl", encoding="utf-8"):
        r = json.loads(line)
        if r["trial"] == 0:
            out[r["task"]] = r["metrics"]
    return out


def sign_p(w, l):
    n = w + l
    if n == 0:
        return 1.0
    k = min(w, l)
    return min(1.0, 2 * sum(math.comb(n, i) for i in range(k + 1)) / 2 ** n)


arms = [a.split("=", 1) for a in sys.argv[1:]]
data = {lab: rows(d) for lab, d in arms}
print("| arm | n | pass | answered | false done (of answered) | $/task | $/pass | p50 s |")
print("|---|---|---|---|---|---|---|---|")
for lab, m in data.items():
    v = list(m.values())
    n = len(v)
    p = sum(x["pass"] for x in v)
    a = sum(x.get("answered", 0) for x in v)
    fd = sum(1 for x in v if x.get("answered", 0) and not x["pass"])
    cost = sum(x["cost_usd"] for x in v)
    lat = sorted(x["latency_s"] for x in v)
    print(f"| {lab} | {n} | {p} ({100*p/n:.1f}%) | {a} | {fd}/{a} ({100*fd/max(a,1):.1f}%) | {cost/n:.4f} | {cost/max(p,1):.4f} | {lat[(n-1)//2]:.0f} |")
ref, rm = arms[0][0], data[arms[0][0]]
print(f"\nPaired against {ref} (tasks both have):\n")
print("| arm | tasks | pass ref/arm | wins/losses | sign p | false done ref/arm | $ ref/arm |")
print("|---|---|---|---|---|---|---|")
for lab, m in list(data.items())[1:]:
    ks = sorted(set(rm) & set(m))
    w = sum(1 for k in ks if m[k]["pass"] > rm[k]["pass"])
    l = sum(1 for k in ks if m[k]["pass"] < rm[k]["pass"])
    fr = sum(1 for k in ks if rm[k].get("answered", 0) and not rm[k]["pass"])
    fa = sum(1 for k in ks if m[k].get("answered", 0) and not m[k]["pass"])
    cr = sum(rm[k]["cost_usd"] for k in ks)
    ca = sum(m[k]["cost_usd"] for k in ks)
    print(f"| {lab} | {len(ks)} | {sum(rm[k]['pass'] for k in ks)}/{sum(m[k]['pass'] for k in ks)} | {w}/{l} | {sign_p(w, l):.4f} | {fr}/{fa} | {cr:.4f}/{ca:.4f} |")
