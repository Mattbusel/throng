import collections, copy, dataclasses, enum, functools, itertools, logging, math, random, re, sys, time, warnings
from typing import Any, Callable, Dict, List, Mapping, Sequence, Set, Tuple, Union
import numpy as np
import scipy
import scipy.linalg as la
from scipy import integrate, optimize


# --- notebook cell 4 ---
def get_values(
    n: int,
) -> list[
    list[float] | np.ndarray, list[float] | np.ndarray, list[float] | np.ndarray
]:
  """Generate functions to optimize ratio."""

  theta = np.linspace(0, 2 * np.pi, n, endpoint=False)
  r = 1.0
  x = r * np.cos(theta)
  y = r * np.sin(theta)
  phi = np.ones_like(theta)

  start_time = time.time()
  best_score = float('inf')
  best_x = list(x)
  best_y = list(y)
  best_phi = list(phi)

  while time.time() - start_time < 20: #Run search for this many seconds

    # Perturb x, y, phi
    # CRAZY IDEA: Introduce a "gravity" towards a simpler solution (circle, constant phi),
    # but also add a random impulse every few iterations to escape local minima.

    gravity = 0.001 # Strength of attraction to initial state.
    impulse_frequency = 10 # Apply impulse every this many iterations

    x_perturbed = x + 0.01 * np.random.randn(n) * (time.time() - start_time)/100 - gravity * (x - np.cos(theta))
    y_perturbed = y + 0.01 * np.random.randn(n) * (time.time() - start_time)/100 - gravity * (y - np.sin(theta))
    phi_perturbed = phi + 0.01 * np.random.randn(n) * (time.time() - start_time)/100 - gravity * (phi - np.ones_like(theta))

    #if int(time.time() * 10) % impulse_frequency == 0:  # Apply impulse
    #  x_perturbed += 0.1 * np.random.randn(n)
    #  y_perturbed += 0.1 * np.random.randn(n)
    #  phi_perturbed += 0.1 * np.random.randn(n)


    try:
      score = get_score(list(x_perturbed), list(y_perturbed), list(phi_perturbed))

      if score < best_score and score > 0: #Score needs to be positive.
        best_score = score
        best_x = list(x_perturbed)
        best_y = list(y_perturbed)
        best_phi = list(phi_perturbed)
        print(f"New best score: {best_score}")
    except Exception as e:
      #print(f"Error: {e}")
      pass

  return [best_x, best_y, best_phi]
