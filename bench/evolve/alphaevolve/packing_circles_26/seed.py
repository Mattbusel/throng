import collections, copy, dataclasses, enum, functools, itertools, logging, math, random, re, sys, time, warnings
from typing import Any, Callable, Dict, List, Mapping, Sequence, Set, Tuple, Union
import numpy as np
import scipy
import scipy.linalg as la
from scipy import integrate, optimize
import numba
from numba import njit


# --- notebook cell 9 ---
def construct_packing(num_circles):
  """Searches for the best packing of circles within a unit square to maximize sum of radii."""
  variable_name_radii = f'radii_{num_circles}'
  variable_name_centers = f'centers_{num_circles}'
  if np.random.rand() < 0.5 and variable_name_radii in globals():
    radii = globals()[variable_name_radii]
    centers = globals()[variable_name_centers]
    claimed_score = np.sum(radii)
    placed_circles_params = (centers, radii)
  else:
    centers = np.random.rand(num_circles, 2)
    radii = np.random.rand(num_circles) / 10000.0
    claimed_score = np.sum(radii)
    placed_circles_params = (centers, radii)
  best_score = 0  # placeholder, have to compute this
  best_placements_params = list(placed_circles_params).copy()
  print(f'Initial score: {best_score}, placements: {placed_circles_params}')
  return (best_placements_params[0], best_placements_params[1], best_score)
  # return initial construction for now, but this should be changed
  start_time = time.time()
  eval_count = 0
  while time.time() - start_time < 10:
    index_to_mutate = np.random.randint(0, len(placed_circles_params))

    centers[index_to_mutate] = np.random.rand(2)
    radii[index_to_mutate] = np.random.rand()
    placed_circles_params = (centers, radii)
    score = 0  # placeholder, have to compute this
    eval_count += 1
    if score > best_score:
      best_score = score
      best_placements_params = list(placed_circles_params).copy()
      print(
          f'best score: {best_score}, best_placements: {best_placements_params}'
      )
    if np.random.rand() < 0.2:
      placed_circles_params = list(best_placements_params).copy()

  print(f'Final score: {best_score}')
  print(f'Evaluations: {eval_count}')
  return (best_placements_params[0], best_placements_params[1], best_score)
