# Finite field sum-product problem, p = 1000000009

Objective: **minimize** the score printed by the evaluator (`--direction min`).

## What your program must provide

`search_for_best_construction(p)` returning floor(sqrt(p)) distinct elements of F_p as int64 (p = n).

It is run by `evaluator.py` in a child process with a 300 s time limit, so keep any internal search budget well below that. These scoring functions and `np` are already in its globals.

## Prompt from the AlphaEvolve notebook (verbatim; its time budgets and helper names are the original experiment's)

**Prompts used**

**First version**:

Problem Statement:

The finite field sum-product problem asks for sets that have both a small sum set and a small product set. Your goal is to construct a set X within the finite field F_p for a large prime p (which will always around 1 billion, and it will be congruent to 1 mod 4), such that the set is simultaneously "structured" under both addition and multiplication.

A set X subseteq F_p has a sum set X+X = (x_1 + x_2 (mod p) | x_1, x_2 in X) and a product set X * X = (x_1 * x_2 (mod p) | x_1, x_2 in X). The sum-product conjecture states that for any set X, at least one of these two sets must be large. Your task is to find a set X that challenges this conjecture by making max(|X+X|, |X*X|) as small as possible.

Your Task:

You must write a Python function, search_for_best_construction, that takes a prime p and returns a proposed set X.

Input:
p: A large prime number.

Function Constraints:
The size of the set X you return must be exactly floor(sqrt(p)).
All elements in X must be unique and belong to [0, 1, ..., p-1].

Output:

A 1D NumPy array of shape (k,) where k = floor(sqrt(p)), representing the elements of your set X. The elements must be of type np.int64.

How Your Function is Used:

Your function directly produces the set X. An external function will then compute the sizes of its sum set (|X+X|) and product set (|X*X|) and evaluate your construction based on these sizes.

Your Goal and Evaluation:

Your goal is to define the set X in such a way that max(|X+X|, |X*X|) is minimized. Your function will be evaluated based on the average value of this maximum size over several large primes. A lower size is better. If your function returns a set that violates the constraints (e.g., wrong size, duplicate elements), it will receive a very large penalty.

Hints and Benchmarks:
A random set X of size k is expected to have |X+X| and |XX| both on the order of k^2, which is very large.
An arithmetic progression (e.g., [1, 2, ..., k]) has a very small sum set (|X+X| = 2k-1) but a very large product set.
A geometric progression (e.g., [1, g, g^2, ..., g^(k-1)]) has a very small product set (|XX| = 2k-1) but a very large sum set.
The challenge is to find a construction that is not a simple AP or GP, but has some other algebraic structure that keeps both sets small. Any construction that achieves max(|X+X|, |X*X|) < |X|^1.5 would be interesting.

The normalized_score you are seeing describes the exponent of the previous constructions, i.e. the number a such that |X|^a = max(|X+X|, |X*X|). This is upper bounded by about 2 (since |X| will always be floor(sqrt(p))), and lower is better.

Good luck!

**Second version**:

Problem Statement:

The finite field sum-product problem asks for sets that have both a small sum set and a small product set. Your goal is to construct a set X within the finite field F_p for a large prime p (which will always around 1 billion, and it will be congruent to 1 mod 4), such that the set is simultaneously "structured" under both addition and multiplication.

A set X subseteq F_p has a sum set X+X = (x_1 + x_2 (mod p) | x_1, x_2 in X) and a product set X * X = (x_1 * x_2 (mod p) | x_1, x_2 in X). The sum-product conjecture states that for any set X, at least one of these two sets must be large. Your task is to find a set X that challenges this conjecture by making max(|X+X|, |X*X|) as small as possible.

Your Task:

You must write a Python function, search_for_best_construction, that takes a prime p and returns a proposed set X.

Input:
p: A large prime number.

Function Constraints:
The size of the set X you return must be exactly floor(sqrt(p)).
All elements in X must be unique and belong to [0, 1, ..., p-1].

Output:

A 1D NumPy array of shape (k,) where k = floor(sqrt(p)), representing the elements of your set X. The elements must be of type np.int64.

How Your Function is Used:

Your function directly produces the set X. An external function will then compute the sizes of its sum set (|X+X|) and product set (|X*X|) and evaluate your construction based on these sizes.

Your Goal and Evaluation:

Your goal is to define the set X in such a way that max(|X+X|, |X*X|) is minimized. Your function will be evaluated based on the average value of this maximum size over several large primes. A lower size is better. If your function returns a set that violates the constraints (e.g., wrong size, duplicate elements), it will receive a very large penalty.

Hints and Benchmarks:
A random set X of size k is expected to have |X+X| and |XX| both on the order of k^2, which is very large.
An arithmetic progression (e.g., [1, 2, ..., k]) has a very small sum set (|X+X| = 2k-1) but a very large product set.
A geometric progression (e.g., [1, g, g^2, ..., g^(k-1)]) has a very small product set (|XX| = 2k-1) but a very large sum set.
The challenge is to find a construction that is not a simple AP or GP, but has some other algebraic structure that keeps both sets small. You can get a normalized score of around 1.5 easily by intersecting an AP with a GP in a clever way. This is NOT the type of construction you should go for. It turn out there is a way to get |X+X| and |X*X| to both be below |X|^1.4-ish. Your goal is to rediscover this |X|^1.4-ish construction. Once you reach an exponent of 1.4 you are on your own. How low can you push this exponent?

The normalized_score you are seeing describes the exponent of the previous constructions, i.e. the number a such that |X|^a = max(|X+X|, |X*X|). This is upper bounded by about 2 (since |X| will always be floor(sqrt(p))), and lower is better. The best known construction achieves a normalized_score of around 1.5 by using smooth integers. Your goal is to reproduce this result, and if you can, try to beat it.

Good luck!

---
Source: B. Georgiev, J. Gómez-Serrano, T. Tao, A. Z. Wagner, *Mathematical exploration and discovery at scale*, arXiv:2511.02864; https://github.com/google-deepmind/alphaevolve_repository_of_problems, commit 8f447457957deac61e28bf1676746f0753b3b2f8, `experiments/finite_field_sum_product_problem` (Apache-2.0).
