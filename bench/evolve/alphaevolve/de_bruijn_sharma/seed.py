import collections, copy, dataclasses, enum, functools, itertools, logging, math, random, re, sys, time, warnings
from typing import Any, Callable, Dict, List, Mapping, Sequence, Set, Tuple, Union
import numpy as np
import scipy
import scipy.linalg as la
from scipy import integrate, optimize


# --- notebook cell 3 ---
import itertools
import logging
import time
from scipy import integrate
import numpy as np
from scipy import optimize
import warnings
import random
import re
from typing import Any, Callable, Mapping, List, Tuple, Dict
import scipy.linalg as la
import collections
import copy
import math
import numba
from scipy.spatial import HalfspaceIntersection, ConvexHull
njit = numba.njit
def search_for_best_polynomials(n: int) -> List[np.ndarray]:
  """Searches for a set of polynomials with complex roots that minimizes the

  feasible region.
  """
  variable_name = f'best_polynomials_{n}'

  if variable_name in globals() and globals()[variable_name]:
    best_polynomials = [p.copy() for p in globals()[variable_name]]
  else:
    # Generate complex roots in conjugate pairs to ensure real coefficients.
    num_pairs = n // 2
    complex_part = np.random.randn(num_pairs, 2).view(np.complex128).flatten()
    roots = np.concatenate([complex_part, np.conj(complex_part)])
    if n % 2 != 0:  # If n is odd, add a real root.
      roots = np.append(roots, 0.0)
    # Enforce the zero-sum constraint. This preserves the conjugate pairs.
    roots -= np.mean(roots)
    best_polynomials = [roots]

  best_score = calculate_area_score(best_polynomials, n)

  current_polynomials = [p.copy() for p in best_polynomials]

  start_time = time.time()
  eval_count = 0
  while time.time() - start_time < 10:
    mutation_type = np.random.rand()
    temp_polys = [p.copy() for p in current_polynomials]

    if not temp_polys:  # Failsafe
      num_pairs = n // 2
      complex_part = np.random.randn(num_pairs, 2).view(np.complex128).flatten()
      new_roots = np.concatenate([complex_part, np.conj(complex_part)])
      if n % 2 != 0:
        new_roots = np.append(new_roots, 0.0)
      new_roots -= np.mean(new_roots)
      temp_polys.append(new_roots)

    if mutation_type < 0.9:  # Mutate a polynomial
      poly_idx = np.random.randint(len(temp_polys))
      poly = temp_polys[poly_idx]

      # Pick two distinct roots to perturb.
      idx1, idx2 = np.random.choice(n, 2, replace=False)
      z1_old, z2_old = poly[idx1], poly[idx2]

      # Find the indices of their conjugates.
      conj_idx1 = np.argmin(np.abs(poly - np.conj(z1_old)))
      conj_idx2 = np.argmin(np.abs(poly - np.conj(z2_old)))

      # Generate a small complex mutation.
      mutation = (np.random.randn() + 1j * np.random.randn()) * 0.002

      # Apply a 4-way mutation to preserve both the zero-sum and
      # conjugate-pair properties. This ensures the resulting
      # polynomial still has real coefficients.
      poly[idx1] += mutation
      poly[idx2] -= mutation
      poly[conj_idx1] += np.conj(mutation)
      poly[conj_idx2] -= np.conj(mutation)

    elif mutation_type < 0.95:  # Add a new polynomial
      num_pairs = n // 2
      complex_part = np.random.randn(num_pairs, 2).view(np.complex128).flatten()
      new_roots = np.concatenate([complex_part, np.conj(complex_part)])
      if n % 2 != 0:
        new_roots = np.append(new_roots, 0.0)
      new_roots -= np.mean(new_roots)  # Enforce zero-sum.
      temp_polys.append(new_roots)
      if len(temp_polys) > 25:
        temp_polys.pop(np.random.randint(len(temp_polys)))
    else:  # Remove a polynomial
      if len(temp_polys) > 1:
        temp_polys.pop(np.random.randint(len(temp_polys)))

    current_polynomials = temp_polys
    score = calculate_area_score(current_polynomials, n)
    eval_count += 1

    if score > best_score:
      best_score = score
      best_polynomials = [p.copy() for p in current_polynomials]
      print(
          f'New best score: {best_score} with'
          f' {len(best_polynomials)} polynomials.'
      )

    if np.random.rand() < 0.2:
      current_polynomials = [p.copy() for p in best_polynomials]

  return best_polynomials
