import collections, copy, dataclasses, enum, functools, itertools, logging, math, random, re, sys, time, warnings
from typing import Any, Callable, Dict, List, Mapping, Sequence, Set, Tuple, Union
import numpy as np
import scipy
import scipy.linalg as la
from scipy import integrate, optimize
minimize = optimize.minimize


# --- notebook cell 3 ---
import itertools
import logging
import time
from scipy import integrate
import numpy as np
from scipy import optimize
import warnings
import re
from typing import Any, Callable, Mapping
import scipy.linalg as la
import numpy.polynomial.polynomial as poly
minimize = optimize.minimize
def search_for_best_poly() -> np.ndarray:
  """Function to search for the best construction."""
  roots = np.array([
      0.1 + 0.1j,
      -0.2 - 0.3j,
      0.4,
      -0.5,
      0.3,
      0.1,
      -1,
      0.8 + 0.1j,
      0.9 - 0.1j,
      -0.8j,
      0.7,
      0.1 + 0.2j,
      0.2 - 0.1j,
      0.3 + 0.1j,
      0.4 - 0.1j,
      0.5 - 0.1j,
      0.6 - 0.1j,
      0.7 - 0.1j,
      0.8 - 0.16j,
      0.9 - 0.19j,
      0.543 - 0.1432j,
      0.343 - 0.1234j,
      0.43 - 0.6j,
      0.3 - 0.1j,
      0.6 - 0.1j,
      0.234 - 0.62j,
  ])
  best_roots = roots.copy()
  best_score = evaluate_sendov_conjecture(roots)
  start_time = time.time()
  while time.time() - start_time < 10:
    roots[np.random.randint(2)] += np.random.uniform(-0.1, 0.1)
    score = evaluate_sendov_conjecture(roots)
    if score > best_score:
      best_score = score
      best_roots = roots.copy()
      print(score)
  return best_roots
