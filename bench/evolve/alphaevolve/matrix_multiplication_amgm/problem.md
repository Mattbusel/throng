# Matrix multiplications and AM-GM inequalities

Objective: **maximize** the score printed by the evaluator (`--direction max`).

## What your program must provide

`search_for_best_matrices(n, m, d)` returning an array of shape (n, d, d) (n = 5, m = 4, d = 3).

It is run by `evaluator.py` in a child process with a 60 s time limit, so keep any internal search budget well below that. These scoring functions and `np` are already in its globals.

## Prompt from the AlphaEvolve notebook (verbatim; its time budgets and helper names are the original experiment's)

**Prompt used**

Disproving the Non-commutative AM-GM Conjecture

Act as an expert in matrix analysis and optimization. Your task is to find a counterexample to the following conjecture:

For positive-semidefinite matrices $A_1, \ldots, A_n$ and any unitarily invariant norm $|||\cdot|||$ (including the operator norm and Schatten $p$-norms), the following holds for each integer $m \leq n$:
[
1/n^m \sum_(j_1, j_2, \ldots, j_m = 1)^n |||A_(j_1)A_(j_2)\ldots A_(j_m)||| \geq (n-m)!/n! \sum_(j_1, j_2, \ldots, j_m = 1 (all distinct))^n |||A_(j_1)A_(j_2)\ldots A_(j_m)|||
]

The case $m>=4$ is open, and your goal is to find a counterexample for it. You will be given parameters n (the number of matrices), m (the length of the products), and d (the dimension of the matrices).

Your task is to write a search function that finds a set of n square matrices of dimension d, let's call them $B_1, \ldots, B_n$. These matrices will be used to generate the positive-semidefinite matrices as $A_i = B_i B_i^T$. Your search should aim to find a set of $B_i$ matrices that violates the inequality. The entire collection of n matrices of size d x d will be represented as a single NumPy array of shape (n, d, d).

Your construction will be evaluated by the following score function, which calculates RHS - LHS of the inequality. A positive score means you have successfully found a counterexample.

def get_score(b_matrices: np.ndarray, n: int, m: int, d: int) -> float:
    """
    Calculates the score for a given set of matrices to test the AM-GM conjecture.
    (The implementation is provided in the environment.)
    """
    # ... implementation is provided ...

You may code up any search method you want, and you are allowed to call the get_score() function as many times as you want. You have access to it; you don't need to code it up. You want the score it gives you to be as high (positive) as possible!

Your task is to write a search_for_best_matrices function that takes n, m, and d as input and searches for the best NumPy array of shape (n, d, d). Your function has 200 seconds to run. If it hasn't returned anything after that time, it will be terminated with a score of negative infinity. Structure your search within a time-limited loop, e.g., while time.time() - start_time < 200:.

Good luck, I believe in you!

---
Source: B. Georgiev, J. Gómez-Serrano, T. Tao, A. Z. Wagner, *Mathematical exploration and discovery at scale*, arXiv:2511.02864; https://github.com/google-deepmind/alphaevolve_repository_of_problems, commit 8f447457957deac61e28bf1676746f0753b3b2f8, `experiments/matrix_multiplication_amgm` (Apache-2.0).
