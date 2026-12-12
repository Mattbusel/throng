# Difference bases: minimize |B|^2 / v

Objective: **minimize** the score printed by the evaluator (`--direction min`).

## What your program must provide

`search_for_best_basis()` returning a list of non-negative integers B. Score = |B|^2 / v where {1..v} are all differences of B (the notebook's data cell reports this positive value). `combine_A_B` and `get_score` are available.

It is run by `evaluator.py` in a child process with a 120 s time limit, so keep any internal search budget well below that. These scoring functions and `np` are already in its globals.

## Prompt from the AlphaEvolve notebook (verbatim; its time budgets and helper names are the original experiment's)

**Prompt used**

Problem: Finding Optimal Difference Bases for Integer Intervals

This task is about finding a small set of non-negative integers $B$ such that its set of differences $B-B = (b_1 - b_2 \mid b_1, b_2 \in B )$ covers all integers in the interval $[0, k]$ for a large integer $k \ge 1$. Such a set $B$ is called a difference basis for $[0, k]$. Let $\Delta[k]$ denote the size of the smallest such set $B$. We are interested in the quantity $\eth[k]^2 = (\Delta[k])^2 / k$. The goal is to find a set $B$ that leads to a small value of $\eth[k]^2$. This is equivalent to maximizing the score $-(\Delta[k])^2 / k$.

Your task is to implement a Python function `search_for_best_basis() -> List[int]`.
This function should search for a list of candidate integers `B_candidate_list`.
The elements of `B_candidate_list` should be non-negative integers.

The quality of `B_candidate_list` is determined by the following scoring mechanism, implemented in a function `get_score(B_candidate_list: List[int]) -> float` which you will have access to:

```
def get_score(combined_set):
    differences = set()
    for i in range(len(combined_set)):
        for j in range(i + 1, len(combined_set)):
            diff = combined_set[j] - combined_set[i]
            differences.add(diff)
    max_achieved_diff = 0
    if differences:
        max_achieved_diff = max(differences)
    for v_val in range(1, max_achieved_diff + 2):
        if v_val not in differences:
            #print("First integer NOT representable as a difference: v_val")
            if v_val == 1:
                return -100
            return -len(combined_set)**2 / (v_val - 1)
```

You want the score returned by `get_score` to be as high (i.e., as close to 0) as possible.

You should try ideas such as Singer difference sets, Leech and Golay codes, etc.

One good way to construct such sets is to combine difference bases (sets such that the differences contain every number from 0 to some n) with cyclic difference sets (sets such that the differences contain every number modulo m for some m). One can combine such sets with the Leech construction:

```
def combine_A_B(A_set, B_set, m_modulus_for_B):
    """
    Combines A and B using L = [a*m + b].
    m_modulus_for_B is the 'm' used when constructing B.
    """
    L_set = set()
    for a_val in A_set:
        for b_val in B_set:
            L_set.add(a_val * m_modulus_for_B + b_val)
    sorted_L = sorted(list(L_set))
    return sorted_L
```

This is typically going to result in a good construction.

Your task is to write a search function called search_for_best_basis() that runs for at most 20000 seconds, and then returns the best construction it has found. The search function can evaluate as many constructions it wants (with the globally available get_score() function) within the 20000s time frame.

You can access the best construction we have found so far through the best_B_prev global variable.

---
Source: B. Georgiev, J. Gómez-Serrano, T. Tao, A. Z. Wagner, *Mathematical exploration and discovery at scale*, arXiv:2511.02864; https://github.com/google-deepmind/alphaevolve_repository_of_problems, commit 8f447457957deac61e28bf1676746f0753b3b2f8, `experiments/difference_bases` (Apache-2.0).
