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
import numba
import re
from typing import Any, Callable, Mapping
import scipy.linalg as la
import numpy.polynomial.polynomial as poly
minimize = optimize.minimize
def search_for_best_poly() -> np.ndarray:
  """Function to search for the best construction."""
  roots = np.array(
      [
          0,
          7.0538085 - 0.416j,
          6.22735 + 0.742161j,
          0.2409735 - 5.25161j,
          -0.4105 + 4.872849j,
          -0.405 - 3.8472849j,
          -0.71529546 + 2.0j,
          1 + 0.1j,
          0.2 + 0.2j,
          2.2 - 0.3j,
      ],
      dtype=np.complex128,
  )
  best_roots = roots.copy()
  best_score = evaluate_smale_conjecture(roots, 10)
  start_time = time.time()
  eval_count = 0
  while time.time() - start_time < 10:
    roots += np.random.uniform(-0.1, 0.1, size=roots.shape)  # Perturb all roots
    score = evaluate_smale_conjecture(roots, 10)
    eval_count += 1
    if score > best_score:
      best_score = score
      best_roots = roots.copy()
      print(f'Improved Smale score: {score}')
  print(eval_count)
  return best_roots
