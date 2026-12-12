# Arithmetic Kakeya conjecture, slopes {0, 1, inf}; (1,2)

Objective: **maximize** the score printed by the evaluator (`--direction max`).

## What your program must provide

`search_for_best_distributions(slope_to_avoid)` returning a joint probability matrix.

It is run by `evaluator.py` in a child process with a 240 s time limit, so keep any internal search budget well below that. These scoring functions and `np` are already in its globals.

## Prompt from the AlphaEvolve notebook (verbatim; its time budgets and helper names are the original experiment's)

**Prompt used**

Act as an expert software developer and optimization specialist specializing in creating probability distributions with certain properties.
Your task is to generate a matrix, which maximizes the following evaluation function:

@njit
def evaluate_sum_diff_conjecture_numba_part(
    joint_prob_xy, slopes_to_avoid, slope_tuple
):
  n_values = joint_prob_xy.shape[0]
  values = np.arange(1, n_values + 1)
  x_values = values
  y_values = values
  joint_prob_xy = np.clip(joint_prob_xy, 0, None)
  if np.sum(joint_prob_xy) > 0:
    joint_prob_xy /= np.sum(joint_prob_xy)
  else:
    return 0.0

lhs = calculate_slope_entropy(slope_tuple, joint_prob_xy, x_values, y_values)

max_entropy_value = 0.0
  for slope in slopes_to_avoid:
    entropy_slope = calculate_slope_entropy(
        slope, joint_prob_xy, x_values, y_values
    )
    max_entropy_value = max(max_entropy_value, entropy_slope)

denominator = max_entropy_value
  if denominator == 0:
    return 0.0  # Avoid division by zero

ratio = lhs / denominator
  return ratio

def evaluate_sum_diff_conjecture(
    joint_prob_xy, slope_tuple: Tuple[int, int]
) -> float:
  """Evaluates Sum-Difference Conjecture ratio for given joint distribution."""
  slopes_to_avoid = [(0, 1), (1, 0), (1, 2)]

return evaluate_sum_diff_conjecture_numba_part(
      joint_prob_xy, slopes_to_avoid, slope_tuple
  )

Your task is to write a search function that searches for the best matrix. Gaussians are a good baseline, but you probably should experiment with other, more general distributions (and then find the best parameters to make them work). Your function will have 1000 seconds to run, and after that it has to have returned the best lists it found. If after 1000 seconds it has not returned anything, it will be terminated with negative infinity points. All numbers in your matrix have to be positive or zero.

You may code up any search method you want, and you are allowed to call the evaluate_sum_diff_conjecture() function as many times as you want. You have access to it, you don't need to code up the evaluate_sum_diff_conjecture() function.

---
Source: B. Georgiev, J. Gómez-Serrano, T. Tao, A. Z. Wagner, *Mathematical exploration and discovery at scale*, arXiv:2511.02864; https://github.com/google-deepmind/alphaevolve_repository_of_problems, commit 8f447457957deac61e28bf1676746f0753b3b2f8, `experiments/arithmetic_kakeya_conjecture` (Apache-2.0).
