# Circle packing in the unit square

Write a Python 3 program (standard library only) in `program.py` that packs
`n` circles in the unit square [0, 1] x [0, 1] so that the **sum of their radii
is as large as possible**. It is run as `python program.py N` and must print
the circles as a JSON list on its last stdout line: `[[x, y, r], ...]`.

The evaluated sizes are n = 26 and n = 32 (one problem per run).

A packing is valid when:

- it has exactly `n` circles, each three finite numbers with `r > 0`;
- every circle lies inside the square: `x - r >= 0`, `x + r <= 1`,
  and the same for `y`;
- no two circles overlap: `distance(c_i, c_j) >= r_i + r_j`.

Score = sum of radii (higher is better); an invalid packing is rejected. The
program must finish within 30 seconds and may use any deterministic or seeded
optimisation inside it (gradient steps, SLSQP-like penalty methods written by
hand, simulated annealing, ...), but no third-party packages: there is no numpy.

The seed places one circle in the middle and two rings around it, then gives
each circle the largest radius that cannot collide. Known good packings reach
about 2.63 for n = 26 and 2.93 for n = 32, so there is a lot of room: tune the
centres and then solve for the radii (for fixed centres the best radii are a
linear program), or optimise both together with a penalty method.

Feedback from the evaluator names the violated constraints and the slack of the
tightest one (`min_gap`).

The check is exact (tolerance 0, the ShinkaEvolve rule). The evaluator's `--tol 1e-6` reproduces the looser OpenEvolve rule, for comparison only.
