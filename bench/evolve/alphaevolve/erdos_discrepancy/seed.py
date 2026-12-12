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
from typing import Any, Callable, Mapping, List, Tuple
import scipy.linalg as la
import collections
import copy
import math
import numba
njit = numba.njit
def search_for_long_low_discrepancy_sequence():
  """Searches for long sign sequences with discrepancy at most 2."""
  max_sequence_length = 1124
  variable_name = 'low_discrepancy_sequence_iqhd'
  if variable_name in globals():
    current_sequence = list(globals()[variable_name])
  else:
    current_sequence = [
        random.choice([1, -1]) for _ in range(random.randint(1, 20))
    ]

  best_sequence = current_sequence[:]
  best_score = calculate_discrepancy_score(best_sequence)
  print(f'Initial score: {best_score}, sequence: {best_sequence[:10]}...')

  start_time = time.time()
  eval_count = 0
  while time.time() - start_time < 10:
    # Mutate the current sequence (add, remove, or flip a sign)
    if len(current_sequence) < max_sequence_length and random.random() < 0.3:
      index_to_insert = random.randint(0, len(current_sequence))
      current_sequence.insert(index_to_insert, random.choice([1, -1]))
    elif current_sequence and random.random() < 0.2:
      index_to_remove = random.randint(0, len(current_sequence) - 1)
      current_sequence.pop(index_to_remove)
    elif current_sequence:
      index_to_flip = random.randint(0, len(current_sequence) - 1)
      current_sequence[index_to_flip] *= -1

    score = calculate_discrepancy_score(current_sequence)
    eval_count += 1

    if score > best_score:
      best_score = score
      best_sequence = current_sequence[:]
      print(
          f'Best score: {best_score}, length: {len(best_sequence)}, sequence:'
          f' {best_sequence}...'
      )

    if random.random() < 0.1 and best_sequence:
      current_sequence = best_sequence[:]

  print(f'Final best score: {best_score}, final length: {len(best_sequence)}')
  print(f'Evaluations: {eval_count}')
  return best_sequence
def make_sequence_multiplicative(sequence: list[int]) -> list[int]:
  """Makes a sequence multiplicative."""
  if not sequence:
    return []
  # the new sequence will have the same length as the original sequence
  multiplicative_sequence = sequence[:]
  for a in range(1, int(np.sqrt(len(sequence)))):
    for b in range(a, len(sequence)):
      if a * b >= len(sequence):
        break
      multiplicative_sequence[a * b] = sequence[a] * sequence[b]
  return multiplicative_sequence
