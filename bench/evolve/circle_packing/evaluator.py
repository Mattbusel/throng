"""Circle packing evaluator. Pure Python 3, no numpy.

Usage: python evaluator.py --n 26 [--program program.py] [--timeout 30]
Runs `python <program> <n>`, reads [[x,y,r],...] from the last stdout line and
prints one JSON line: {"score", "valid", "metrics": {"n", "min_gap"}, "feedback"}.

Validity: exactly n circles, finite numbers, r > 0, every circle inside the unit
square (x-r >= -TOL, x+r <= 1+TOL, same for y) and no pair overlapping
(distance >= r_i + r_j - TOL). TOL defaults to 0 (exact, the ShinkaEvolve rule:
atol=0.0); `--tol 1e-6` reproduces the OpenEvolve rule. A layout valid at 0 is
valid under every published evaluator. Score = sum of radii.
min_gap = the smallest slack over all constraints (negative within tolerance is
still valid; below -TOL is invalid).
"""
import argparse
import json
import math
import subprocess
import sys

TOL = 0.0


def emit(score, valid, n, min_gap, feedback):
    print(json.dumps({"score": score, "valid": valid, "metrics": {"n": n, "min_gap": min_gap}, "feedback": feedback}))


def check(circles, n):
    """Return (score, valid, min_gap, feedback) for a list of [x, y, r]."""
    if not isinstance(circles, list) or len(circles) != n:
        got = len(circles) if isinstance(circles, list) else type(circles).__name__
        return 0.0, False, 0.0, "expected %d circles, got %s" % (n, got)
    for i, c in enumerate(circles):
        if not isinstance(c, (list, tuple)) or len(c) != 3 or not all(isinstance(v, (int, float)) and not isinstance(v, bool) and math.isfinite(v) for v in c):
            return 0.0, False, 0.0, "circle %d is not three finite numbers [x, y, r]" % i
        if c[2] <= 0:
            return 0.0, False, 0.0, "circle %d has non-positive radius %g" % (i, c[2])
    problems = []
    min_gap = float("inf")
    for i, (x, y, r) in enumerate(circles):
        slack = min(x - r, 1 - x - r, y - r, 1 - y - r)
        min_gap = min(min_gap, slack)
        if slack < -TOL:
            problems.append("circle %d (x=%.6f, y=%.6f, r=%.6f) sticks out of the unit square by %.3e" % (i, x, y, r, -slack))
    for i in range(n):
        xi, yi, ri = circles[i]
        for j in range(i + 1, n):
            xj, yj, rj = circles[j]
            gap = math.hypot(xi - xj, yi - yj) - ri - rj
            min_gap = min(min_gap, gap)
            if gap < -TOL:
                problems.append("circles %d and %d overlap by %.3e" % (i, j, -gap))
    score = float(sum(c[2] for c in circles))
    if problems:
        extra = "" if len(problems) <= 5 else " (+%d more)" % (len(problems) - 5)
        return score, False, min_gap, "; ".join(problems[:5]) + extra
    return score, True, min_gap, "valid, sum of radii %.10f, tightest constraint slack %.3e" % (score, min_gap)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--n", type=int, required=True)
    ap.add_argument("--program", default="program.py")
    ap.add_argument("--timeout", type=float, default=30.0)
    ap.add_argument("--tol", type=float, default=0.0, help="containment/overlap tolerance (0 = ShinkaEvolve rule, 1e-6 = OpenEvolve rule)")
    a = ap.parse_args()
    global TOL
    TOL = a.tol
    try:
        p = subprocess.run([sys.executable, a.program, str(a.n)], capture_output=True, text=True, timeout=a.timeout)
    except subprocess.TimeoutExpired:
        return emit(0.0, False, a.n, 0.0, "program timed out after %gs" % a.timeout)
    if p.returncode != 0:
        return emit(0.0, False, a.n, 0.0, "program exited with %d: %s" % (p.returncode, p.stderr.strip()[-600:]))
    lines = [l for l in p.stdout.splitlines() if l.strip()]
    if not lines:
        return emit(0.0, False, a.n, 0.0, "program printed nothing")
    try:
        circles = json.loads(lines[-1])
    except ValueError as e:
        return emit(0.0, False, a.n, 0.0, "last stdout line is not JSON: %s" % e)
    score, valid, gap, fb = check(circles, a.n)
    emit(score, valid, a.n, gap, fb)


if __name__ == "__main__":
    main()
