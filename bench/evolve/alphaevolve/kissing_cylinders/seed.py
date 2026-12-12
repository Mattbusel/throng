import collections, copy, dataclasses, enum, functools, itertools, logging, math, random, re, sys, time, warnings
from typing import Any, Callable, Dict, List, Mapping, Sequence, Set, Tuple, Union
import numpy as np
import numba
from numba import njit


# --- notebook cell 1 ---
@njit
def _normalize_vector_numba(v: np.ndarray) -> np.ndarray:
    """Normalizes a vector. Returns a zero vector if input is zero vector."""
    norm = np.linalg.norm(v)
    if norm < 1e-9: # Threshold for zero vector
        # Return a random unit vector as a fallback, or handle as error
        # For simplicity here, returning a fixed axis if this happens during mutation.
        # During init, we'd regenerate.
        fallback_v = np.zeros_like(v)
        if fallback_v.shape[0] > 0:
            fallback_v[0] = 1.0
        return fallback_v
    return v / norm
@njit
def _random_unit_vector_numba(dim: int) -> np.ndarray:
    """Generates a random unit vector in 'dim' dimensions."""
    v = np.empty(dim, dtype=np.float64)
    for i in range(dim):
        v[i] = np.random.normal(0,1) # Gaussian distribution
    return _normalize_vector_numba(v)
@njit
def _standardize_point_on_axis_numba(p: np.ndarray, v: np.ndarray) -> np.ndarray:
    """Given a point p and a unit direction vector v, returns the point on the line (p,v)
    that is closest to the origin. This point p_std satisfies p_std · v = 0."""
    # v must be a unit vector for this formula
    return p - np.dot(p, v) * v

# --- notebook cell 6 ---
import itertools
import logging
import time
import numpy as np
import warnings
import random
import re
from typing import Callable, Mapping
from typing import Any, List, Tuple, Dict
import collections
import copy
import math
import numba
njit = numba.njit
def evolve_me(num_cylinders: int) -> List[Tuple[np.ndarray, np.ndarray]]:
  """Searches for the best arrangement of cylinders.

  Cylinder parameters are (P, v) where P is a point on the axis (closest to
  origin) and v is the unit direction vector of the axis.
  """
  initial_search_radius: float = 5.0
  mutation_scale_p: float = 0.1
  mutation_scale_v: float = 0.1
  runtime_seconds: int = 10
  DIMENSION = 3  # Fixed for 3D space
  TARGET_AXIS_DISTANCE = 2.0  # For unit radius cylinders to be tangent

  # Try to load previous best configuration
  variable_name = f'cylinder_config_c_{num_cylinders}'

  current_cylinders: List[Tuple[np.ndarray, np.ndarray]] = []

  # This global access pattern is typical for AlphaEvolve to reuse prior results.
  if np.random.rand() < 0.99 and variable_name in globals():
    try:
      loaded_config = list(globals()[variable_name])
      if isinstance(loaded_config, list):
        for p_raw, v_raw in loaded_config:
          p = np.array(p_raw, dtype=float)
          v = np.array(v_raw, dtype=float)

          if p.shape != (DIMENSION,) or v.shape != (DIMENSION,):
            # Data corruption or wrong format, re-initialize
            current_cylinders = []
            break

          v = _normalize_vector_numba(v)  # Ensure v is unit
          p = _standardize_point_on_axis_numba(p, v)  # Ensure P is standardized
          current_cylinders.append((p, v))

        if not current_cylinders:  # If break happened
          print(f'Failed to load or parse {variable_name}, re-initializing.')
      else:  # Not a list, re-initialize
        print(f'Loaded {variable_name} is not a list, re-initializing.')
        current_cylinders = []

    except Exception as e:  # Broad catch for any parsing/conversion issues
      print(f'Error loading {variable_name}: {e}. Re-initializing.')
      current_cylinders = []

  # Initialize or complete cylinder list if needed
  if len(current_cylinders) < num_cylinders:
    num_to_add = num_cylinders - len(current_cylinders)
    for _ in range(num_to_add):
      p_init = (np.random.rand(DIMENSION) - 0.5) * 2 * initial_search_radius
      v_init = _random_unit_vector_numba(DIMENSION)
      p_init = _standardize_point_on_axis_numba(p_init, v_init)
      current_cylinders.append((p_init, v_init))
  elif len(current_cylinders) > num_cylinders:
    current_cylinders = current_cylinders[:num_cylinders]

  # Use Numba typed list for performance in score calculation
  # Note: This conversion happens once. If current_cylinders is modified,
  # it might need to be reconverted or ensure modifications maintain type.
  # Deepcopy ensures that internal numpy arrays are also copied.
  # However, Numba typed lists handle Python lists of NumPy arrays directly.

  # The `calculate_arrangement_score_numba` expects a list of tuples of numpy arrays.
  # `current_cylinders` is already in this format. Numba will JIT compile based on this.

  best_cylinders = copy.deepcopy(current_cylinders)
  # Use Numba compiled function for scoring
  best_score = calculate_arrangement_score_numba(
      numba.typed.List(best_cylinders), TARGET_AXIS_DISTANCE
  )

  current_score = best_score
  print(f'Initial score: {best_score:.4f}')

  start_time = time.time()
  eval_count = 0
  max_evals_or_time = runtime_seconds  # Use time for termination

  while time.time() - start_time < max_evals_or_time:
    candidate_cylinders = copy.deepcopy(current_cylinders)  # Work on a copy

    idx_to_mutate = np.random.randint(0, num_cylinders)
    p_old, v_old = candidate_cylinders[idx_to_mutate]

    # Mutate either P or v
    if np.random.rand() < 0.5:  # Mutate P
      p_perturbation = (np.random.rand(DIMENSION) - 0.5) * 2 * mutation_scale_p
      p_new = p_old + p_perturbation
      v_new = v_old
    else:  # Mutate v
      v_perturbation = (np.random.rand(DIMENSION) - 0.5) * 2 * mutation_scale_v
      v_new = v_old + v_perturbation
      v_new = _normalize_vector_numba(v_new)  # Ensure still unit vector
      p_new = p_old

    # Standardize P according to the (potentially new) v
    p_new = _standardize_point_on_axis_numba(p_new, v_new)
    candidate_cylinders[idx_to_mutate] = (p_new, v_new)

    # Score the candidate
    score = calculate_arrangement_score_numba(
        numba.typed.List(candidate_cylinders), TARGET_AXIS_DISTANCE
    )
    eval_count += 1

    # Simple hill climbing / simulated annealing acceptance
    if score > current_score:  # Found a better or equally good configuration
      current_cylinders = copy.deepcopy(candidate_cylinders)
      current_score = score
      if score > best_score:
        best_score = score
        best_cylinders = copy.deepcopy(candidate_cylinders)
        print(f'New best score: {best_score:.4f} (evals: {eval_count})')
    elif (
        np.random.rand() < 0.01
    ):  # Small chance to jump even if worse (helps escape local optima)
      # This is a very basic SA-like step. Could be more sophisticated.
      current_cylinders = copy.deepcopy(candidate_cylinders)
      current_score = score

    # Periodically revert to best to focus search if stuck
    if (
        np.random.rand() < 0.1 and eval_count % 100 == 0
    ):  # Less frequent reversion
      current_cylinders = copy.deepcopy(best_cylinders)
      current_score = best_score

  print(f'Final best score: {best_score:.4f}')
  print(f'Total evaluations: {eval_count}')

  # Convert Numba typed list back to Python list of tuples of arrays if necessary
  # (best_cylinders is already in this format)
  return best_cylinders
