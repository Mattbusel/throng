# Sendov's conjecture

Objective: **maximize** the score printed by the evaluator (`--direction max`).

## What your program must provide

`search_for_best_poly()` returning a numpy array of complex roots, all in the unit disk.

It is run by `evaluator.py` in a child process with a 30 s time limit, so keep any internal search budget well below that. These scoring functions and `np` are already in its globals.

## Prompt from the AlphaEvolve notebook (verbatim; its time budgets and helper names are the original experiment's)

**Prompt used**

Act as an expert software developer and inequality specialist specializing in
creating polynomials with certain properties. You will be trying to find
counterexamples to Sendov's conjecture, which states that for a polynomial with
all roots $r_1, ..., r_n$ inside the closed unit disk $|z| \leq 1$, each of the $n$ roots is at a distance no more than 1 from at least one critical point.

Your task is to write a search function that searches for the best list of roots.
Your function will have 500 seconds to run, and after that it has to have returned
the best construction it found. If after 500 seconds it has not returned anything,
it will be terminated with negative infinity points. You may freely choose the value
of n, the number of zeros. To find a counterexample where the final score is greater
than 1, you will likely have to look in the $n > 20$ range. Your $n$ must be at least 15
for it to receive a score.

You may code up any search method you want, and you are allowed to call the
evaluate_sendov_conjecture() function as many times as you want.
You have access to it, you don't need to code up the evaluate_sendov_conjecture() function.

Polynomials of the form $x^n - 1$ (where the roots are the $n$-th roots of unity)
are known to be local optima. You will get a penalty if you get close to them, to help you not get stuck in them.

---
Source: B. Georgiev, J. Gómez-Serrano, T. Tao, A. Z. Wagner, *Mathematical exploration and discovery at scale*, arXiv:2511.02864; https://github.com/google-deepmind/alphaevolve_repository_of_problems, commit 8f447457957deac61e28bf1676746f0753b3b2f8, `experiments/sendov_conjecture` (Apache-2.0).
