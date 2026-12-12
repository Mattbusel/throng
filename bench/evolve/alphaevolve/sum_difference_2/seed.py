import collections, copy, dataclasses, enum, functools, itertools, logging, math, random, re, sys, time, warnings
from typing import Any, Callable, Dict, List, Mapping, Sequence, Set, Tuple, Union
import numpy as np
import scipy
import scipy.linalg as la
from scipy import integrate, optimize
import numba
from numba import njit
minimize = optimize.minimize


# --- notebook cell 2 ---
import itertools
import logging
import time
from scipy import integrate
import numpy as np
from scipy import optimize
import warnings
import math
import re
from typing import Any, Callable, Mapping, List, Tuple
import scipy.linalg as la
import numpy.polynomial.polynomial as poly
import collections
import numba
njit = numba.njit
minimize = optimize.minimize
best_list_iqhg = [7, 15, 18, 22, -3, -2]
def search_for_best_set() -> List[int]:
  """Searches for joint probability distributions maximizing the ratio."""
  best_list = best_list_iqhg.copy()
  curr_list = best_list.copy()
  best_score = get_score(best_list)
  eval_count = 0
  start_time = time.time()
  while time.time() - start_time < 10:  # Search for 1000 seconds
    # Mutate best construction
    random_index = np.random.randint(0, len(curr_list))
    curr_list[random_index] += np.random.randint(-3, 4)
    score = get_score(curr_list)
    eval_count += 1
    if np.random.rand() < 0.05:
      curr_list.append(np.random.randint(1, 20))
    if np.random.rand() < 0.03 and len(curr_list) > 5:
      curr_list = curr_list[1:]
    if len(curr_list) > 50:
      curr_list = curr_list[10:]
    if score > best_score:
      best_score = score
      best_list = curr_list.copy()
      print(f'Best score: {score}')
      print(set(best_list))
  return best_list
