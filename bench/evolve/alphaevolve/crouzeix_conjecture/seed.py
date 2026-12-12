import collections, copy, dataclasses, enum, functools, itertools, logging, math, random, re, sys, time, warnings
from typing import Any, Callable, Dict, List, Mapping, Sequence, Set, Tuple, Union
import numpy as np
import scipy
import scipy.linalg as la
from scipy import integrate, optimize
import numba
from numba import njit


# --- notebook cell 2 ---
import itertools
import logging
import time
from scipy import integrate
import numpy as np
from scipy import optimize
import warnings
import re
from typing import Any, Callable, Mapping
import scipy.linalg as la
import numpy.polynomial.polynomial as poly
import numba
njit = numba.njit
minimize = optimize.minimize
def search_for_best_matrix_and_poly() -> tuple[np.ndarray, list[float]]:
  """Function to search for the best construction."""
  variable_name = 'best_matrix_iqhd'
  if variable_name in globals():
    matrix_a = globals()[variable_name]
  else:
    matrix_a = np.eye(15, dtype=np.complex128)

  variable_name = 'best_poly_iqhd'
  if variable_name in globals():
    p_coeffs = globals()[variable_name]
  else:
    p_coeffs = [1, 2, 3 - 1j]
  best_matrix = matrix_a.copy()
  best_poly_coefficients = p_coeffs.copy()
  best_score = evaluate_construction(matrix_a, p_coeffs, num_theta_points=1000)
  start_time = time.time()
  random_runtime = 15
  num_evals = 0
  while time.time() - start_time < random_runtime:
    num_evals += 1
    p_coeffs[np.random.randint(2)] += np.random.uniform(-1, 1)
    matrix_a[np.random.randint(2), np.random.randint(2)] += np.random.uniform(
        -1, 1
    )
    score = evaluate_construction(matrix_a, p_coeffs, num_theta_points=1000)
    if score > best_score:
      best_score = score
      best_matrix = matrix_a.copy()
      best_poly_coefficients = p_coeffs.copy()
      logging.info(score)
  logging.info(num_evals)
  return best_matrix, best_poly_coefficients
