# Crouzeix's conjecture

Objective: **maximize** the score printed by the evaluator (`--direction max`).

## What your program must provide

`search_for_best_matrix_and_poly()` returning (A, p_coeffs): a complex matrix of size at least 10 and coefficients in increasing degree.

It is run by `evaluator.py` in a child process with a 180 s time limit, so keep any internal search budget well below that. These scoring functions and `np` are already in its globals.

## Prompt from the AlphaEvolve notebook (verbatim; its time budgets and helper names are the original experiment's)

**Prompt used**

Act as an expert in numerical analysis, computational mathematics, and software optimization. Your primary area of expertise is the relationship between matrices and polynomials, specifically concerning matrix norms and the field of values (numerical range).

Your task is to write a Python search function, search_for_best_matrix_and_poly(), that finds an optimal square complex matrix A and a list of complex polynomial coefficients p_coeffs.
The goal is to find the pair (A, p_coeffs) that maximizes the score returned by the following evaluation function (you have access to this function and do not need to reimplement it):

def evaluate_construction(A: np.ndarray, p_coeffs: list[complex], num_theta_points: int = 1000) -> float:
    """
    Evaluates the quality of a matrix A and polynomial p.
    A higher score is better.

The score is the ratio:
    norm(p(A)) / max(|p(z)| for z in the numerical range of A)
"""
# ... implementation details ...
Understanding the Score:
The core of the problem is to maximize this ratio. This creates a tension you must exploit:

The Numerator (norm(p(A))): This is the 2-norm (the largest singular value) of the matrix that results from evaluating the polynomial p at the matrix A. You want this to be as large as possible.

The Denominator (max(|p(z)|)): This is the maximum absolute value of the polynomial p when evaluated at any complex number z inside the field of values (or numerical range) of A. You want this to be as small as possible.

Your challenge is to find a matrix A and polynomial p where p(A) is large, while the values of p(z) remain small across the entire numerical range of A. The num_theta_points parameter determines how accurate the score computation is, higher numbers yield more accurate answers.

Your search algorithm will have at most 1000 seconds to run, after which it has to return the best construction it has found. This will then be evaluated by a team of experts to a very high precision. The matrix you construct has to be a square matrix, but it can have arbitrary size otherwise (but at least 10x10).

---
Source: B. Georgiev, J. Gómez-Serrano, T. Tao, A. Z. Wagner, *Mathematical exploration and discovery at scale*, arXiv:2511.02864; https://github.com/google-deepmind/alphaevolve_repository_of_problems, commit 8f447457957deac61e28bf1676746f0753b3b2f8, `experiments/crouzeix_conjecture` (Apache-2.0).
