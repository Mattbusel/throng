import collections, copy, dataclasses, enum, functools, itertools, logging, math, random, re, sys, time, warnings
from typing import Any, Callable, Dict, List, Mapping, Sequence, Set, Tuple, Union
import numpy as np
import scipy
import scipy.linalg as la
from scipy import integrate, optimize
minimize = optimize.minimize


# --- notebook cell 16 ---
from scipy import integrate
import numpy as np
from typing import Any, Callable, Tuple
import scipy
from scipy.optimize import minimize
def get_candidates(
    p: float, q: float
) -> Tuple[Callable[[np.array], np.array], Callable[[np.array], np.array]]:
  def lp_norm(func, p):
      integrand = lambda x: np.abs(func(x))**p
      integral = integrate.quad(integrand, -np.inf, np.inf)[0]
      integral_val = integrate.quad(integrand, -np.inf, np.inf)[0]
      if np.isinf(integral_val) or integral_val <= 0:
        return 1e10
      return integral_val**(1/p)

  def convolution(f, g, x):
      integrand = lambda y: f(x - y) * g(y)
      conv_val = integrate.quad(integrand, -np.inf, np.inf)[0]
      if np.isinf(conv_val):
          return 1e10
      return conv_val

  r = 1 / (1 / p + 1 / q - 1)

  def objective(params):
    alpha, beta = params
    f = lambda x: np.exp(-alpha * x**2)
    g = lambda x: np.exp(-beta * x**2)

    f_norm = lp_norm(f, p)
    g_norm = lp_norm(g, q)

    conv_func = lambda x: convolution(f, g, x)
    conv_norm = lp_norm(conv_func, r)

    if f_norm == 0 or g_norm == 0:
        return 1e10  # Return a large number to avoid division by zero

    if conv_norm == 0:  #Handle special case explicitly
      return 1e10
    return -conv_norm / (f_norm * g_norm)

  initial_guesses = []
  for a in [0.1, 0.3, 1, 3]:
        for b in [0.1, 0.3, 1, 3]:

              initial_guesses.append([a,b])


  bounds = [(0.1, 2.0), (0.1, 2.0)]
  best_objective = float('inf')
  best_params = None
  for initial_guess in initial_guesses:
      result = minimize(objective, initial_guess, method='L-BFGS-B', bounds=bounds)

      if result.fun < best_objective:
            best_objective = result.fun
            best_params = result.x

  optimized_alpha, optimized_beta = best_params


  f = lambda x: np.exp(-optimized_alpha * x**2)
  g = lambda x: np.exp(-optimized_beta * x**2)

  return f, g
