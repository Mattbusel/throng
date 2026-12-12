# The ring loading problem, m = 15

Objective: **maximize** the score printed by the evaluator (`--direction max`).

## What your program must provide

`search_for_best_vectors(m)` returning m pairs (u_i, v_i) with u_i + v_i <= 1.

It is run by `evaluator.py` in a child process with a 300 s time limit, so keep any internal search budget well below that. These scoring functions and `np` are already in its globals.

## Prompt from the AlphaEvolve notebook (verbatim; its time budgets and helper names are the original experiment's)

**Prompt used**

Act as an expert in optimization and algorithm design. Your task is to solve the following problem:

Given an integer m, find two lists of non-negative floats, u = [u_1, ..., u_m] and v = [v_1, ..., v_m], that satisfy the condition u_i + v_i <= 1 for all i. The goal is to find the lists (u, v) that maximize a value alpha.

This alpha is defined as the smallest value for which there exists a sequence z = [z_1, ..., z_m], where each z_i is chosen to be either v_i or -u_i, such that the following inequality holds for all k from 1 to m-1:

|sum(z_i for i=1 to k) - sum(z_i for i=k+1 to m)| <= alpha

You need to write a search function that takes an integer m and searches for the best lists u and v of that length. The construction you should return is a list of tuples [(u_1, v_1), (u_2, v_2), ..., (u_m, v_m)].

Your solution will be evaluated by the following scoring function, which you have access to and can call as many times as you want. The function calculates a smooth version of alpha, which you should aim to maximize.

```
def get_score(params: list[tuple[float, float]], m: int) -> float:
    """Calculates the score for a given set of (u, v) vector parameters."""
    if not isinstance(params, list) or len(params) != m:
        return -1.0

u, v = [], []
for item in params:
    ui, vi = abs(item[0]), abs(item[1])
    s = ui + vi
    if s > 1.0:
        ui /= s
        vi /= s
    u.append(ui)
    v.append(vi)

try:
    # This external function computes the score (smooth_alpha).
    exact_alpha = compute_alpha_exact(u, v)
    return exact_alpha
except (ValueError, OverflowError):
    return -1.0
```

You do not need to implement the get_score or the compute_alpha_exact functions, they are already present in the codebase, you have access to them. Your task is to implement the search function search_for_best_vectors(m). It has 2000 seconds to run. If it hasn't returned after that time, it will be terminated.

You can access the previously found best constructions through the best_vectors_10 global variable (where the 10 should be replaced by your m).

Big important hint: if your score is between 0.999 and 1.000, or between 1.099 and 1.100, it might be that you are stuck in a big local optima! Scores higher than 1.101 are easily possible, so try your best to get out of that local optimum. It is believed that the optimal score that can be achieved is 1.1111 (which is 10/9), try to aim for that if you can!

Good luck!

---
Source: B. Georgiev, J. Gómez-Serrano, T. Tao, A. Z. Wagner, *Mathematical exploration and discovery at scale*, arXiv:2511.02864; https://github.com/google-deepmind/alphaevolve_repository_of_problems, commit 8f447457957deac61e28bf1676746f0753b3b2f8, `experiments/ring_loading_problem` (Apache-2.0).
