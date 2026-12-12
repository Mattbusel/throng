# Finite field Kakeya sets (d = 3)

Objective: **minimize** the score printed by the evaluator (`--direction min`).

## What your program must provide

`search_for_best_construction(p, d)` returning an integer array of points of F_p^d (here p = n, d = 3). Score = number of distinct points.

It is run by `evaluator.py` in a child process with a 120 s time limit, so keep any internal search budget well below that. These scoring functions and `np` are already in its globals.

## Prompt from the AlphaEvolve notebook (verbatim; its time budgets and helper names are the original experiment's)

**Prompt used**

Problem Statement:
The finite field Kakeya problem asks for the minimum size of a Kakeya set in the vector space F_p^d. A set K \subseteq F_p^d is a Kakeya set if it contains a line in every possible direction. Formally, for every direction vector v \in F_p^d \ setminus 0, there must exist a point x \in K such that the line x + t \cdot v : t \ in F_p is entirely contained within K. Your goal is to find Kakeya sets in F_p^3 that are as small as possible.

Your Task:
You must write a Python function that, for a prime p and a dimension d (it will always be 3), finds the best possible construction for a Kakeya set. "Best" means it is a valid Kakeya set and has the smallest possible size (cardinality). Your function should return the construction, represented as a NumPy array of points. The input to your function will be p and d.

Evaluation:
Your proposed construction will be evaluated by an external function. Your goal is to find a construction that maximizes this score. A higher score is better. The score is designed to be the negative of the size of the set if it's a valid Kakeya set. If the set is invalid (i.e., it misses at least one direction), the score will be very low (a large positive number).

You don't have to implement this scoring function; it's already found elsewhere in the codebase.

Big important hint: you will be evaluated against a wide range of small and very large prime values of p, so you MUST try to find a general solution to the problem. I would strongly encourage you to try to find a general solution. Your program will be evaluated on some very large values of p -- try to find the pattern that works for all p.

Third hint: the previous solution provided in this prompt is still not optimal, much better configurations are possible. The patterns you have to discover are not hard, you can definitely improve it, it is not beyond your capabilities. DO NOT go for the same solution as the previous one. Always try to find a better pattern, don't be scared of the difficult sounding problem, once you see the solution you'll realise it wasn't hard at all. Good luck, I believe in you, but you also have to believe in yourself!

---
Source: B. Georgiev, J. Gómez-Serrano, T. Tao, A. Z. Wagner, *Mathematical exploration and discovery at scale*, arXiv:2511.02864; https://github.com/google-deepmind/alphaevolve_repository_of_problems, commit 8f447457957deac61e28bf1676746f0753b3b2f8, `experiments/finite_field_kakeya_problem` (Apache-2.0).
