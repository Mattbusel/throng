"""Regenerate suite/tasks.jsonl. Public data: 14 noise-free points per task."""
import json, os, sys
sys.dont_write_bytecode = True
here = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(here, "suite"))
import feynman

with open(os.path.join(here, "suite", "tasks.jsonl"), "w", encoding="utf-8", newline="\n") as f:
    for tid, spec, formula in feynman.EQS:
        names = [v for v, _, _ in spec]
        pts = [[float("%.6g" % x) for x in p] for p in feynman.points(spec, formula, 14, "public-" + tid)]
        # Re-evaluate on the rounded inputs so the data is exactly consistent.
        fn = feynman.func(formula, names)
        pts = [p[:-1] + [float("%.9g" % fn(*p[:-1]))] for p in pts]
        table = "\n".join(", ".join("%s" % x for x in p) for p in pts)
        prompt = ("Symbolic regression. Find a closed-form formula for y as a function of %s from these noise-free data points "
                  "(columns: %s, y):\n%s" % (", ".join(names), ", ".join(names), table))
        f.write(json.dumps({"id": tid, "prompt": prompt, "public_tests": {"vars": names, "points": pts}}) + "\n")
