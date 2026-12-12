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
import time
import numpy as np
from scipy import optimize
import numba
njit = numba.njit
minimize = optimize.minimize
def search_for_best_sequence(sequence_length):
  """Evolutionary search for finding the best coefficient sequence.

  Args:
    sequence_length: The length of the coefficient sequence.

  Returns:
    The best coefficient sequence found.
  """
  best_sequence = np.random.uniform(0, 1, sequence_length)
  best_score = get_score(best_sequence, sequence_length)
  curr_sequence = best_sequence.copy()

  start_time = time.time()
  while time.time() - start_time < 10:
    index_to_mutate = np.random.randint(0, sequence_length)
    curr_sequence[index_to_mutate] = np.random.rand()
    score = get_score(curr_sequence, sequence_length)
    if score > best_score:
      best_score = score
      best_sequence = curr_sequence.copy()
    if np.random.rand() < 0.2:
      curr_sequence = best_sequence.copy()

  return best_sequence
