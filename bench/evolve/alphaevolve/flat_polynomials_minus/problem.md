# Flat (+-1) polynomials, C-(15)

Objective: **maximize** the score printed by the evaluator (`--direction max`).

## What your program must provide

`get_coefficients(n)` returning n values, each +1 or -1. Score = minimum of |g(z)|/sqrt(n+1) on the unit circle.

It is run by `evaluator.py` in a child process with a 120 s time limit, so keep any internal search budget well below that. These scoring functions and `np` are already in its globals.

## Prompt from the AlphaEvolve notebook (verbatim; its time budgets and helper names are the original experiment's)

**Prompt**

Act as a research mathematician and optimization specialist.

GOAL:
For a given natural number n, your task is to find a one-dimensional
python list consisting of n coefficients c_i (each one being either +1 or -1)
for i = 1, \dots, n such that the polynomial
g(z) = c_1 z + c_2 z^2 + \dots + c_n z^n
minimizes the quantity:
  \max_S |g(z)| / \sqrt(n + 1)
where S denotes the unit circle.

Specifically, the Python function you have to provide has the following
signature:

def get_coefficients(n: int) -> list[float] | np.ndarray

For example, here is an initial implementation to get you started:

def get_coefficients(n: int) -> list[float] | np.ndarray:
  """Generate coefficients to optimize polynomial score."""
  variable_name = 'suggested_coefficients_' + str(n)
  best_coefficients = np.ones(n)

  if np.random.rand() < 0.5 and variable_name in globals():
    best_coefficients = globals()[variable_name]

  curr_coefficients = best_coefficients.copy()
  best_score = get_score(best_coefficients)

  start_time = time.time()

  while time.time() - start_time < 300:  # Search for 300 seconds
    random_index = np.random.randint(0, len(curr_coefficients))
    curr_coefficients[random_index:] *= -1
    curr_score = get_score(curr_coefficients)
    if curr_score > best_score:
      best_score = curr_score
      best_coefficients = curr_coefficients.copy()
      print('Best score: ', curr_score)
  return best_coefficients

EVALUATION:

Your list of coefficients will be scored by a function called
get_score that outputs the quantity \max_S |g(z)| / \sqrt(n + 1).
The interface of get_score is:

def get_score(coefficients: list[float] | np.ndarray) -> float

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
Source: B. Georgiev, J. Gómez-Serrano, T. Tao, A. Z. Wagner, *Mathematical exploration and discovery at scale*, arXiv:2511.02864; https://github.com/google-deepmind/alphaevolve_repository_of_problems, commit 8f447457957deac61e28bf1676746f0753b3b2f8, `experiments/flat_polynomials` (Apache-2.0).
