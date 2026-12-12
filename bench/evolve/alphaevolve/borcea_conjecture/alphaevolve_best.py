import collections, copy, dataclasses, enum, functools, itertools, logging, math, random, re, sys, time, warnings
from typing import Any, Callable, Dict, List, Mapping, Sequence, Set, Tuple, Union
import numpy as np
import scipy
import scipy.linalg as la
from scipy import integrate, optimize
minimize = optimize.minimize


# --- notebook cell 4 ---
def search_for_best_poly() -> np.ndarray:
  """Searches for the best construction using gradient-based optimization."""
  start_time = time.time()
  best_score = -np.inf
  best_roots = None

  for n in range(15, 51):

    # Initialize roots
    angles = np.linspace(0, 2 * np.pi, n - 1, endpoint=False)
    roots = np.array(
        [np.exp(1j * angle) for angle in angles]
    )  # Roots on the unit circle
    roots = np.append(roots, [8.0])  # Add an outlier


    def evaluate_wrapper(x):

      r = x[:n] + 1j * x[n:]
      val = evaluate_construction(r)

      return -val if val is not None else np.inf

    # Gradient-based optimization
    x0 = np.concatenate((roots.real, roots.imag))


    res = minimize(evaluate_wrapper, x0, method='Nelder-Mead', options={'maxiter': 100, 'fatol': 1e-2, 'xatol':1e-2})

    optimized_roots = res.x[:n] + 1j * res.x[n:]
    score = evaluate_construction(optimized_roots)

    if score > best_score:
        best_score = score
        best_roots = optimized_roots
        print(f"New best score for n={n}: {best_score}")

    if time.time() - start_time > 500:
        break


  return best_roots
