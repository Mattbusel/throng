# Hausdorff-Young inequality, p = 3/2

Objective: **maximize** the score printed by the evaluator (`--direction max`).

## What your program must provide

`get_candidate_and_truncation(p)` returning (f, R1, R2, J) with f a vectorized callable.

It is run by `evaluator.py` in a child process with a 120 s time limit, so keep any internal search budget well below that. These scoring functions and `np` are already in its globals.

## Prompt from the AlphaEvolve notebook (verbatim; its time budgets and helper names are the original experiment's)

**Prompt**

Act as a specialist in mathematical analysis and optimization.

Your goal is to improve a given Python function that is related to an inequality
in mathematical analysis between the $L^p$ and $L^q$ norms of a function and its
Fourier transform - here $1/p + 1/q = 1$.

GOAL:

Specifically, you are tasked with finding a Python function that represents a
not-identically-zero, bounded and integrable function $f$ of one real variable
that maximizes the quotient
$Q(f) := \|\hat(f)\|_{L^q(\mathbb(R))} / \|f\|_{L^p(\mathbb(R))}$.
The higher the ratio $Q(f)$, the better the proposed function is.
Try to make the code of $f$ as efficient and short as possible.

The Python function you have to figure out has the following signature:

`def get_candidate_and_truncation(p: float) ->
Tuple[Callable[[np.ndarray], np.ndarray], float, float, int]:`

The function get_candidate_and_truncation returns a tuple (f, R_1, R_2, J).
Here f is the requested function from above defined as a callable having numpy
arrays as inputs and outputs.

The numbers R_1, R_2 and J represent the following truncation parameters:
In the computation of $Q(f)$ we need to evaluate integrals of $f$ and $\hat(f)$
over the real line. To do this efficiently we approximate $f$ by a step function
over the interval $[-R_1, R_1]$ - the formula for the step function
$f_{R_1, J}(x)$ is $f_{R_1,J}(x) := \sum_{j=-J}^{J-1} f(jR_1/J) 1_{[jR_1/J, (j+1) R_1/J)}(x)$, that is $2J$
is the number of mesh points over the interval $[-R_1, R_1]$.

Note that the integral of $f_{R_1, J}$ can be computed to a very high precision.
Moreover, instead of working with $\hat(f)$ to compute $Q(f)$ we now substitute
it with $\hat(f_{R_1, J})$ - this is a trigonometric polynomial whose $L^q$-norm
we evaluate to a high precision on the finite interval $[-R2, R2]$ using
Gaussian quadrature methods.

Keeping these numerical considerations in mind, evolve the proposed
get_candidate_and_truncation(p) to increase $Q(f)$.

---
Source: B. Georgiev, J. Gómez-Serrano, T. Tao, A. Z. Wagner, *Mathematical exploration and discovery at scale*, arXiv:2511.02864; https://github.com/google-deepmind/alphaevolve_repository_of_problems, commit 8f447457957deac61e28bf1676746f0753b3b2f8, `experiments/classical_inequalities` (Apache-2.0).
