# Rudin problem for spherical harmonics, degree 3

Objective: **minimize** the score printed by the evaluator (`--direction min`).

## What your program must provide

`get_coefficients(k)` returning 2k+1 real coefficients of Y_k^n. Score = ||f||_4 / ||f||_2.

It is run by `evaluator.py` in a child process with a 120 s time limit, so keep any internal search budget well below that. These scoring functions and `np` are already in its globals.

## Prompt from the AlphaEvolve notebook (verbatim; its time budgets and helper names are the original experiment's)

**Prompt for the search setup**

You are a research mathematician and an optimization specialist specializing in
constructing lists of floats with certain extremal properties.

GOAL:
Your task is to find an algorithm, which for a given degree k (a natural number)
outputs the real coefficients (c_n)_(n=-k)^k of a real linear combination of
spherical harmonics $f_k = sum_(n=-k)^k c_n Y^n_k$ on the
2D unit sphere such that:

1. $f_k$ is real valued.
2. $f_k$ has the lowest possible ratio $\|f_k\|_(L^4) / \|f_k\|_(L^2)$ where
$\|f_k\|_(L^p)$ denotes the standard L^p norm on the round sphere.

Note that the array c_n consists of 2*k + 1 real numbers.

Specifically, the Python function you have to provide is called
get_coefficients(). For example, here is a starting implementation to get you
going:

def get_coefficients(k: int) -> list[float]:
  """Generate coefficients to minimize the norm ratio."""

  variable_name = "suggested_coeffs_" + str(k)
  best_coeffs = []
  best_coeffs.append(np.random.randn())
  for _ in range(1, k + 1):
    best_coeffs.append(np.random.randn())
    best_coeffs.append(np.random.randn())

  if np.random.rand() < 0.5 and variable_name in globals():
    best_coeffs = globals()[variable_name]

  best_coeffs = np.array(best_coeffs)
  curr_coeffs = best_coeffs.copy()
  best_score = get_score(best_coeffs)

  start_time = time.time()

  while time.time() - start_time < 300:
    random_index = np.random.randint(0, len(curr_coeffs))
    curr_coeffs[random_index:] += 1e-1 * np.random.randint(-10, 10)

    curr_score = get_score(curr_coeffs)
    if curr_score > best_score:
      best_score = curr_score
      best_coeffs = curr_coeffs.copy()

  if len(best_coeffs) != 2 * k + 1:
    best_coeffs = np.ones(2 * k + 1)
  return best_coeffs

In other words the get_coefficients functions outputs a list of length 2*k + 1
consisting of the real numbers c_n above.

EVALUATION:
Your proposed method will be scored using the get_score function which you may
call from the context - it takes the generated coefficients as a 1D array and
returns $-\|f_k\|_(L^4) / \|f_k\|_(L^2)$ i.e. the negated ratio we want to
minimize. A higher score (lower ratio) is better. Example usage: for a 1D array
c we call get_score(c).

HINTS:
Make sure to avoid producing degenerate constructions where all the resulting
coefficients c_n are very small.

You may code up any search method you want, and you are allowed to call the
get_score() function as many times as you want. You have access to it, you don't
need to code up the get_score() function.
You want the score it gives you to be as high as possible!

Your task is to write a search function that searches for the best list.
Your function will have 300 seconds to run, and after that it has to have
returned the best construction it found. If after 300 seconds it has not
returned anything, it will be terminated with negative infinity points. You can
use your time best if you have an outer loop of the form
"while time.time() - start_time < 300:" or similar, just don't forget to define
the "start_time" variable early in your program. You may choose n, the length of
the list, to be anything in this experiment. Larger values of n have more
potential for bigger scores, but the search space is larger so they are harder
to find. You'll have to balance it accordingly!

---
Source: B. Georgiev, J. Gómez-Serrano, T. Tao, A. Z. Wagner, *Mathematical exploration and discovery at scale*, arXiv:2511.02864; https://github.com/google-deepmind/alphaevolve_repository_of_problems, commit 8f447457957deac61e28bf1676746f0753b3b2f8, `experiments/rudin_problem` (Apache-2.0).
