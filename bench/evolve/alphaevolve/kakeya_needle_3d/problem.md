# 3D Kakeya problem

Objective: **minimize** the score printed by the evaluator (`--direction min`).

## What your program must provide

`get_positions(cap_n)` returning [x, y], two arrays of cap_n^2 prism positions. Score = volume of the union (Monte Carlo, fixed key).

It is run by `evaluator.py` in a child process with a 600 s time limit, so keep any internal search budget well below that. These scoring functions and `np` are already in its globals.

## Prompt from the AlphaEvolve notebook (verbatim; its time budgets and helper names are the original experiment's)

**Prompt for search setup**

---
Source: B. Georgiev, J. Gómez-Serrano, T. Tao, A. Z. Wagner, *Mathematical exploration and discovery at scale*, arXiv:2511.02864; https://github.com/google-deepmind/alphaevolve_repository_of_problems, commit 8f447457957deac61e28bf1676746f0753b3b2f8, `experiments/kakeya_needle_3d` (Apache-2.0).
