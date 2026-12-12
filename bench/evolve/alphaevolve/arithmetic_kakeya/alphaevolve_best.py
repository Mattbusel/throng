import collections, copy, dataclasses, enum, functools, itertools, logging, math, random, re, sys, time, warnings
from typing import Any, Callable, Dict, List, Mapping, Sequence, Set, Tuple, Union
import numpy as np
import scipy
import scipy.linalg as la
from scipy import integrate, optimize
minimize = optimize.minimize

def is_positive_definite_2x2(m):
    return m[0, 0] > 0 and m[0, 0] * m[1, 1] - m[0, 1] * m[1, 0] > 0

# --- notebook cell 4 ---
def search_for_best_distributions(
    slope_to_avoid: Tuple[int, int],
) -> np.ndarray:
  """Searches for joint probability distributions maximizing the ratio."""
  a, b = slope_to_avoid
  """Searches for joint probability distributions maximizing the ratio."""
  n_values = 70
  best_joint_prob_xy = np.random.uniform(0, 1, (n_values, n_values))
  variable_name = f'best_joint_prob_xy_{slope_to_avoid[0]}_{slope_to_avoid[1]}'
  if np.random.rand() < 0.5 and variable_name in globals():
    best_joint_prob_xy = globals()[variable_name]

  joint_prob_xy = best_joint_prob_xy.copy()
  joint_prob_xy /= np.sum(joint_prob_xy)

  best_score = evaluate_sum_diff_conjecture(joint_prob_xy, slope_to_avoid)
  start_time = time.time()
  x = np.linspace(0, n_values, n_values)
  y = np.linspace(0, n_values, n_values)
  xv, yv = np.meshgrid(x, y)
  positions = np.stack((xv, yv), axis=-1)

  def objective_function_single(params):
    mean1 = params[:2]
    cov1 = np.array([[params[2], params[3]], [params[3], params[4]]])

    if not is_positive_definite_2x2(cov1):
      return float('inf')

    rv1 = multivariate_normal(mean1, cov1)
    joint_prob_xy = rv1.pdf(positions)
    joint_prob_xy = np.maximum(joint_prob_xy, 0)
    joint_prob_xy /= np.sum(joint_prob_xy)

    score = evaluate_sum_diff_conjecture(joint_prob_xy, slope_to_avoid)
    return -score
  bounds_single = [
      (0, n_values),  # mean1_x
      (0, n_values),  # mean1_y
      (0.1, 10),    # cov1_xx
      (-5, 5),      # cov1_xy
      (0.1, 10),    # cov1_yy
  ]

  result = optimize.differential_evolution(objective_function_single, bounds_single, maxiter=5, popsize=5, tol=0.01, mutation=(0.5, 1), recombination=0.7, seed=42)
  x = np.linspace(0, n_values, n_values)
  y = np.linspace(0, n_values, n_values)
  xv, yv = np.meshgrid(x, y)
  positions = np.stack((xv, yv), axis=-1)

  def gaussian_objective(params, num_gaussians, current_joint_prob_xy=None):
    joint_prob_xy = np.zeros((n_values, n_values)) if current_joint_prob_xy is None else current_joint_prob_xy
    weight_sum = 0.0

    for i in range(num_gaussians):
      mean = params[i*5 : i*5 + 2]
      cov = np.array([[params[i*5 + 2], params[i*5 + 3]], [params[i*5 + 3], params[i*5 + 4]]])

      if not is_positive_definite_2x2(cov):
         return float('inf')

      rv = multivariate_normal(mean, cov)
      if num_gaussians == 1:
         weight = 1.0
      elif i==0:
        weight = params[5*num_gaussians]
      else:
        weight = 1.0 - params[5*num_gaussians]

      joint_prob_xy += weight * rv.pdf(positions)
      if num_gaussians > 1:
        weight_sum += weight

    # perturbation fallback - add small gaussian noise when we are doing a full search
    if current_joint_prob_xy is None:
      row = np.random.randint(0, n_values)
      col = np.random.randint(0, n_values)
      joint_prob_xy[row, col] += np.random.normal(0, 0.02)


    joint_prob_xy = np.maximum(joint_prob_xy, 0)
    joint_prob_xy /= np.sum(joint_prob_xy)

    score = evaluate_sum_diff_conjecture(joint_prob_xy, slope_to_avoid)
    return -score


  bounds_single = [
      (0, n_values),  # mean1_x
      (0, n_values),  # mean1_y
      (0.1, 10),    # cov1_xx
      (-5, 5),      # cov1_xy
      (0.1, 10),    # cov1_yy
  ]

  bounds_double = [
      (0, n_values),  # mean1_x
      (0, n_values),  # mean1_y
      (0.1, 10),    # cov1_xx
      (-5, 5),      # cov1_xy
      (0.1, 10),    # cov1_yy
      (0.001, 0.999), # weight1
      (0, n_values),  # mean2_x
      (0, n_values),  # mean2_y
      (0.1, 10),    # cov2_xx
      (-5, 5),      # cov2_xy
      (0.1, 10),    # cov2_yy
  ]

  bounds = [bounds_single, bounds_double]

  for num_gaussians in range(1, 3):

    if num_gaussians == 1:
        nparams = 5
    elif num_gaussians == 2 :
        nparams = 11

    current_bounds = bounds_single if num_gaussians == 1 else bounds_double

    result = optimize.differential_evolution(
      lambda params: gaussian_objective(params, num_gaussians),
        current_bounds,
        maxiter=max(5, int(30 * (990 - (time.time() - start_time)) / 990)),
        popsize=max(5, int(20 * (990 - (time.time() - start_time)) / 990)),
      tol=0.01,
      mutation=(0.5, 1),
      recombination=0.7,
      seed=42
    )

    if result.success:
        params = result.x
        score  = -gaussian_objective(params, num_gaussians)
        if score > best_score:
          best_score = score
          best_joint_prob_xy = ((-1)*gaussian_objective(params, num_gaussians, np.zeros((n_values, n_values)),  ) )
          print(f'Improved SD Ratio (Joint, {num_gaussians} Gaussian): {score:.4f}')

    if time.time() - start_time > 990:
        break

  return best_joint_prob_xy
