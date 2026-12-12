import collections, copy, dataclasses, enum, functools, itertools, logging, math, random, re, sys, time, warnings
from typing import Any, Callable, Dict, List, Mapping, Sequence, Set, Tuple, Union
import numpy as np
import scipy
import scipy.linalg as la
from scipy import integrate, optimize
import numba
from numba import njit


# --- notebook cell 2 ---
import time
import numpy as np
def search_for_best_matrices(n: int, m: int, d: int):
  """Searches for a set of matrices that constitute a counterexample.

  The object being searched for is a numpy array of shape (n, d, d),
  representing n matrices of size d x d.
  """
  b_matrices = np.random.randn(n, d, d) + 1j * np.random.randn(n, d, d)

  best_score = get_score(b_matrices, n, m, d)
  best_b_matrices = b_matrices.copy()

  start_time = time.time()
  while time.time() - start_time < 10:
    index_to_mutate = np.random.randint(0, n)
    complex_noise = (np.random.randn(d, d) + 1j * np.random.randn(d, d)) * 0.5
    b_matrices[index_to_mutate] += complex_noise
    score = get_score(b_matrices, n, m, d)

    if score > best_score:
      best_score = score
      best_b_matrices = b_matrices.copy()

    if np.random.rand() < 0.2:
      b_matrices = best_b_matrices.copy()

  return best_b_matrices
