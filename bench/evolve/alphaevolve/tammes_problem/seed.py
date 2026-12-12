import collections, copy, dataclasses, enum, functools, itertools, logging, math, random, re, sys, time, warnings
from typing import Any, Callable, Dict, List, Mapping, Sequence, Set, Tuple, Union
import numpy as np
import scipy
import scipy.linalg as la
from scipy import integrate, optimize


# --- notebook cell 2 ---
import numpy as np
def get_positions(n: int) -> np.ndarray:
  """Generate positions to minimize the area of the union."""
  variable_name = f"suggested_positions_{n}"
  best_positions = np.random.randn(n, 3)

  if np.random.rand() < 0.5 and variable_name in globals():
    best_positions = globals()[variable_name]

  curr_positions = best_positions.copy()
  best_score = get_score(best_positions)

  start_time = time.time()

  while time.time() - start_time < 10:
    random_index = np.random.randint(0, len(curr_positions))
    curr_positions[random_index:] += 1e-1 * np.random.randint(-10, 10)

    curr_score = get_score(curr_positions)
    if curr_score > best_score:
      best_score = curr_score
      best_positions = curr_positions.copy()
  return best_positions
