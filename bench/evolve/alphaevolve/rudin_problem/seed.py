import collections, copy, dataclasses, enum, functools, itertools, logging, math, random, re, sys, time, warnings
from typing import Any, Callable, Dict, List, Mapping, Sequence, Set, Tuple, Union
import numpy as np
import scipy
import scipy.linalg as la
from scipy import integrate, optimize
import sympy
minimize = optimize.minimize


# --- notebook cell 4 ---
import collections
import time
from typing import Any, Dict, Tuple, Union
import numpy as np
import scipy
import sympy
def get_coefficients(k: int) -> list[float]:
  """Generate coefficients to minimize the norm ratio."""

  variable_name = "suggested_coeffs_" + str(k)
  best_coeffs = []
  best_coeffs.append(np.random.randn())
  for _ in range(1, k + 1):
    best_coeffs.append(np.random.randn())
    best_coeffs.append(np.random.randn())

  if np.random.rand() < 0.5 and variable_name in globals():
    best_coeffs = globals()[variable_name]

  best_coeffs = np.array(best_coeffs)
  curr_coeffs = best_coeffs.copy()
  best_score = get_score(best_coeffs)

  start_time = time.time()

  while time.time() - start_time < 10:
    random_index = np.random.randint(0, len(curr_coeffs))
    curr_coeffs[random_index:] += 1e-1 * np.random.randint(-10, 10)

    curr_score = get_score(curr_coeffs)
    if curr_score > best_score:
      best_score = curr_score
      best_coeffs = curr_coeffs.copy()

  # Wrong shape of coefficients.
  if len(best_coeffs) != 2 * k + 1:
    best_coeffs = np.ones(2 * k + 1)
  # Degenerate coefficients.
  if np.max(np.abs(best_coeffs)) < 1e-3:
    best_coeffs = np.ones(2 * k + 1)
  return best_coeffs
