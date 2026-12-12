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
import re
import numba
import warnings
from typing import Any, Callable, Mapping
njit = numba.njit
def search_for_best_sequence(sequence_length, weights_length):
  """Evolutionary search for finding the best coefficient sequence.

  Args:
    sequence_length: The length of the coefficient sequence.
    weights_length: The length of the weights vector.

  Returns:
    The best coefficient sequence found.
  """

  variable_name = f'best_sequence_{weights_length}'
  weights_variable_name = f'best_weights_{weights_length}'
  if variable_name in globals():
    best_sequence = globals()[variable_name]
    best_weights = globals()[weights_variable_name]
  else:
    best_sequence = np.random.randint(0, 1, sequence_length)
    best_weights = np.random.rand(weights_length)
  curr_sequence = best_sequence.copy()
  curr_weights = best_weights.copy()
  best_score = evaluate_sequences(best_sequence, best_weights)
  start_time = time.time()
  eval_count = 0
  total_time = 10
  while time.time() - start_time < total_time:
    eval_count += 1
    random_idx = np.random.randint(0, sequence_length)
    curr_sequence[random_idx] = 1 - curr_sequence[random_idx]
    random_idx = np.random.randint(0, weights_length)
    curr_weights[random_idx] = np.random.rand()
    score = evaluate_sequences(curr_sequence, curr_weights)
    if score > best_score:
      best_score = score
      best_sequence = curr_sequence.copy()
      best_weights = curr_weights.copy()
      print(f'New best score: {best_score:.6f}')
      print(f'Iteration {eval_count}, Best Score: {best_score:.6f}')

    if np.random.rand() < 0.2:
      curr_sequence = best_sequence.copy()

  return best_sequence, best_weights
