"""Circle packing seed: pack n circles in the unit square, maximizing the sum of radii.

Usage: python program.py N      (default N = 26)
Prints the circles as JSON: [[x, y, r], ...]. Python 3 standard library only.
"""
import json
import math
import sys

# Number of circles on the inner ring; the rest go on the outer ring.
INNER = 8
INNER_RADIUS = 0.28
OUTER_RADIUS = 0.42


def layout(n):
    """Centers: one in the middle, INNER on an inner ring, the rest on an outer ring."""
    pts = [(0.5, 0.5)]
    inner = max(0, min(INNER, n - 1))
    outer = n - 1 - inner
    for k in range(inner):
        a = 2 * math.pi * k / inner
        pts.append((0.5 + INNER_RADIUS * math.cos(a), 0.5 + INNER_RADIUS * math.sin(a)))
    for k in range(outer):
        a = 2 * math.pi * k / outer + 0.2
        pts.append((0.5 + OUTER_RADIUS * math.cos(a), 0.5 + OUTER_RADIUS * math.sin(a)))
    return pts[:n]


def radii(pts):
    """Largest radii that are certainly valid: wall distance, and half the nearest neighbour."""
    out = []
    for i, (x, y) in enumerate(pts):
        r = min(x, y, 1 - x, 1 - y)
        for j, (u, v) in enumerate(pts):
            if i != j:
                r = min(r, math.hypot(x - u, y - v) / 2)
        out.append(max(r - 1e-12, 0.0))
    return out


def main():
    n = int(sys.argv[1]) if len(sys.argv) > 1 else 26
    pts = layout(n)
    rs = radii(pts)
    print(json.dumps([[x, y, r] for (x, y), r in zip(pts, rs)]))


if __name__ == "__main__":
    main()
