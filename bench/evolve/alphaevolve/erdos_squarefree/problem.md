# Erdos squarefree problem

Objective: **maximize** the score printed by the evaluator (`--direction max`).

## What your program must provide

`search_for_best_set()` returning (M, list A of residues mod M).

It is run by `evaluator.py` in a child process with a 60 s time limit, so keep any internal search budget well below that. These scoring functions and `np` are already in its globals.

## Prompt from the AlphaEvolve notebook (verbatim; its time budgets and helper names are the original experiment's)

**Prompt used**

Problem: Erdős Squarefree Problem Variant

Act as an expert in number theory and computational search algorithms. Your task is to find a set of non-negative integers $A$ modulo $M$ for a given integer modulus $M > 1$. The goal is to maximize a score based on the density of the set $A$ and a property related to squarefree numbers.

Specifically, for a given modulus $M$, you need to find a subset $A \subseteq (0, 1, \dots, M-1)$ that maximizes the following score function:

Score = |A|/M - (number of pairs (a, b) \in A \times A such that \gcd(ab+1, M) is squarefree) / M$

Here, $A \times A$ includes pairs where $a=b$. A number $g$ is squarefree if it is not divisible by any perfect square greater than 1 (i.e., no prime $p$ satisfies $p^2 | g$). The $\gcd(x, y)$ is the greatest common divisor of $x$ and $y$.

The problem is inspired by an Erdos question about sets $A \subseteq (1, \dots, N)$ where $ab+1$ is never squarefree for $a, b \in A$. This FunSearch task explores this property using modular arithmetic as a proxy. The conjecture related to the original problem suggests that residues congruent to 7 modulo 25 might be optimal, but our task is to find an even better construction.

You need to implement a search function search_for_best_set(modulus) that takes an integer modulus (M) as input and returns the best set A (as a list of integers) it finds for that modulus within a time limit of 1000 seconds.

The evaluation function calculate_score(A, M) is provided (you don't need to implement it, but you can call it):

def calculate_score(A: List[int], M: int) -> float:
    """Calculates the score for a set A modulo M based on squarefree condition."""
    # ... (implementation as provided in the full code) ...
    # Handles checks, calculates density, counts pairs where gcd(ab+1, M) is squarefree,
    # and returns score = density - (penalty_count / M).
    if not isinstance(M, int) or M <= 1: return -1_000_000.0
    if not isinstance(A, list): return -1_000_000.0
    if not A: return 0.0
    n = len(A)
    density = n / M
    penalty_count = 0
    for i in range(n):
        a = A[i]
        for j in range(n):
            b = A[j]
            val = int(a) * int(b) + 1
            g = gcd_numba(val, int(M))
            if is_squarefree_numba(g):
                penalty_count += 1
    penalty = penalty_count / M
    score = density - penalty
    return float(score)

---
Source: B. Georgiev, J. Gómez-Serrano, T. Tao, A. Z. Wagner, *Mathematical exploration and discovery at scale*, arXiv:2511.02864; https://github.com/google-deepmind/alphaevolve_repository_of_problems, commit 8f447457957deac61e28bf1676746f0753b3b2f8, `experiments/erdos_squarefree_problem` (Apache-2.0).
