import collections, copy, dataclasses, enum, functools, itertools, logging, math, random, re, sys, time, warnings
from typing import Any, Callable, Dict, List, Mapping, Sequence, Set, Tuple, Union
import numpy as np
import scipy
import scipy.linalg as la
from scipy import integrate, optimize
minimize = optimize.minimize


# --- notebook cell 26 ---
import numpy as np
import time
def search_for_best_sequence() -> list[float]:
  """Function to search for the best coefficient sequence."""
  variable_name = 'best_sequence_prev'
  if np.random.rand() < 0.5 and variable_name in globals():
    best_sequence = globals()[variable_name]
  else:
    best_sequence = [np.random.random()] * np.random.randint(100,1000)
  curr_sequence = best_sequence.copy()
  best_score = np.inf
  start_time = time.time()
  while time.time() - start_time < 10:
    h_function = get_good_direction_to_move_into(curr_sequence)
    if h_function is None:
      curr_sequence[1] = (curr_sequence[1] + np.random.rand()) % 1
    else:
      curr_sequence = h_function

    curr_score = evaluate_sequence(curr_sequence)
    if curr_score < best_score:
      best_score = curr_score
      best_sequence = curr_sequence

  return best_sequence
from scipy import optimize
linprog = optimize.linprog
def get_good_direction_to_move_into(
    sequence: list[float],
) -> list[float] | None:
  """Returns the direction to move into the sequence."""
  n = len(sequence)
  sum_sequence = np.sum(sequence)
  normalized_sequence = [x * np.sqrt(2 * n) / sum_sequence for x in sequence]
  rhs = np.max(np.convolve(normalized_sequence, normalized_sequence))
  g_fun = solve_convolution_lp(normalized_sequence, rhs)
  if g_fun is None:
    return None
  sum_sequence = np.sum(g_fun)
  normalized_g_fun = [x * np.sqrt(2 * n) / sum_sequence for x in g_fun]
  t = 0.01
  new_sequence = [
      (1 - t) * x + t * y for x, y in zip(sequence, normalized_g_fun)
  ]
  return new_sequence
def solve_convolution_lp(f_sequence, rhs):
  """Solves the convolution LP for a given sequence and RHS."""
  n = len(f_sequence)
  c = -np.ones(n)
  a_ub = []
  b_ub = []
  for k in range(2 * n - 1):
    row = np.zeros(n)
    for i in range(n):
      j = k - i
      if 0 <= j < n:
        row[j] = f_sequence[i]
    a_ub.append(row)
    b_ub.append(rhs)

  # Non-negativity constraints: b_i >= 0
  a_ub_nonneg = -np.eye(n)  # Negative identity matrix for b_i >= 0
  b_ub_nonneg = np.zeros(n)  # Zero vector

  a_ub = np.vstack([a_ub, a_ub_nonneg])
  b_ub = np.hstack([b_ub, b_ub_nonneg])

  result = linprog(c, A_ub=a_ub, b_ub=b_ub)

  if result.success:
    g_sequence = result.x
    return g_sequence
  else:
    print('LP optimization failed.')
    return None
