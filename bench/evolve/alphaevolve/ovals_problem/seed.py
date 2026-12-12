import collections, copy, dataclasses, enum, functools, itertools, logging, math, random, re, sys, time, warnings
from typing import Any, Callable, Dict, List, Mapping, Sequence, Set, Tuple, Union
import numpy as np
import scipy
import scipy.linalg as la
from scipy import integrate, optimize


# --- notebook cell 2 (verbatim) ---
# @title Examples of initial programs


def get_values(
    n: int,
) -> list[
    list[float] | np.ndarray, list[float] | np.ndarray, list[float] | np.ndarray
]:

  return (
      list(np.cos(np.linspace(0, 2 * np.pi, 2 * j + 1))[:-1]),
      list(np.sin(np.linspace(0, 2 * np.pi, 2 * j + 1))[:-1]),
      list(np.ones(2 * j + 1)),
  )



def get_values(
    n: int,
) -> list[
    list[float] | np.ndarray, list[float] | np.ndarray, list[float] | np.ndarray
]:
  """Generate functions to optimize ratio."""
  variable_name = f'suggested_values_{n}'
  best_values = [
      list(np.linspace(0, 2 * np.pi, n + 1)[:-1] ** 2 + 1.234),
      list(np.linspace(0, 2 * np.pi, n + 1)[:-1] - 2.345),
      list(np.linspace(0, 2 * np.pi, n + 1)[:-1] - 3.456),
  ]

  if np.random.rand() < 0.5 and variable_name in globals():
    best_values = globals()[variable_name]

  curr_values = best_values.copy()
  best_score = get_score(*best_values)

  start_time = time.time()

  while time.time() - start_time < 20:  # Search for 100 seconds
    # Mutate best construction
    random_index = np.random.randint(0, len(curr_values))
    curr_values[random_index:] += 1e-1 * np.random.randint(-10, 10)
    curr_score = get_score(n, curr_values)
    if curr_score  best_score:
      best_score = curr_score
      best_values = curr_values.copy()
      print(f"Best score: {curr_score}")
  return best_values
