# Minimal triangle density in graphs

Objective: **maximize** the score printed by the evaluator (`--direction max`).

## What your program must provide

`search_for_solutions(max_length)` returning many lists of vertex weights of length max_length = 20.

It is run by `evaluator.py` in a child process with a 60 s time limit, so keep any internal search budget well below that. These scoring functions and `np` are already in its globals.

## Prompt from the AlphaEvolve notebook (verbatim; its time budgets and helper names are the original experiment's)

**Prompt used**

You are an expert in optimization. You are given a particularly challenging task: you are given one parameter, 'max_length', and your task is to create a python or numpy array containing many lists of length 'max_length'. Each of these lists will be the solution to a secret optimization problem. All numbers have to be between 0 and 1. You don't know what exactly these optimization problems are, but they are closely related, and changing one list will affect the score of the others.

You are expected to return on the order of about 1000 lists. It will be hard to optimize these lists one by one. Instead you should generate many lists at once using parametrized families, and optimize these functions and the parameters therein. Here is an example of a parametrized family generating function:
```
def create_parametrized_family_1(
    param_1_min,
    param_1_max,
    param_2_min,
    param_2_max,
    param_1_step,
    param_2_step,
    max_length,
):
  """Creates a family of solutions based on two parameters.

Args:
    param_1_min: Minimum value for the first parameter.
    param_1_max: Maximum value for the first parameter.
    param_2_min: Minimum value for the second parameter.
    param_2_max: Maximum value for the second parameter.
    param_1_step: Step size for the first parameter.
    param_2_step: Step size for the second parameter.
    max_length: The desired length of each solution.

Returns:
    A 2D numpy array of shape (N, max_length) where N is the number of
    parameter combinations. Each row is a solution based on the parameter
    values, padded with zeros to reach max_length.
  """

solutions = []
  for param_1 in np.arange(param_1_min, param_1_max, param_1_step):
    for param_2 in np.arange(param_2_min, param_2_max, param_2_step):
      solution = [param_1, param_1, param_2, param_1 + param_2]
      # pad it with zeros until it reaches max_length
      solution += [0] * (max_length - len(solution))
      solution = solution / np.sum(solution)
      solutions.append(solution)
  return np.array(solutions)
```
This parametrized family is not suitable for the problem, some other parametrization will be needed. You will have to guess the right form, but you can expect it to be something reasonably simple. You should use more than just the first 4 entries in each list.

Your final solution will be evaluated by
an evaluation function that looks like this, with the helper functions implemented elsewhere in the code but inaccessible for us:

```
def get_score(solutions, num_problems, max_length):
  """Returns the score for the given solutions."""
  if len(solutions) > 100:
    solutions = solutions[:100]
  solutions = np.array(solutions)
  if len(solutions) != num_problems:
    return -10_000_000

for i, solution in enumerate(solutions):
    if len(solution) != max_length:
      return -10_000_001
    if not all(isinstance(x, float) for x in solution):
      return -10_000_002
    if not all(0 <= x <= 1 for x in solution):
      return -10_000_003
    if np.sum(solution) < 1e-7:
      return -10_000_004
    solutions[i] = solution / np.sum(solution)

edge_densities, triangle_densities = sum_pairwise_triple_products_batch(
      solutions
  )
  if np.any(np.isnan(edge_densities)) or np.any(np.isnan(triangle_densities)):
    return -10_000_005

area, max_gap_in_range = analyze_density_curve(
      edge_densities, triangle_densities
  )
  return -(area + 10 * max_gap_in_range)
```
You may code up any search method you want, and you are allowed to call the
get_score() function as many times as you want. You have
access to it; you don't need to code up the get_score()
function. You want the score it gives you to be as high (as least negative) as
possible!

Your task is to write a search function that searches for the best solution, which should be assembled from several parametrized families. Your function will have 200 seconds to run, and after that, it has
to have returned the best construction it found. If after 200 seconds it has
not returned anything, it will be terminated with negative infinity points.

---
Source: B. Georgiev, J. Gómez-Serrano, T. Tao, A. Z. Wagner, *Mathematical exploration and discovery at scale*, arXiv:2511.02864; https://github.com/google-deepmind/alphaevolve_repository_of_problems, commit 8f447457957deac61e28bf1676746f0753b3b2f8, `experiments/edges_vs_triangles` (Apache-2.0).
