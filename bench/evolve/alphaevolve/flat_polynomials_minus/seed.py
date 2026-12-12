import collections, copy, dataclasses, enum, functools, itertools, logging, math, random, re, sys, time, warnings
from typing import Any, Callable, Dict, List, Mapping, Sequence, Set, Tuple, Union
import numpy as np
import scipy
import scipy.linalg as la
from scipy import integrate, optimize
minimize = optimize.minimize


# --- notebook cell 3 ---
import time
def get_coefficients(n: int) -> list[float] | np.ndarray:
  """Generate coefficients to optimize polynomial score."""
  variable_name = f'suggested_coefficients_{n}'
  best_coefficients = np.ones(n)

  if np.random.rand() < 0.5 and variable_name in globals():
    best_coefficients = globals()[variable_name]

  curr_coefficients = best_coefficients.copy()
  best_score = get_c_minus_score(best_coefficients)

  start_time = time.time()

  while time.time() - start_time < 10:  # Search for 100 seconds
    # Mutate best construction
    random_index = np.random.randint(0, len(curr_coefficients))
    curr_coefficients[random_index:] *= -1

    curr_score = get_c_minus_score(curr_coefficients)
    if curr_score > best_score:
      best_score = curr_score
      best_coefficients = curr_coefficients.copy()
      print(f'Best score: {curr_score}')
  return best_coefficients
