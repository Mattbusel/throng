import collections, copy, dataclasses, enum, functools, itertools, logging, math, random, re, sys, time, warnings
from typing import Any, Callable, Dict, List, Mapping, Sequence, Set, Tuple, Union
import numpy as np
import scipy
import scipy.linalg as la
from scipy import integrate, optimize
import numba
from numba import njit


# --- notebook cell 2 ---
import itertools
import logging
import time
from scipy import integrate
import numpy as np
from scipy import optimize
import warnings
import random
import re
from typing import Any, Callable, Mapping, List, Tuple
import scipy.linalg as la
import collections
import copy
import math
import numba
def search_for_best_squares(n):
  """Searches for the best packing of n squares in a unit square."""
  variable_name = f'placed_squares_{n}'
  if variable_name in globals():
    initial_params = globals()[variable_name]
    # Ensure format is list of tuples/lists for initial scoring
    if isinstance(initial_params, np.ndarray):
      squares_params = [tuple(row) for row in initial_params]
    elif isinstance(initial_params, list) and all(
        isinstance(p, (tuple, list)) for p in initial_params
    ):
      squares_params = [tuple(p) for p in initial_params]  # Ensure tuples
    else:
      # Fallback to random initialization if format is unexpected
      print(
          f'Warning: Loaded variable {variable_name} has unexpected format.'
          ' Initializing randomly.'
      )
      squares_params = [
          (
              np.random.rand(),
              np.random.rand(),
              np.random.rand(),
              np.random.uniform(0, 0.1 / max(1, np.sqrt(n))),
          )
          for _ in range(n)
      ]
  else:
    # Initialize randomly: centers in [0,1], angle in [0,1], small side length
    squares_params = [
        (
            np.random.rand(),  # x
            np.random.rand(),  # y
            np.random.rand(),  # angle_norm [0,1]
            np.random.uniform(
                0, 0.1 / max(1, np.sqrt(n))
            ),  # s, small initial side, avoid division by zero if n=0
        )
        for _ in range(n)
    ]

  # Initial score calculation
  best_score = calculate_packing_score(squares_params, n)
  # Use list of lists for internal mutability during search
  best_squares_params = [list(p) for p in squares_params]

  print(f'Initial score for n={n}: {best_score}')

  start_time = time.time()
  eval_count = 0
  search_duration = 10  # Search time in seconds (adjust as needed)

  current_squares_params = [
      list(p) for p in squares_params
  ]  # Mutable working copy

  while time.time() - start_time < search_duration:
    if n == 0:
      break  # No squares to mutate

    idx_to_mutate = np.random.randint(0, n)
    param_idx = np.random.randint(0, 4)  # 0:x, 1:y, 2:angle, 3:side

    # Mutation strategy
    noise_scale_pos = 0.02
    noise_scale_angle = 0.05
    noise_scale_side = 0.1  # For multiplicative noise exponent

    if param_idx < 2:  # x, y
      current_squares_params[idx_to_mutate][param_idx] += np.random.normal(
          0, noise_scale_pos
      )
      # Clamp to [0, 1] - scoring function also does this, but good practice
      # here too
      current_squares_params[idx_to_mutate][param_idx] = min(
          max(current_squares_params[idx_to_mutate][param_idx], 0.0), 1.0
      )
    elif param_idx == 2:  # angle_norm
      current_squares_params[idx_to_mutate][param_idx] += np.random.normal(
          0, noise_scale_angle
      )
      # Wrap angle around [0, 1]
      current_squares_params[idx_to_mutate][param_idx] %= 1.0
      if current_squares_params[idx_to_mutate][param_idx] < 0:
        current_squares_params[idx_to_mutate][param_idx] += 1.0
    else:  # side_length (s)
      # Use multiplicative noise: s = s * exp(normal(0, scale))
      factor = np.exp(np.random.normal(0, noise_scale_side))
      current_squares_params[idx_to_mutate][param_idx] *= factor
      # Clamp side length to be non-negative and potentially max 1.0
      current_squares_params[idx_to_mutate][param_idx] = max(
          0.0, current_squares_params[idx_to_mutate][param_idx]
      )
      current_squares_params[idx_to_mutate][param_idx] = min(
          current_squares_params[idx_to_mutate][param_idx], 1.0
      )  # Max side length is 1 (diagonal sqrt(2))

    # Evaluate the mutated configuration
    # Convert list of lists to list of tuples for the scoring function
    score = calculate_packing_score(
        [tuple(p) for p in current_squares_params], n
    )
    eval_count += 1

    # Update best score and configuration if improvement found
    if score > best_score:
      best_score = score
      best_squares_params = [
          list(p) for p in current_squares_params
      ]  # Save a copy
      print(f'New best score: {best_score:.6f} (Eval {eval_count})')

    # Simple acceptance/rejection (Hill climbing with random restarts)
    # If score didn't improve, maybe revert to best state occasionally
    if score < best_score and np.random.rand() < 0.1:
      current_squares_params = [list(p) for p in best_squares_params]
    # Else: keep the mutated state even if it's worse (allows escaping
    # local optima)
    # Could implement more advanced search like Simulated Annealing here

  print(f'Final score for n={n}: {best_score}')
  print(f'Total evaluations: {eval_count}')

  # Return the best parameters found as list of tuples
  return [tuple(p) for p in best_squares_params]
