import collections, copy, dataclasses, enum, functools, itertools, logging, math, random, re, sys, time, warnings
from typing import Any, Callable, Dict, List, Mapping, Sequence, Set, Tuple, Union
import numpy as np
import scipy
import scipy.linalg as la
from scipy import integrate, optimize
import numba
from numba import njit


# --- notebook cell 4 ---
def search_for_best_matrix_and_poly() -> tuple[np.ndarray, list[float]]:
  """Function to search for the best construction."""
  # CRAZY IDEA: Start with a block nilpotent matrix A = [[0, 2*I], [0, 0]]
  # and polynomial p(z)=z. This construction has a theoretical score of 2,
  # providing a stronger baseline than the Jordan block.
  # A is nilpotent (A^2=0), its numerical range W(A) is the unit disk.
  # For p(z)=z, norm(p(A))=norm(A)=2, and max|p(z)| on W(A) is 1.
  n = 20 # Using a larger, even-sized matrix. Must be >= 10.
  half_n = n // 2
  M = 2.0 * np.eye(half_n, dtype=np.complex128)
  initial_matrix = np.block([
      [np.zeros((half_n, half_n)), M],
      [np.zeros((half_n, half_n)), np.zeros((half_n, half_n))]
  ]).astype(np.complex128)

  # The corresponding polynomial p(z) = z
  initial_poly_coeffs = [0.0] * n
  initial_poly_coeffs[1] = 1.0 + 0.0j

  # Evaluate the new construction
  initial_score = evaluate_construction(initial_matrix, initial_poly_coeffs, num_theta_points=1000)

  # Check if a better solution is available globally and use it if it's superior
  global_matrix = globals().get('best_matrix_iqhd', None)
  global_poly_coeffs = globals().get('best_poly_iqhd', None)

  best_matrix = initial_matrix.copy()
  best_poly_coefficients = initial_poly_coeffs.copy()
  best_score = initial_score

  if global_matrix is not None and global_poly_coeffs is not None:
    try:
      global_score = evaluate_construction(global_matrix, global_poly_coeffs, num_theta_points=1000)
      if global_score > best_score:
        best_matrix = global_matrix.copy()
        best_poly_coefficients = global_poly_coeffs.copy()
        best_score = global_score
    except Exception as e:
      logging.warning(f"Error evaluating global best construction: {e}. Sticking to Jordan construction.")

  # Use the chosen initial best for the search
  matrix_a = best_matrix.copy()
  p_coeffs = best_poly_coefficients.copy()
  best_score = evaluate_construction(matrix_a, p_coeffs, num_theta_points=1000)
  start_time = time.time()
  random_runtime = 15
  # Store current matrix and polynomial for potential rollback
  current_matrix = matrix_a.copy()
  current_p_coeffs = p_coeffs.copy()

  num_evals = 0
  max_runtime = 15 # Leave a small buffer for final evaluation and logging

  # Adapt the perturbation magnitude over time or based on score changes
  perturb_scale_matrix = 0.05 # Initial small scale
  perturb_scale_poly = 0.05

  # Track number of consecutive failures to adapt perturbation
  failures_matrix = 0
  failures_poly = 0
  max_failures = 50 # After this many failures, adjust scale

  # Log the initial score to track progress
  logging.info(f"Initial score: {best_score:.4f}")

  while time.time() - start_time < max_runtime:
    num_evals += 1

    # Decide whether to perturb matrix or polynomial
    if np.random.rand() < 0.5: # Perturb matrix
      # Choose a random element to perturb
      r, c = np.random.randint(current_matrix.shape[0], size=2)

      # Store old value for rollback
      old_val = current_matrix[r, c]

      # Apply complex perturbation
      current_matrix[r, c] += perturb_scale_matrix * (np.random.uniform(-1, 1) + 1j * np.random.uniform(-1, 1))

      score = evaluate_construction(current_matrix, current_p_coeffs, num_theta_points=1000)

      if score > best_score:
        best_score = score
        best_matrix = current_matrix.copy()
        best_poly_coefficients = current_p_coeffs.copy()
        logging.info(f"New best score (matrix perturb): {best_score:.4f}")
        failures_matrix = 0 # Reset failures on success
        # Optionally increase perturb_scale_matrix for more aggressive search
        # perturb_scale_matrix = min(0.1, perturb_scale_matrix * 1.1)
      else:
        # Revert changes if score didn't improve
        current_matrix[r, c] = old_val
        failures_matrix += 1
        if failures_matrix > max_failures:
            perturb_scale_matrix = max(0.001, perturb_scale_matrix * 0.9) # Decrease scale
            failures_matrix = 0 # Reset counter

    else: # Perturb polynomial coefficients
      # Choose a random coefficient to perturb
      idx = np.random.randint(len(current_p_coeffs))

      # Store old value for rollback
      old_coeff = current_p_coeffs[idx]

      # Apply complex perturbation
      current_p_coeffs[idx] += perturb_scale_poly * (np.random.uniform(-1, 1) + 1j * np.random.uniform(-1, 1))

      score = evaluate_construction(current_matrix, current_p_coeffs, num_theta_points=1000)

      if score > best_score:
        best_score = score
        best_matrix = current_matrix.copy()
        best_poly_coefficients = current_p_coeffs.copy()
        logging.info(f"New best score (poly perturb): {best_score:.4f}")
        failures_poly = 0 # Reset failures on success
        # Optionally increase perturb_scale_poly
        # perturb_scale_poly = min(0.1, perturb_scale_poly * 1.1)
      else:
        # Revert changes if score didn't improve
        current_p_coeffs[idx] = old_coeff
        failures_poly += 1
        if failures_poly > max_failures:
            perturb_scale_poly = max(0.001, perturb_scale_poly * 0.9) # Decrease scale
            failures_poly = 0 # Reset counter

  logging.info(f"Search finished. Total evaluations: {num_evals}. Best score found: {best_score:.4f}")
  return best_matrix, best_poly_coefficients
