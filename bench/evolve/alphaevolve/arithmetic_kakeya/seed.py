import collections, copy, dataclasses, enum, functools, itertools, logging, math, random, re, sys, time, warnings
from typing import Any, Callable, Dict, List, Mapping, Sequence, Set, Tuple, Union
import numpy as np
import scipy
import scipy.linalg as la
from scipy import integrate, optimize
minimize = optimize.minimize


# --- notebook cell 2 ---
import itertools
import logging
import time
from scipy import integrate
import numpy as np
from scipy import optimize
import warnings
import re
from typing import Any, Callable, Mapping, List, Tuple
import scipy.linalg as la
import numpy.polynomial.polynomial as poly
import collections
minimize = optimize.minimize
def search_for_best_distributions(
    slope_to_avoid: Tuple[int, int],
) -> np.ndarray:
  """Searches for joint probability distributions maximizing the ratio."""
  a, b = slope_to_avoid
  best_joint_prob_xy = np.random.uniform(0, 1, (83, 83))
  # zero out all (x, y) entries where x is not divisible by a or y is not
  # divisible by a
  y_not_divisible_by_a = np.arange(83) % a != 0
  x_not_divisible_by_b = np.arange(83) % b != 0

  mask_83 = (
      x_not_divisible_by_b[:, np.newaxis] | y_not_divisible_by_a[np.newaxis, :]
  )
  best_joint_prob_xy[mask_83] = 0.0

  # Initialize joint_prob_xy with best joint_prob_xy found so far, from above
  # This is to ensure that the search starts from a good starting point
  # But we don't want to always do this, to avoid being stuck in local optima
  variable_name = f'best_joint_prob_xy_{slope_to_avoid[0]}_{slope_to_avoid[1]}'
  if np.random.rand() < 0.5 and variable_name in globals():
    best_joint_prob_xy = globals()[variable_name]

  joint_prob_xy = best_joint_prob_xy.copy()
  joint_prob_xy /= np.sum(joint_prob_xy)

  best_score = evaluate_sum_diff_conjecture(joint_prob_xy, slope_to_avoid)
  start_time = time.time()
  eval_count = 0

  while time.time() - start_time < 30:  # Search for 100 seconds
    # Greedy search: adjust a random cell and keep the change if it
    # improves the score

    # We only consider cells (x, y) where x is divisible by b and y is divisible
    # by a

    row_index = np.random.randint((joint_prob_xy.shape[0] // b) * b)
    col_index = np.random.randint((joint_prob_xy.shape[1] // a) * a)
    joint_prob_xy[row_index, col_index] += np.random.normal(0, 0.05)
    joint_prob_xy = np.maximum(joint_prob_xy, 0)
    joint_prob_xy /= np.sum(joint_prob_xy)

    score = evaluate_sum_diff_conjecture(joint_prob_xy, slope_to_avoid)
    eval_count += 1
    if score > best_score:
      best_score = score
      best_joint_prob_xy = joint_prob_xy.copy()
      print(f'Improved SD Ratio (Joint): {score:.4f}')

    if np.random.rand() < 0.5:
      joint_prob_xy = best_joint_prob_xy.copy()

    if np.random.rand() < 0.2:
      joint_prob_xy = np.random.uniform(0, 1, (83, 83))
      joint_prob_xy[mask_83] = 0.0

  return best_joint_prob_xy
