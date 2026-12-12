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
import ast
njit = numba.njit
def search_for_best_set() -> Tuple[int, List[int]]:
  """Searches for the best set A modulo M using random search."""
  variable_name = 'best_set_iqhd'
  variable_name_modulus = 'best_modulus_iqhd'
  current_a = []  # Initialize A
  modulus = 121

  if variable_name in globals():
    current_a = globals()[variable_name]
  elif variable_name_modulus in globals():
    modulus = globals()[variable_name_modulus]
  best_modulus = modulus

  # --- Fallback / Initial Random Initialization ---
  # Initialize if loading failed, variable not found, or loaded set was
  # empty/invalid
  if not current_a:
    initial_size = max(1, modulus // 5)
    # Ensure k is not larger than population size for random.sample
    k = min(initial_size, modulus)
    if k > 0:
      current_a = random.sample(range(modulus), k=k)
    else:  # Handles M=0 or M=1 (though M>1 is expected)
      current_a = []
    current_a = sorted([int(x) for x in current_a])  # Ensure ints and sort

  if not current_a and modulus > 0:
    current_a = [random.randint(0, modulus - 1)]

  best_a = current_a.copy()
  best_score = calculate_score(best_a, modulus)
  print(
      f'Initial score for M={modulus}: {best_score:.6f}, Initial A size:'
      f' {len(best_a)}, A: {best_a[:20]}...'
  )  # Print initial A truncated

  # --- Random Search Loop ---
  start_time = time.time()
  eval_count = 0
  max_search_time = 10
  print(f'Starting search for {max_search_time:.0f} seconds.')
  improvements = 0

  while time.time() - start_time < max_search_time:
    mutated_a = current_a.copy()
    mutation_type = random.random()  # Random float [0.0, 1.0)
    made_change = False

    # Determine elements not currently in A for efficient addition/change
    # This can be costly if M is large, do it less often or approximate?
    # For simplicity, let's assume M is manageable for now.
    elements_in_a = set(mutated_a)
    potential_additions = [x for x in range(modulus) if x not in elements_in_a]

    # Mutation Strategy: Add, Remove, or Change element
    if mutation_type < 0.4 and len(mutated_a) < modulus and potential_additions:
      # Add an element not currently in A
      new_element = random.choice(potential_additions)
      mutated_a.append(new_element)
      made_change = True
    elif mutation_type < 0.8 and mutated_a:
      # Remove a random element from A
      remove_idx = random.randrange(
          len(mutated_a)
      )  # Safer than randint for empty list edge case
      mutated_a.pop(remove_idx)
      made_change = True
    elif mutated_a and potential_additions:
      # Change an element: Replace a random element in A with one not in A
      remove_idx = random.randrange(len(mutated_a))
      add_element = random.choice(potential_additions)
      mutated_a[remove_idx] = add_element  # Replace element
      made_change = True

    if mutation_type < 0.05:
      modulus = random.randint(10, 5000)
      mutated_a = [random.randint(0, modulus - 1)]
    # else: No change occurred (e.g., tried to add to full set,
    # remove from empty, or change failed)

    # If a valid mutation occurred
    if made_change:
      # Ensure A is sorted list of unique ints after mutation
      current_a = sorted(list(set(int(x) for x in mutated_a)))

      # Safeguard against empty list if modulus > 0
      if not current_a and modulus > 0:
        current_a = [random.randint(0, modulus - 1)]

      # Evaluate the mutated set
      score = calculate_score(current_a, modulus)
      # print(score, modulus, current_a)
      eval_count += 1

      # Update best if improved
      if score > best_score:
        improvements += 1
        best_score = score
        best_a = current_a.copy()
        best_modulus = modulus
        # Print significant improvements or periodically
        print(
            f'Eval {eval_count}, M={modulus}, New best score: {best_score:.6f},'
            f' Size: {len(best_a)}, A: {best_a[:20]}...'
        )

      # Simple random walk: The mutated set becomes the current set for the
      # next iteration. Could implement hill-climbing (only accept if score
      # improves) or simulated annealing here.

  # --- Search Completion ---
  print(
      f'Search finished. Final score: {best_score:.6f}, Final A size:'
      f' {len(best_a)}, A: {best_a}'
  )
  print(f'Total evaluations: {eval_count}, Improvements found: {improvements}')
  # Return the best A found during the search
  return best_modulus, best_a
