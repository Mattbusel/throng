# Erdos-Szekeres happy ending problem, 7-gons

Objective: **minimize** the score printed by the evaluator (`--direction min`).

## What your program must provide

`get_points(n)` returning 2^(n-2)+1 points in general position. Score = number of convex n-gons.

It is run by `evaluator.py` in a child process with a 120 s time limit, so keep any internal search budget well below that. These scoring functions and `np` are already in its globals.

## Prompt from the AlphaEvolve notebook (verbatim; its time budgets and helper names are the original experiment's)

## AlphaEvolve Search Configuration

**Prompt**

Erdős-Szekeres Happy Ending problem

Act as a research mathematician and optimization specialist.

GOAL:
For a given k, your task is to find a set of 2^(k-2) + 1 points in general position (no three collinear) in the unit square that minimizes the number of convex k-gons, attempting to find a counterexample (0 convex k-gons).

Specifically, the Python function you have to provide has the following
signature:

def get_points(n: int) -> np.ndarray

EVALUATION:

Your construction will be scored by a function called
get_score.
The interface of get_score is:

def get_score(construction) -> float

Your list of elements will be evaluated by get_score which outputs the negative number of convex k-gons.
You may code up any search method you want, and you are allowed to call the
get_score() function as many times as you want. You have access to it,
you don't need to code up the get_score() function.
You want the score it gives you to be as large as possible (closer to 0)!

Your task is to write a search function that searches for the best construction.
Your function will have 1000 seconds to run, and after that it has to have
returned the best construction it found. If after 1000 seconds it has not
returned anything, it will be terminated with negative infinity points. You can
use your time best if you have an outer loop of the form
"while time.time() - start_time < 1000:" or similar, just don't forget to define
the "start_time" variable early in your program.

---
Source: B. Georgiev, J. Gómez-Serrano, T. Tao, A. Z. Wagner, *Mathematical exploration and discovery at scale*, arXiv:2511.02864; https://github.com/google-deepmind/alphaevolve_repository_of_problems, commit 8f447457957deac61e28bf1676746f0753b3b2f8, `experiments/erdos_szekeres_happy_ending_problem` (Apache-2.0).
