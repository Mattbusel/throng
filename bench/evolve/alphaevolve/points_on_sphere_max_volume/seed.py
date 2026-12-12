import collections, copy, dataclasses, enum, functools, itertools, logging, math, random, re, sys, time, warnings
from typing import Any, Callable, Dict, List, Mapping, Sequence, Set, Tuple, Union
import numpy as np
import scipy
import scipy.linalg as la
from scipy import integrate, optimize


# --- notebook cell 2 ---
import time
import numpy as np
def search_for_best_arrangement(num_points, dimension):
  """Searches for point arrangement on unit sphere maximizing polytope volume.

  Uses random mutation search: starts from a random configuration and
  iteratively mutates one point at a time, keeping improvements.

  Args:
    num_points: Number of vertices of the polyhedron.
    dimension: Dimension of the space (3 for unit sphere S^2).

  Returns:
    Array of shape (num_points, dimension) with the best arrangement found.
  """
  placed_circles_params = np.random.rand(num_points, dimension)
  best_score = calculate_polytope_volume(placed_circles_params, num_points, dimension)
  best_placements_params = placed_circles_params.copy()

  start_time = time.time()
  while time.time() - start_time < 10:
    index_to_mutate = np.random.randint(0, len(placed_circles_params))
    placed_circles_params[index_to_mutate] += np.random.uniform(
        -0.0001, 0.0001, dimension
    )
    score = calculate_polytope_volume(placed_circles_params, num_points, dimension)
    if score > best_score:
      best_score = score
      best_placements_params = placed_circles_params.copy()
    if np.random.rand() < 0.1:
      placed_circles_params = best_placements_params.copy()

  return best_placements_params
