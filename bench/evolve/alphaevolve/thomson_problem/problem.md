# The Thomson problem, N = 282

Objective: **maximize** the score printed by the evaluator (`--direction max`).

## What your program must provide

`get_positions(n)` returning an array of shape (n, 3). Score = minus the sum of inverse pairwise distances.

It is run by `evaluator.py` in a child process with a 30 s time limit, so keep any internal search budget well below that. These scoring functions and `np` are already in its globals.

## Prompt from the AlphaEvolve notebook (verbatim; its time budgets and helper names are the original experiment's)

**Prompt for search setup**

Act as a research mathematician and optimization specialist specializing in
constructing collections of 3d points with a certain optimal behaviour.

GOAL:
For a given natural number n, your task is to provide a set consisting of n
three-dimensional points x_1, ..., x_n, on the unit sphere so that the sum of
inverse pairwise distances is minimal. That is, the collection x_1, ..., x_n
minimizes the quantity: Q(x_1, ..., x_n) := \sum_(1 \leq i, j \leq n) 1 / d(x_i, x_j),
where d(x_i, x_j) denotes the standard Euclidean distance in R^3.

The end points are given as a python numpy array of shape [n, 3].

Specifically, the Python function you have to provide is called get_positions().
It has the following signature:

def get_positions(n: int) -> np.ndarray:

SCORING:
The quality of your proposal is measured via the function called get_score:

def get_score(points: np.ndarray) -> float:

Here points is an array of shape [n, 3] that represents the sequence (x_i). The
functions get_score returns -Q(x_1, ..., x_n) as a score, i.e. the negated energy. The higher the score, the better your configuration is.

You may code up any search method you want, and you are allowed to call the
get_score() function as many times as you want. You want the
score it gives you to be as large as possible!

Your task is to write a search function that searches for the best list.
Your function will have 1000 seconds to run, and after that it has to have
returned the best construction it found. If after 1000 seconds it has not
returned anything, it will be terminated with negative infinity points. You can
use your time best if you have an outer loop of the form
"while time.time() - start_time < 1000:" or similar, just don't forget to define
the "start_time" variable early in your program. You may choose n, the length of
the list, to be anything in this experiment.

---
Source: B. Georgiev, J. Gómez-Serrano, T. Tao, A. Z. Wagner, *Mathematical exploration and discovery at scale*, arXiv:2511.02864; https://github.com/google-deepmind/alphaevolve_repository_of_problems, commit 8f447457957deac61e28bf1676746f0753b3b2f8, `experiments/thomson_problem` (Apache-2.0).
