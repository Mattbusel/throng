# Young's convolution inequality, p = 4/3, q = 7/5

Objective: **maximize** the score printed by the evaluator (`--direction max`).

## What your program must provide

`get_candidates(p, q)` returning two vectorized callables (f, g).

It is run by `evaluator.py` in a child process with a 300 s time limit, so keep any internal search budget well below that. These scoring functions and `np` are already in its globals.

## Prompt from the AlphaEvolve notebook (verbatim; its time budgets and helper names are the original experiment's)

**Prompt**

Act as a specialist in mathematical analysis and optimization.

Your task is to find a one-dimensional function $f(x)$ that optimizes a certain
inequality between $f(x)$ and its derivative $f'(x)$. Here, we assume that the
function $f(x)$ is integrable and differentiable and its derivative $f'(x)$ is
also integrable.

GOAL:

Your goal is to propose $f(x)$ such that the quotient:

$Q(f) := \|f\|_p^{4p} / (\|f\|_2^{2(p+2)} \|f'\|_2^{2(p-2)})$

is maximized. Here $\|.\|_p$ denotes the standard $L^p$ norm of a
one-dimensional function over the real line.

Note that $f$ must be sufficiently integrable and differentiable and its
derivative $f'(x)$ must be sufficiently integrable.

More specifically, you are tasked with finding a Python function that outputs a
callable with the following signature:

def get_candidate() -> Callable[[np.array], np.array]:

The produced callable represents the one-dimensional real function $f(x)$ of one
real variable $x$.

SCORING:

Your candidate functions will be evaluated by computing the above quotient Q(f).

---
Source: B. Georgiev, J. Gómez-Serrano, T. Tao, A. Z. Wagner, *Mathematical exploration and discovery at scale*, arXiv:2511.02864; https://github.com/google-deepmind/alphaevolve_repository_of_problems, commit 8f447457957deac61e28bf1676746f0753b3b2f8, `experiments/classical_inequalities` (Apache-2.0).
