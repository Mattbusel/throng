# Kakeya needle problem (triangles)

Objective: **minimize** the score printed by the evaluator (`--direction min`).

## What your program must provide

`get_positions(n)` returning the n x-coordinates of the triangles (x_i,0), (x_i+1/n,0), (x_i+i/n,1). Score = area of their union.

It is run by `evaluator.py` in a child process with a 30 s time limit, so keep any internal search budget well below that. These scoring functions and `np` are already in its globals.

## Prompt from the AlphaEvolve notebook (verbatim; its time budgets and helper names are the original experiment's)

**Prompt for the AlphaEvolve search setup**

Act as a research mathematician, software developer and optimization specialist
specializing in constructing lists of floats with certain extremal properties.

GOAL:
Your task is to find an algorithm which, for a given
natural number n > 1, produces a python list x = (x_i)_(i=1)^n consisting of
n positive floats ("positions") which optimize the following task.

Let us define $a_i = i / n$ for $i = 1, \dots, n$.
For each $i = 0, \dots, n-1$ let us consider the two-dimensional triangle $R_i$
in the plane given by vertices $(x_i, 0), (x_i + 1 / n, 0), (x_i + a_i, 1)$.

Find x so that the union of the triangles $R_i$ has smallest possible area.

Specifically, the Python function you have to provide is called get_positions.
For example, here is an starting implementation to get you going:

def get_positions(n: int) -> np.ndarray:
  """Generate positions to minimize the area of the union."""
  variable_name = "suggested_positions_" + str(n)
  best_positions = np.linspace(0, 1, n)

  if np.random.rand() < 0.5 and variable_name in globals():
    best_positions = globals()[variable_name]
  curr_positions = best_positions.copy()
  best_score = get_score(best_positions)
  start_time = time.time()
  while time.time() - start_time < 100:
    random_index = np.random.randint(0, len(curr_positions))
    curr_positions[random_index:] += 1e-1 * np.random.randint(-10, 10)
    curr_score = get_score(curr_positions)
    if curr_score > best_score:
      best_score = curr_score
      best_positions = curr_positions.copy()
  return best_positions

The function get_positions applies your algorithm and outputs the endpoints
[x_1, x_2, ... ,x_n] of the positions.

EVALUATION:
Your proposed construction will be evaluated by an external function that
computes the area of the union and negates it, i.e. it takes your list x
as an input and produces the negative total union area as a float
get_score(x). A higher score (i.e. lower area) is better.

You don't have to implement this scoring function; it's already found elsewhere
in the codebase.

HINTS:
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
Source: B. Georgiev, J. Gómez-Serrano, T. Tao, A. Z. Wagner, *Mathematical exploration and discovery at scale*, arXiv:2511.02864; https://github.com/google-deepmind/alphaevolve_repository_of_problems, commit 8f447457957deac61e28bf1676746f0753b3b2f8, `experiments/kakeya_needle_2d` (Apache-2.0).
