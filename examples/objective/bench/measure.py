"""Prints {"value": ...} for one metric: `speedup` or `correct`. Usage: measure.py speedup|correct"""
import json, os, random, sys, time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import reference, sort

rng = random.Random(1234)
DATA = [[rng.randrange(10**6) for _ in range(n)] for n in (0, 1, 2, 50, 1000, 3000)]


def best_time(fn):
    best = float("inf")
    for _ in range(3):
        t = time.perf_counter()
        for xs in DATA:
            fn(list(xs))
        best = min(best, time.perf_counter() - t)
    return best


which = sys.argv[1] if len(sys.argv) > 1 else "speedup"
if which == "correct":
    ok = all(sort.sort(list(xs)) == reference.sort(list(xs)) for xs in DATA)
    print(json.dumps({"value": 1.0 if ok else 0.0}))
else:
    print(json.dumps({"value": round(best_time(reference.sort) / best_time(sort.sort), 3)}))
