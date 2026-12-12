# Autocorrelation inequality (Sidon sets): upper bound

Objective: **minimize** the score printed by the evaluator (`--direction min`).

## What your program must provide

`search_for_best_sequence()` returning a list of non-negative step heights. `evaluate_sequence(seq)` is available.

It is run by `evaluator.py` in a child process with a 60 s time limit, so keep any internal search budget well below that. These scoring functions and `np` are already in its globals.

## Prompt from the AlphaEvolve notebook (verbatim; its time budgets and helper names are the original experiment's)

## First autocorrelation inequality

For any function $f: \mathbb{R} \rightarrow \mathbb{R}$, define the *autoconvolution* of $f$ as $$f*f (t) := \int_\mathbb{R} f(t-x) f(x)\ dx.$$
Let $C_1$ denote the largest constant satisfying
\begin{equation}
 \max_{-1/2 \leq t \leq 1/2} f*f(t) \geq C_1 \left(\int_{-1/4}^{1/4} f(x)\ dx\right)^2
\end{equation}
for all non-negative $f: \mathbb{R} \rightarrow \mathbb{R}$.  This problem arises in additive combinatorics, relating to the size of Sidon sets.  It is currently known that
$$1.28 \leq C_1 \leq 1.5098,$$
with the lower bound achieved in [1] and the upper bound achieved in [2] via a step function construction.




<br/><br/>


[1]: Cloninger, Alexander, and Stefan Steinerberger. "On suprema of autoconvolutions with an application to Sidon sets." Proceedings of the American Mathematical Society 145.8 (2017): 3191-3200.

[2]: Matolcsi, Máté, and Carlos Vinuesa. "Improved bounds on the supremum of autoconvolutions." Journal of mathematical analysis and applications 372.2 (2010): 439-447.

```
Act as an expert software developer and inequality specialist specializing in
creating step functions with certain properties.

Your task is to generate the sequence of non-negative heights of a step
functions, that minimizes the following evaluation function:

[Insert the above score function here]

Your task is to write a search function that searches for the best sequence of
coefficients. Your function will have 1000 seconds to run, and after that it
has to have returned the best sequence it found. If after 1000 seconds it has
not returned anything, it will be terminated with negative infinity points. All
numbers in your sequence have to be positive or zero.

You may code up any search method you want, and you are allowed to call the
evaluate_sequence() function as many times as you want. You have access to it,
you don't need to code up the evaluate_sequence() function.

You may want to start your search from the best construction we have found so
far, which you can access through the 'best_sequence_prev' global variable.

```

---
Source: B. Georgiev, J. Gómez-Serrano, T. Tao, A. Z. Wagner, *Mathematical exploration and discovery at scale*, arXiv:2511.02864; https://github.com/google-deepmind/alphaevolve_repository_of_problems, commit 8f447457957deac61e28bf1676746f0753b3b2f8, `experiments/autocorrelation_problems` (Apache-2.0).
