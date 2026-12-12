import collections, copy, dataclasses, enum, functools, itertools, logging, math, random, re, sys, time, warnings
from typing import Any, Callable, Dict, List, Mapping, Sequence, Set, Tuple, Union
import numpy as np
import scipy
import scipy.linalg as la
from scipy import integrate, optimize
import sympy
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
from typing import Any, Callable, Mapping, List, Tuple
import scipy.linalg as la
import numpy.polynomial.polynomial as poly
import collections
import copy
import math
import numba
import sympy
from sympy import ntheory
njit = numba.njit
factorint = sympy.factorint
factorint = ntheory.factorint
def search_for_best_partition(factors, num_groups):
  """Searches for the best partition of factors into groups."""
  variable_name = f'best_list_{num_groups}'
  if np.random.rand() < 0.5 and variable_name in globals():
    curr_list = globals()[variable_name]
  else:
    curr_list = find_good_initial_partition(num_groups)

  best_score, _ = calculate_smallest_group_product(
      curr_list, factors, num_groups
  )
  print(best_score)
  best_list = curr_list.copy()

  start_time = time.time()
  eval_count = 0
  while time.time() - start_time < 10:
    score, smallest_group_index = calculate_smallest_group_product(
        curr_list, factors, num_groups
    )
    index_to_mutate = np.random.randint(0, len(factors))
    curr_list[index_to_mutate] = smallest_group_index
    eval_count += 1
    if score > best_score:
      best_score = score
      best_list = curr_list.copy()
      print(
          f'best score: {best_score}, best_list: {best_list}'
      )  # Score is negative side length
    if np.random.rand() < 0.002:
      curr_list = best_list.copy()

  print(f'Final score: {best_score}')
  print(f'Evaluations: {eval_count}')
  return best_list
