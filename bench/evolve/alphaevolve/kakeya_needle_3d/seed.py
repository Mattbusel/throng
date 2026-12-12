import collections, copy, dataclasses, enum, functools, itertools, logging, math, random, re, sys, time, warnings
from typing import Any, Callable, Dict, List, Mapping, Sequence, Set, Tuple, Union
import numpy as np
import scipy
import scipy.linalg as la
from scipy import integrate, optimize


# --- notebook cell 4 ---
from typing import Sequence, Mapping
import re
import numpy as np
from typing import Any
import functools
import time
def get_positions(cap_n: int) -> Any:
  """Generate positions to minimize the area of the union."""
  variable_name_x = f'best_positions_x_{cap_n}'
  variable_name_y = f'best_positions_y_{cap_n}'
  num_tubes = cap_n * cap_n
  best_positions_x = np.random.uniform(0, 1, size=num_tubes).astype(np.float32)
  best_positions_y = np.random.uniform(0, 1, size=num_tubes).astype(np.float32)

  # Sometimes check for previous configuration stored in the context.
  if (
      np.random.rand() < 0.5
      and variable_name_x in globals()
      and variable_name_y in globals()
  ):
    best_positions_x = globals()[variable_name_x]
    best_positions_y = globals()[variable_name_y]

  best_positions = [best_positions_x, best_positions_y]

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
