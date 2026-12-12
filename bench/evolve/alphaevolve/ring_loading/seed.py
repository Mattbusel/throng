import collections, copy, dataclasses, enum, functools, itertools, logging, math, random, re, sys, time, warnings
from typing import Any, Callable, Dict, List, Mapping, Sequence, Set, Tuple, Union
import numpy as np
import scipy
import scipy.linalg as la
from scipy import integrate, optimize

import copy

# --- notebook cell 3 ---
def search_for_best_vectors(m: int) -> list[tuple[float, float]]:
  """Searches for the best (u, v) vectors of length m that maximize alpha.

  A simple random search is implemented as a starting point.
  """
  variable_name = f'best_vectors_{m}'
  if variable_name in globals():
    params = globals()[variable_name]
  else:
    # Initialize randomly, tending to make u_i + v_i = 1 as per get_score implicit normalization
    params = []
    for _ in range(m):
      ui = np.random.rand()
      # Make u_i + v_i = 1 with high probability (e.g., 80%), otherwise allow < 1
      vi = (
          1.0 - ui
          if np.random.rand() < 0.8
          else np.random.uniform(0.0, 1.0 - ui)
      )
      params.append((ui, vi))

  best_score = get_score(params, m)
  best_params = copy.deepcopy(params)
  print(f'Initial score for m={m}: {best_score}')

  start_time = time.time()

  # Define the objective function for the optimizer.
  # It takes a flat numpy array and returns the negative score.
  def objective(x, m):
    params_list = [(x[i], x[m + i]) for i in range(m)]
    score = get_score(params_list, m)
    return (
        -score if score > 0 else float('inf')
    )  # Return a very large value for invalid scores.

  x_best = np.array([p[0] for p in best_params] + [p[1] for p in best_params])

  # Iterated Local Search (ILS) loop.
  total_runtime = 10
  while time.time() - start_time < total_runtime:
    # 1. Perturbation: Hybrid Strategy
    x_start = x_best.copy()

    perturbation_type = np.random.rand()

    # 60% chance: Small Gaussian noise to a few elements (fine-tuning)
    if perturbation_type < 0.6:
      num_to_mutate = np.random.randint(
          1, max(2, m // 4 + 1)
      )  # Mutate 1 to m/4 elements
      indices_to_mutate = np.random.choice(m, num_to_mutate, replace=False)
      noise_std = 0.05  # Small noise
      for idx in indices_to_mutate:
        ui_current = x_start[idx]
        vi_current = x_start[idx + m]

        new_ui = np.clip(ui_current + np.random.normal(0, noise_std), 0.0, 1.0)
        # Adjust v_i to maintain sum property then re-clip, prioritizing u_i+v_i <= 1
        current_sum = ui_current + vi_current
        if current_sum > 0:  # Avoid division by zero
          # Maintain original u_i:v_i ratio for change, but within u_i+v_i<=1
          new_vi_raw = vi_current / current_sum * (new_ui + vi_current)
          new_vi = np.clip(new_vi_raw, 0.0, 1.0 - new_ui)
        else:  # If sum was 0, just make new_vi 1-new_ui
          new_vi = 1.0 - new_ui

        x_start[idx] = new_ui
        x_start[idx + m] = new_vi

    # 20% chance: Snap some elements to privileged values or new random values (stronger local jump)
    elif perturbation_type < 0.8:
      privileged_u_values = [0.0, 0.25, 0.5, 0.75, 1.0]
      num_to_mutate = np.random.randint(
          1, max(2, m // 3 + 1)
      )  # Mutate 1 to m/3 elements
      indices_to_mutate = np.random.choice(m, num_to_mutate, replace=False)
      for idx in indices_to_mutate:
        if np.random.rand() < 0.7:  # 70% chance to snap to privileged
          ui = random.choice(privileged_u_values)
        else:  # 30% chance to assign completely random
          ui = np.random.rand()

        # Tend to make u_i + v_i = 1 for these jumps, as per get_score behavior
        vi = 1.0 - ui

        x_start[idx] = ui
        x_start[idx + m] = vi

    # 10% chance: Block mutation (introduce symmetry/patterns)
    elif perturbation_type < 0.9:
      if m > 1:
        block_size = np.random.randint(
            1, min(m, 3) + 1
        )  # Mutate 1 to 3 elements
        start_idx = np.random.randint(0, m - block_size + 1)

        # Choose a common value for the block
        common_ui = np.random.rand()
        common_vi = 1.0 - common_ui  # Again, force u_i + v_i = 1 for block

        for i in range(start_idx, start_idx + block_size):
          # Add tiny noise to break exact equality sometimes, while keeping general pattern
          x_start[i] = np.clip(common_ui + np.random.normal(0, 0.01), 0.0, 1.0)
          x_start[i + m] = np.clip(
              common_vi + np.random.normal(0, 0.01), 0.0, 1.0 - x_start[i]
          )
      else:  # m=1, act like single element snap
        ui = np.random.rand()
        vi = 1.0 - ui
        x_start[0] = ui
        x_start[m] = vi

    # 10% chance: Global reset with u_i + v_i = 1 (strongest perturbation)
    else:
      for idx in range(m):
        ui = np.random.rand()
        vi = 1.0 - ui  # Force u_i + v_i = 1
        x_start[idx] = ui
        x_start[idx + m] = vi

    # 2. Local Search:
    bounds = [(0.0, 1.0)] * (2 * m)
    constraints = [
        {'type': 'ineq', 'fun': lambda x, i=i: 1.0 - x[i] - x[m + i]}
        for i in range(m)
    ]

    res = optimize.minimize(
        objective,
        x_start,
        args=(m,),
        method='SLSQP',
        bounds=bounds,
        constraints=constraints,
        options={'maxiter': 100, 'ftol': 1e-7},
    )

    # 3. Selection:
    current_score = -res.fun
    if current_score > best_score:
      best_score = current_score
      x_best = res.x
      print(f'New best score: {best_score}')

  best_params = [(x_best[i], x_best[m + i]) for i in range(m)]
  print(f'Final score after ILS: {best_score}')
  return best_params
