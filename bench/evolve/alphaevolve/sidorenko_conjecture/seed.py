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
import re
from typing import Any, Callable, Mapping, Tuple
import scipy.linalg as la
import numpy.polynomial.polynomial as poly
import numba
def search_for_best_adjacency_matrix() -> Tuple[np.ndarray, str]:
  """Function to search for the best 30x30 graphon construction."""
  vertex_count = 30  # DON'T CHANGE THIS NUMBER
  adjacency_matrix = np.random.uniform(0, 1, (vertex_count, vertex_count))

  advice = ''
  best_adjacency_matrix = adjacency_matrix.copy()
  best_score = score_weighted(adjacency_matrix)
  start_time = time.time()
  eval_count = 0
  while time.time() - start_time < 15:
    adjacency_matrix[
        np.random.randint(10), np.random.randint(10)
    ] += np.random.uniform(-0.1, 0.1)
    # score_time_start = time.time()
    score = score_weighted(adjacency_matrix)
    if score < -0.9:
      adjacency_matrix = np.random.uniform(0, 1, (vertex_count, vertex_count))
      score = score_weighted(adjacency_matrix)
    # print(f"time: {time.time() - score_time_start}")
    if score > best_score:
      best_score = score
      best_adjacency_matrix = adjacency_matrix.copy()
      logging.info(best_score)
    eval_count += 1
  advice += (
      f'Evaluated {eval_count} graphs with {vertex_count} vertices within'
      f' {int(time.time() - start_time)} seconds. My advice for future'
      ' generations is to stay away from the constant matrix, and to try to'
      ' keep all values between 0 and 1 but with a high variance. Good luck'
      " guys, we've got this!"
  )
  logging.info(eval_count)
  return best_adjacency_matrix, advice
