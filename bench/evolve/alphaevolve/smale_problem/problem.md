# Smale's problem

Objective: **maximize** the score printed by the evaluator (`--direction max`).

## What your program must provide

`search_for_best_poly()` returning a numpy array of at least 10 complex roots.

It is run by `evaluator.py` in a child process with a 120 s time limit, so keep any internal search budget well below that. These scoring functions and `np` are already in its globals.

## Prompt from the AlphaEvolve notebook (verbatim; its time budgets and helper names are the original experiment's)

**Prompt used**

Act as an expert software developer and inequality specialist specializing in creating polynomials with certain properties. You will be trying to find good examples to a complicated analysis problem.
Your task is to generate the sequence of roots of a complex polynomial, that maximizes the following evaluation function:

def evaluate_smale_conjecture(roots, grid_size):
  """Evaluates Smale's conjecture using a grid of test points.

Args:
    roots: Roots of the polynomial.
    grid_size: Number of points along each axis for the grid in [-2, 2] x [-2, 2].

Returns:
    Maximum Smale ratio found on the grid.
  """
  n = len(roots)
  if n < 10:
    return 0  # Conjecture is for degree n >= 2

coeffs = polynomial_roots_to_coeffs(roots)
  derivative_coeffs = polynomial_coeffs_to_derivative_coeffs(coeffs)
  critical_points = polynomial_critical_points(roots)

max_ratio = 0.0

# Create grid of test points in [-2, 2] x [-2, 2]
  x_vals = np.linspace(-2, 2, grid_size)
  y_vals = np.linspace(-2, 2, grid_size)
  z_grid = np.array([x + 1j * y for x in x_vals for y in y_vals])

for z in z_grid:
    # Ensure f'(z) is not zero
    f_prime_z = np.polyval(derivative_coeffs, z)
    if np.isclose(f_prime_z, 0):
      continue

min_smale_ratio_for_z = float('inf')

for xi in critical_points:
  numerator = np.abs(np.polyval(coeffs, z) - np.polyval(coeffs, xi))
  denominator = np.abs(z - xi) * np.abs(f_prime_z)

  if np.isclose(denominator, 0):
    continue
  smale_ratio = numerator / denominator
  min_smale_ratio_for_z = min(min_smale_ratio_for_z, smale_ratio)

max_ratio = max(max_ratio, min_smale_ratio_for_z)
return max_ratio

Your task is to write a search function that searches for the best list of roots. Your function will have 500 seconds to run, and after that it has to have returned the best construction it found. If after 500 seconds it has not returned anything, it will be terminated with negative infinity points. You may freely choose the value of n, the number of zeros. To find a counterexample where the final score is greater than 1, you will likely have to look in the n ~ 10-12 range. Your n must be at least 10 for it to receive a score.

You may code up any search method you want, and you are allowed to call the evaluate_smale_conjecture() function as many times as you want. You have access to it, you don't need to code up the evaluate_smale_conjecture() function.

---
Source: B. Georgiev, J. Gómez-Serrano, T. Tao, A. Z. Wagner, *Mathematical exploration and discovery at scale*, arXiv:2511.02864; https://github.com/google-deepmind/alphaevolve_repository_of_problems, commit 8f447457957deac61e28bf1676746f0753b3b2f8, `experiments/smale_problem` (Apache-2.0).
