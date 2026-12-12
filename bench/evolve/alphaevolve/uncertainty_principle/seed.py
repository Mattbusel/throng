import collections, copy, dataclasses, enum, functools, itertools, logging, math, random, re, sys, time, warnings
from typing import Any, Callable, Dict, List, Mapping, Sequence, Set, Tuple, Union
import numpy as np
import scipy
import scipy.linalg as la
from scipy import integrate, optimize
import sympy
minimize = optimize.minimize


# --- notebook cell 12 ---
def get_roots(m: int) -> list[float] | np.ndarray:
  """Generate roots to for optimal Laguerre combination."""
  variable_name = f'suggested_roots_{m}'

  best_roots = np.arange(1, m + 1)

  if m == 2:
    best_roots = [5.00115031, 42.3186769]

  if np.random.rand() < 0.5 and variable_name in globals():
    best_roots = globals()[variable_name]

  curr_positions = best_roots.copy()
  best_score = get_score(best_roots)

  start_time = time.time()
  while time.time() - start_time < 10:  # Search for 100 seconds
    random_index = np.random.randint(0, len(curr_positions))
    curr_positions[random_index:] += 1e-1 * np.random.randint(-10, 10)
    curr_score = get_score(curr_positions)
    if curr_score > best_score:
      best_score = curr_score
      best_roots = curr_positions.copy()
      print(f"Best score: {best_score}")

  return best_roots
