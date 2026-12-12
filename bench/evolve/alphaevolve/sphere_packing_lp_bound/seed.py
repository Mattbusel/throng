import collections, copy, dataclasses, enum, functools, itertools, logging, math, random, re, sys, time, warnings
from typing import Any, Callable, Dict, List, Mapping, Sequence, Set, Tuple, Union
import numpy as np
import scipy
import scipy.linalg as la
from scipy import integrate, optimize
import sympy


# --- notebook cell 5 ---
suggested_roots = np.array([1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11])
def get_roots(m: int, n: int) -> list[float] | np.ndarray:
  """Generate roots to for optimal Laguerre combination."""
  variable_name = f'suggested_roots_{m}'
  best_roots = list(np.arange(1, m + 1) + n)

  if np.random.rand() < 0.5 and variable_name in globals():
    best_roots = globals()[variable_name]

  curr_positions = best_roots.copy()
  best_score = get_score(m, n, best_roots)

  start_time = time.time()
  while time.time() - start_time < 10:  # Search for 100 seconds
    random_index = np.random.randint(0, len(curr_positions))
    curr_positions[random_index:] += 1e-1 * np.random.randint(-10, 10)
    curr_score = get_score(n, curr_positions)
    if curr_score > best_score:
      best_score = curr_score
      best_roots = curr_positions.copy()
      print(f"Best score: {curr_score}")

  return best_roots
