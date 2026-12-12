# Finite field Nikodym sets (d = 3)

Objective: **minimize** the score printed by the evaluator (`--direction min`).

## What your program must provide

`search_for_best_construction(p, d)` returning an integer array of points of F_p^d (here p = n, d = 3). Score = number of distinct points.

It is run by `evaluator.py` in a child process with a 120 s time limit, so keep any internal search budget well below that. These scoring functions and `np` are already in its globals.

## Prompt from the AlphaEvolve notebook (verbatim; its time budgets and helper names are the original experiment's)

**Prompt used**

The finite field Nikodym problem asks for the minimum size of a Nikodym set in the vector space F_p^d. Your goal is to find Nikodym sets in F_p^3 that are as small as possible.

A set N subseteq F_p^3 is a Nikodym set if, for every point x in F_p^3, there exists a line l passing through x such that the "punctured line" l setminus x is entirely contained within N. Formally, for every point x in F_p^3, there must exist a direction vector v in F_p^3 setminus 0 such that the set x + (t cdot v) : t in F_p,t neq 0 is a subset of N.

Instead of defining the set of points with a specific mapping, your task is to write a Python function, search_for_best_construction, that directly returns a proposed Nikodym set.

The input to your function will be:

p: The prime number for the finite field F_p. It will always be an odd prime, strictly greater than 20.

d: The dimension of the vector space, which will be fixed at 3.

The function must return:

A NumPy array of shape (k, 3) representing the k points in your proposed Nikodym set N.

How Your Function is Used to Build the Nikodym Set:
Your function directly produces the set N. An external function will then verify if your returned set is a valid Nikodym set by checking the condition for every point x in F_p^3.

Your Goal and Evaluation:
Your goal is to define the set N in such a way that it has the smallest possible size (cardinality) while still being a valid Nikodym set. The size of N is the number of unique points it contains.

Your function will be evaluated based on the negative size of the resulting set N. A smaller set results in a less negative (i.e., higher) score. If your function returns an invalid Nikodym set, it will receive a very large penalty.

Important Hint: You will be evaluated against a range of prime values of p. You must find a general construction that works well for all odd primes. The key to a small set is to make the punctured lines overlap significantly. Think about how you can choose the points in your set N to satisfy the Nikodym property for all p^3 points in the space while using as few points as possible.

Good luck!

---
Source: B. Georgiev, J. Gómez-Serrano, T. Tao, A. Z. Wagner, *Mathematical exploration and discovery at scale*, arXiv:2511.02864; https://github.com/google-deepmind/alphaevolve_repository_of_problems, commit 8f447457957deac61e28bf1676746f0753b3b2f8, `experiments/finite_field_nikodym_problem` (Apache-2.0).
