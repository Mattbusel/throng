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
from typing import Callable, Mapping
from typing import Any, List, Tuple
import scipy.linalg as la
import collections
import copy
import math
import numba
from scipy.optimize import milp, LinearConstraint, Bounds
from itertools import product
njit = numba.njit
@numba.njit
def _lpf_sieve(limit: int) -> np.ndarray:
  """Computes the largest prime factor for all numbers up to limit."""
  lpf = np.zeros(limit + 1, dtype=np.int64)
  for i in range(2, limit + 1):
    if lpf[i] == 0:  # i is prime
      for j in range(i, limit + 1, i):
        lpf[j] = i
  if limit >= 0:
    lpf[0] = 1  # By convention for norm=0
  if limit >= 1:
    lpf[1] = 1
  return lpf
def search_for_best_construction(p: int) -> np.ndarray:
  """Constructs a set X in F_p of size floor(sqrt(p)).

  The goal is to minimize max(|X+X|, |X*X|).
  This implementation uses a construction based on Gaussian integers mod p.
  The set X is constructed from elements a+bi where the norm a^2+b^2 is
  chosen to have small prime factors. This gives the product set a high
  degree of algebraic structure. The additive structure is encouraged by
  selecting points (a,b) with small max(|a|,|b|) as a tie-breaker.
  """
  # The size of the set is fixed to floor(sqrt(p)).
  k = int(math.sqrt(p))

  # Find i such that i^2 = -1 (mod p).
  # This is possible because p is congruent to 1 mod 4.
  # We use Tonelli-Shanks for the simple case p = 1 (mod 4).
  # Find a quadratic non-residue `n` by trial.
  n = 2
  while pow(n, (p - 1) // 2, p) != p - 1:
    n += 1
  # i = n^((p-1)/4) mod p
  i = pow(n, (p - 1) // 4, p)

  # Construct a set of pairs (a, b) corresponding to the elements a+bi.
  # We search in a circular region, which is more natural for a norm-based
  # selection criterion. A larger radius ensures we find enough unique
  # points with good properties (e.g., small LPF of norm).
  # A larger search space offers more high-quality candidate points (those
  # with smaller largest prime factors of norm). The factor is increased
  # from 3.0 to 3.2 to further expand the search, which has been found to yield
  # better sets, at a small cost in computation time.
  radius_search_factor = 3.2
  radius_est = int(radius_search_factor * math.sqrt(k)) + 5

  max_norm = radius_est**2
  lpf_table = _lpf_sieve(max_norm)

  points = []
  for a in range(-radius_est, radius_est + 1):
    b_limit = int(math.sqrt(max(0, radius_est**2 - a**2)))
    for b in range(-b_limit, b_limit + 1):
      norm = a * a + b * b
      lpf = lpf_table[norm]
      # The sorting key prioritizes small LPF of norm, then small norm.
      # As a tie-breaker, we prefer points inside a smaller L-infinity ball
      # (a square), i.e., with a smaller max(|a|, |b|). This should improve
      # the additive structure of the set.
      points.append((lpf, norm, max(abs(a), abs(b)), a, b))

  points.sort()

  # Create the set X from the best points, ensuring k unique elements.
  x_set = set()
  for _, _, _, a, b in points:
    if len(x_set) == k:
      break
    val = (a + b * i) % p
    x_set.add(val)

  return np.array(list(x_set), dtype=np.int64)
