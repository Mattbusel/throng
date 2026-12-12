import collections, copy, dataclasses, enum, functools, itertools, logging, math, random, re, sys, time, warnings
from typing import Any, Callable, Dict, List, Mapping, Sequence, Set, Tuple, Union
import numpy as np
import numba
from numba import njit


# --- notebook cell 4 ---
import itertools
import logging
import time
import numpy as np
import random
import re
from typing import Callable, Mapping
from typing import Any, List, Tuple, Dict
from numba import njit
@njit(cache=True)
def are_five_points_cospherical_numba(points):
  matrix = np.zeros((5, 5), dtype=np.float64)
  for i in range(5):
    p = points[i]
    matrix[i, 0] = p[0]
    matrix[i, 1] = p[1]
    matrix[i, 2] = p[2]
    matrix[i, 3] = p[0] ** 2 + p[1] ** 2 + p[2] ** 2
    matrix[i, 4] = 1
  det = np.linalg.det(matrix)
  return abs(det) < 1e-9
@njit(cache=True)
def can_add_numba_loop(existing_points_arr, p_new):
  """Checks if a new point can be added by running the entire

  combination loop inside Numba.
  """
  num_points = len(existing_points_arr)
  if num_points < 4:
    return True

  points_to_check = np.zeros((5, 3), dtype=np.int64)
  points_to_check[4] = p_new

  for i in range(num_points):
    for j in range(i + 1, num_points):
      for k in range(j + 1, num_points):
        for l in range(k + 1, num_points):
          points_to_check[0] = existing_points_arr[i]
          points_to_check[1] = existing_points_arr[j]
          points_to_check[2] = existing_points_arr[k]
          points_to_check[3] = existing_points_arr[l]
          if are_five_points_cospherical_numba(points_to_check):
            return False
  return True
class SphereFreeSet:
  """A class to maintain a sphere-free set, optimized with Numba."""

  def __init__(self, n: int):
    self.n = n
    # Start with an empty NumPy array for efficient Numba interoperability.
    self.points_arr = np.empty((0, 3), dtype=np.int64)

  def add_point(self, p: Tuple[int, int, int]) -> bool:
    """Adds a point to the set if it doesn't violate the condition."""
    p_arr = np.array(p, dtype=np.int64)
    # Call the high-performance Numba function for the check.
    if can_add_numba_loop(self.points_arr, p_arr):
      # Append the new point to our NumPy array.
      self.points_arr = np.vstack([self.points_arr, p_arr])
      return True
    return False

  def get_points_list(self) -> List[Tuple[int, int, int]]:
    """Converts the NumPy array back to a list of tuples for the output."""
    # THE FIX: Explicitly cast NumPy integers to Python integers.
    return [tuple(map(int, p)) for p in self.points_arr]
def search_for_best_construction(n: int) -> List[Tuple[int, int, int]]:
  """Finds a large set of points in an n x n x n grid with no 5 co-spherical

  points using a Numba-accelerated randomized greedy search.
  """
  start_time = time.time()
  time_limit = 10  # IMPORTANT: we MUST change this to 1995

  all_points = list(itertools.product(range(n), range(n), range(n)))
  best_construction = []

  # Pre-compile the Numba function with a dummy call to avoid a delay on the first real call.
  dummy_points = np.array(
      [[0, 0, 0], [1, 1, 1], [2, 2, 2], [3, 3, 3]], dtype=np.int64
  )
  dummy_new = np.array([4, 4, 4], dtype=np.int64)
  can_add_numba_loop(dummy_points, dummy_new)

  trial_num = 0
  while time.time() - start_time < time_limit:
    trial_num += 1
    current_set = SphereFreeSet(n)
    random.shuffle(all_points)

    points_checked = 0
    for p in all_points:
      points_checked += 1
      if current_set.add_point(p):
        pass

      if time.time() - start_time >= time_limit:
        break

    if len(current_set.points_arr) > len(best_construction):
      best_construction = current_set.get_points_list()
      # The original logging is also good, let's keep it.
      logging.info(
          f'New best construction found with size: {len(best_construction)}'
      )

  return best_construction
