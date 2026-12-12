# Borcea's conjecture (p = 1)

Objective: **maximize** the score printed by the evaluator (`--direction max`).

## What your program must provide

`search_for_best_poly()` returning a numpy array of complex roots. `evaluate_construction(roots)` is available.

It is run by `evaluator.py` in a child process with a 120 s time limit, so keep any internal search budget well below that. These scoring functions and `np` are already in its globals.

## Prompt from the AlphaEvolve notebook (verbatim; its time budgets and helper names are the original experiment's)

**Prompt used**

Act as an expert software developer and inequality specialist specializing in creating polynomials with certain properties. You will be trying to find good examples to a complicated analysis problem.
Your task is to generate the sequence of roots of a complex polynomial, that maximizes the following evaluation function:

def evaluate_construction(roots):
  """Evaluates construction for a given set of roots (optimized).

Returns the maximum distance from each root to its closest critical point.
  """
  n = len(roots)
  if n < 15 or n > 50:
    return 0  

# Check that the max magnitude is not too large
  if np.max(np.abs(roots)) > 20:
    return 0

# Scale roots so their average modulus is less than 1
  if np.mean(np.abs(roots)) < 0.01:
    return -1
  roots = roots / np.mean(np.abs(roots))

# Check that at most half of the roots are far from the origin
  close_to_origin = np.sum(np.abs(roots) < 0.1)
  if close_to_origin > n / 2:
    return 0

critical_points = polynomial_critical_points(roots)

# Vectorized distance calculation and minimum finding
  distances = np.abs(roots[:, np.newaxis] - critical_points)  # shape (n, n-1)
  min_distances = np.min(distances, axis=1)  # shape (n,)
  max_min_distance = np.max(min_distances)

penalty = calculate_extremal_family_penalty(
      roots, critical_points, max_min_distance
  )

coeff_unity_distance = coefficient_distance_to_x_n_minus_c_family(roots)
  if coeff_unity_distance < n:
    penalty += 1.0
  else:
    penalty += 0

return max_min_distance - penalty

Your task is to write a search function that searches for the best list of roots. Your function will have 500 seconds to run, and after that it has to have returned the best construction it found. If after 500 seconds it has not returned anything, it will be terminated with negative infinity points. You may freely choose the value of n, the number of zeros. Your n must be at least 15 and at most 50 for it to receive a score.

You may code up any search method you want, and you are allowed to call the evaluate_construction() function as many times as you want. You have access to it, you don't need to code up the evaluate_construction() function.

---
Source: B. Georgiev, J. Gómez-Serrano, T. Tao, A. Z. Wagner, *Mathematical exploration and discovery at scale*, arXiv:2511.02864; https://github.com/google-deepmind/alphaevolve_repository_of_problems, commit 8f447457957deac61e28bf1676746f0753b3b2f8, `experiments/borcea_conjecture` (Apache-2.0).
