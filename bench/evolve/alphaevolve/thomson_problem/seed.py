import collections, copy, dataclasses, enum, functools, itertools, logging, math, random, re, sys, time, warnings
from typing import Any, Callable, Dict, List, Mapping, Sequence, Set, Tuple, Union
import numpy as np
import scipy
import scipy.linalg as la
from scipy import integrate, optimize


# --- notebook cell 3 ---
def get_positions(n: int):
  """Generates random points approximately uniformly on a unit sphere."""
  best_positions = np.random.randn(n, 3)  # Standard normal distribution in 3D

  curr_positions = best_positions.copy()
  best_score = get_score(best_positions)

  start_time = time.time()

  while time.time() - start_time < 10:  # Search for 100 seconds
    # Mutate best construction
    random_index = np.random.randint(0, len(curr_positions))
    curr_positions[random_index:] += 1e-1 * np.random.randint(-10, 10)

    curr_score = get_score(n, curr_positions)
    if curr_score > best_score:
      best_score = curr_score
      best_positions = curr_positions.copy()
      print(f"Best score: {curr_score}")
  return best_positions
