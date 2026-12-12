import collections, copy, dataclasses, enum, functools, itertools, logging, math, random, re, sys, time, warnings
from typing import Any, Callable, Dict, List, Mapping, Sequence, Set, Tuple, Union
import numpy as np
import scipy
import scipy.linalg as la
from scipy import integrate, optimize


# --- notebook cell 25 ---
import logging
import time
import numpy as np
import jax
import jax.numpy as jnp
import warnings
import re
from typing import Callable, Mapping, Sequence, Iterator
from typing import Any, List, Tuple, Dict
import collections
import copy
import itertools
import math
import ast
from jax.scipy.spatial import transform
def search_for_best_path_3d(
    initial_path_guess: np.ndarray,
    initial_grid_fineness: float,
    initial_translation_tol: float,
    initial_rotation_tol: float,
) -> Tuple[np.ndarray, float, float, float]:
  """Searches for best path and params using simple randomized greedy search.

  Args:
    initial_path_guess: The initial path guess to start from.
    initial_grid_fineness: The initial grid fineness to start from.
    initial_translation_tol: The initial translation tolerance to start from.
    initial_rotation_tol: The initial rotation tolerance to start from, in
      degrees.

  Returns:
    best_path: The best path found.
    grid_fineness: The grid fineness used for the best path found.
    translation_tol: The translation tolerance used for the best path found.
    rotation_tol: The rotation tolerance used for the best path found, in
      degrees.
  """
  mutation_scale_translation = 0.05
  mutation_scale_rotation = 5.0

  best_path = np.array(copy.deepcopy(initial_path_guess))
  curr_path = copy.deepcopy(best_path)

  best_score = compute_score(
      best_path,
      grid_fineness=initial_grid_fineness,
      translation_tol=initial_translation_tol,
      rotation_tol=initial_rotation_tol,
  )
  logging.info('Initial Surviving Volume Fraction: %.4f', best_score)

  start_time = time.time()
  eval_count = 0

  # Start with the initial params; these could be changed.
  grid_fineness = initial_grid_fineness
  translation_tol = initial_translation_tol
  rotation_tol = initial_rotation_tol

  while time.time() - start_time < 10:
    random_index = np.random.randint(0, len(curr_path))
    dim_to_mutate = np.random.randint(0, 3)
    original_value = curr_path[random_index][dim_to_mutate]
    if dim_to_mutate < 3:  # Translation
      mutation = np.random.uniform(
          -mutation_scale_translation, mutation_scale_translation
      )
    else:  # Rotation
      mutation = np.random.uniform(
          -mutation_scale_rotation, mutation_scale_rotation
      )
    curr_path[random_index][dim_to_mutate] += mutation

    # Evaluate the mutated path
    score = compute_score(
        curr_path,
        grid_fineness=grid_fineness,
        translation_tol=translation_tol,
        rotation_tol=rotation_tol,
    )
    eval_count += 1

    if score > best_score:
      best_score = score
      best_path = copy.deepcopy(curr_path)
      # Use round for cleaner printing
      printable_path = [[round(val, 2) for val in p] for p in best_path]
      logging.info(
          '---> Improved Volume Fraction: %f (Eval %d) Path Len: %d',
          score,
          eval_count,
          len(best_path),
      )
      logging.info('Best Path: %r', printable_path)
    else:
      curr_path[random_index][dim_to_mutate] = original_value  # Revert

    if np.random.rand() < 0.05:  # Random reset
      curr_path = copy.deepcopy(best_path)

  logging.info(
      'Search finished. With grid_fineness=%f, translation_tol=%f,'
      ' rotation_tol=%f, Final Best Volume Fraction: %f',
      grid_fineness,
      translation_tol,
      rotation_tol,
      best_score,
  )
  logging.info('Total Evaluations: %r', eval_count)
  logging.info('Best Path: %r', best_path)

  # Return the path and params.
  return best_path, grid_fineness, translation_tol, rotation_tol
