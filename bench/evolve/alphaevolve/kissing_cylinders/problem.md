# Pairwise touching unit cylinders, 7

Objective: **maximize** the score printed by the evaluator (`--direction max`).

## What your program must provide

`evolve_me(num_cylinders)` returning a list of (point on axis, unit direction) pairs.

It is run by `evaluator.py` in a child process with a 120 s time limit, so keep any internal search budget well below that. These scoring functions and `np` are already in its globals.

## Prompt from the AlphaEvolve notebook (verbatim; its time budgets and helper names are the original experiment's)

**Prompt used** (for the unit cylinder case)

Act as an expert in optimization and 3D geometry.
Your goal is to find the best possible arrangement for num_cylinders mutually tangent unit-radius cylinders in 3D space.
You need to produce the Python code for a search function. This function must:
Search for an optimal list of num_cylinders cylinder configurations.
Each cylinder is defined by a pair (P, v):
P: a 3D np.array representing the point on the cylinder's axis closest to the origin.
v: a 3D np.array representing the unit direction vector of the cylinder's axis.
Aim to maximize a score. The score is S = -sum_ij (d_ij - 2.0)^2 for all unique pairs of cylinders (i,j), where d_ij is the shortest distance between the axes of cylinder i and cylinder j. A perfect score is 0 (all cylinders perfectly tangent).
Use the provided calculate_arrangement_score_numba(arrangement, target_dist=2.0) function to evaluate the score of any given arrangement. You do not need to implement this scoring function.
Return the best list of num_cylinders (P,v) tuples it finds. The function will have a 1000-second time limit to run. Failure to return within this time will result in its output being disregarded (equivalent to a very poor score).
Good luck!

---
Source: B. Georgiev, J. Gómez-Serrano, T. Tao, A. Z. Wagner, *Mathematical exploration and discovery at scale*, arXiv:2511.02864; https://github.com/google-deepmind/alphaevolve_repository_of_problems, commit 8f447457957deac61e28bf1676746f0753b3b2f8, `experiments/kissing_cylinders` (Apache-2.0).
