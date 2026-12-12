# The ovals problem

Objective: **minimize** the score printed by the evaluator (`--direction min`).

## What your program must provide

`get_values(n)` returning [x, y, phi], three lists of n floats. Score = the Rayleigh quotient I.

It is run by `evaluator.py` in a child process with a 120 s time limit, so keep any internal search budget well below that. These scoring functions and `np` are already in its globals.

## Prompt from the AlphaEvolve notebook (verbatim; its time budgets and helper names are the original experiment's)

**Prompt for search setup**

Act as a research mathematician and an optimization specialst.

For a given natural number n, your task is to find three one-dimensional
python lists x, y and phi, each of which consists of n real numbers, so that the
following goal is optimized.

GOAL:
By interpolating the values x, y and phi via B-splines on the grid
np.linspace(0, 2*np.pi, n) we obtain smooth periodic one-dimensional functions
f, g and h on the interval $[0, 2 \pi]$. We consider the 2D curve $t \mapsto
f(t), g(t)$ and reparametrize by arc-length $s$ which we denote by $c(s) = (f(t(s)), g(t(s))$. We form the Rayleigh quotient given by:

$I(f, g, h) := \int_0^{2\pi} h'(t)^2 + (\kappa(t) * h(t))^2 dt / \int_0^{2\pi} h(t)^2 dt$.

Here $\kappa(s) = \|c''(s)\|$ is the curvature of the 2d curve c(s).

Your goal is to propose x, y, phi so that the quantity $I(f, g, h)$ is as
small as possible.

IMPORTANT CONSTRAINTS:
The curvature $\kappa(t)$ must be positive - in other words, you
should make sure that the 2d curve $t \mapsto (f(t), g(t))$ is convex.

SCALES:
We pose the restriction that f, g, h and their derivatives do not assume too
large values. In other words consider proposing x, y, phi that might lead to
tame B-splines. Furthermore, consider arranging that np.abs(x[0] - x[-1]),
np.abs(y[0] - y[-1]) and np.abs(phi[0] - phi[-1]) are not too large so that
when enforcing periodic boundary conditions, the splines f, g, h will not have
high derivatives and spikes near 0 and $2 \pi$.

Specifically, the Python function you have to provide has the following
signature:

def get_values(n: int) -> list[list[float] | np.ndarray]:

The function get_values(n) returns a list [x, y, phi] consisting of the
one-dimensional real arrays mentioned above.

EVALUATION:

The score function your construction will be evaluated on is given below:

def get_score(
    x1: np.ndarray | list[float],
    x2: np.ndarray | list[float],
    phi: np.ndarray | list[float],
) -> float:

The scoring function outputs I(x1, x2, phi) as a score. The smaller the score, the better your proposed configuration is.

You may code up any search method you want, and you are allowed to call the
get_score() function as many times as you want. You have access to it,
you don't need to code up the get_score() function.
You want the score it gives you to be as small as possible!

Your task is to write a search function that searches for the best list.
Your function will have 1000 seconds to run, and after that it has to have
returned the best construction it found. If after 1000 seconds it has not
returned anything, it will be terminated with negative infinity points. You can
use your time best if you have an outer loop of the form
"while time.time() - start_time < 1000:" or similar, just don't forget to define
the "start_time" variable early in your program.

---
Source: B. Georgiev, J. Gómez-Serrano, T. Tao, A. Z. Wagner, *Mathematical exploration and discovery at scale*, arXiv:2511.02864; https://github.com/google-deepmind/alphaevolve_repository_of_problems, commit 8f447457957deac61e28bf1676746f0753b3b2f8, `experiments/ovals_problem` (Apache-2.0).
