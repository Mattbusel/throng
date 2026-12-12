import collections, copy, dataclasses, enum, functools, itertools, logging, math, random, re, sys, time, warnings
from typing import Any, Callable, Dict, List, Mapping, Sequence, Set, Tuple, Union
import numpy as np
import scipy
import scipy.linalg as la
from scipy import integrate, optimize
import numba
from numba import njit


# --- notebook cell 3 ---
import itertools
import logging
import time
from scipy import integrate
import numba
import numpy as np
from scipy.integrate import IntegrationWarning
from scipy import optimize
import warnings
def search_for_best_partial_function() -> float:
  """Function to search for the best partial function.

  Returns a dictionary with positive integer keys, and real values"""
  curr_partial_function = {1: 0.923, 2: -2.34, 5: -0.11, 6: -0.22, 7: -1.09, 8: 0.2}
  best_partial_function = curr_partial_function.copy()
  best_score = evaluate_partial_function(curr_partial_function, 1_000_000)
  time_start = time.time()
  loop_count = 0
  while time.time() - time_start < 20:
    loop_count += 1
    for k in curr_partial_function:
      curr_partial_function[k] = np.clip((curr_partial_function[k] + 0.046254*np.sqrt(loop_count)) % 1 - 0.5, -10, 10)
      score = evaluate_partial_function(curr_partial_function, 10)
      if score > best_score:
        score = evaluate_partial_function(curr_partial_function, 100_000)
        if score > best_score:
          best_score = score
          best_partial_function = curr_partial_function.copy()
          print(score, curr_partial_function)
  return best_partial_function
