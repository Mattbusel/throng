# Tammes problem, N = 50

Objective: **maximize** the score printed by the evaluator (`--direction max`).

## What your program must provide

`get_positions(n)` returning an array of shape (n, 3). Score = smallest pairwise distance after normalizing to the sphere.

It is run by `evaluator.py` in a child process with a 30 s time limit, so keep any internal search budget well below that. These scoring functions and `np` are already in its globals.

## Prompt from the AlphaEvolve notebook (verbatim; its time budgets and helper names are the original experiment's)

**Prompt for the search setup**

Act as a research mathematician and optimization specialist specializing in
constructing collections of 3d points with a certain optimal behaviour.

GOAL:
For a given natural number n, your task is to provide a set consisting of n
three-dimensional points x_1, ..., x_n, on the unit sphere so that the
minimum among all pairwise distances \|x_i - x_j\| is as large as possible.
That is, the collection x_1, ..., x_n maximizes the quantity:

Q(x_1, ..., x_n) := \min_(1 \leq i < j \leq n) \|x_i - x_j\|

where \|x_i - x_j\| denotes the standard Euclidean norm in R^3.

The end points are given as a python numpy array of shape [n, 3].

Specifically, the Python function you have to provide is called get_positions.
For example, here is an starting implementation to get you going:

def get_positions(n: int) -> np.ndarray:
  """Generate positions to minimize the area of the union."""
  variable_name = "suggested_positions_" + str(n)
  best_positions = np.random.randn(n, 3)

  if np.random.rand() < 0.5 and variable_name in globals():
    best_positions = globals()[variable_name]
  curr_positions = best_positions.copy()
  best_score = get_score(best_positions)
  start_time = time.time()
  while time.time() - start_time < 300:
    random_index = np.random.randint(0, len(curr_positions))
    curr_positions[random_index:] += 1e-1 * np.random.randint(-10, 10)
    curr_score = get_score(curr_positions)
    if curr_score > best_score:
      best_score = curr_score
      best_positions = curr_positions.copy()
  return best_positions

EVALUATION:
Your proposed construction will be evaluated by an external function called
get_score(x) - here x is your configuration as a numpy array of shape [n, 3].
The function get_score(x) computes and returns Q(x_1, ..., x_n) or in case of an
error or any problem with your configuration returns a very large negative
value. The higher score your configuration has, the better.

You don't have to implement this scoring function get_score; it's already found
elsewhere in the codebase.

HINTS:
As a starting point one can try to construct the points uniformly on the sphere,
e.g. not concentrating all the points in one hemisphere.

The previous solution provided in this prompt is not optimal, much
better algorithms are possible. The patterns you have to discover are not
hard, you can definitely improve it, it is not beyond your capabilities. DO NOT
go for the same solution as the previous one. Always try to find a better
pattern, don't be scared of the difficult sounding problem, once you see the
solution you'll realise it wasn't hard at all. Good luck, I believe in you, but
you also have to believe in yourself!

You may code up any search method you want, and you are allowed to call the
get_score() function as many times as you want. You have access to it,
you don't need to code up the get_score() function.
You want the score it gives you to be as high as possible!

Your task is to write a search function that searches for the best list.
Your function will have 1000 seconds to run, and after that it has to have
returned the best construction it found. If after 1000 seconds it has not
returned anything, it will be terminated with negative infinity points. You can
use your time best if you have an outer loop of the form
"while time.time() - start_time < 1000:" or similar, just don't forget to define
the "start_time" variable early in your program. You'll have to balance your
resources carefully!

---
Source: B. Georgiev, J. Gómez-Serrano, T. Tao, A. Z. Wagner, *Mathematical exploration and discovery at scale*, arXiv:2511.02864; https://github.com/google-deepmind/alphaevolve_repository_of_problems, commit 8f447457957deac61e28bf1676746f0753b3b2f8, `experiments/tammes_problem` (Apache-2.0).
