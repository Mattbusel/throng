import collections, copy, dataclasses, enum, functools, itertools, logging, math, random, re, sys, time, warnings
from typing import Any, Callable, Dict, List, Mapping, Sequence, Set, Tuple, Union
import numpy as np
import scipy
import scipy.linalg as la
from scipy import integrate, optimize
minimize = optimize.minimize


# --- notebook cell 6 ---
def get_candidate_and_truncation(
    p: float,
) -> tuple[Callable[[np.ndarray], np.ndarray], float, float, int]:
  del p

  # Set truncation parameters suitable for a Gaussian function.
  # r1: integration limit for f(x). Most of exp(-x^2) is within [-5, 5].
  # r2: integration limit for hat(f)(xi). Most of sqrt(pi)*exp(-pi^2*xi^2) is within [-2, 2].
  # j: number of mesh points over [-r1, r1], higher J means better approximation.
  r1, r2, j = 5.0, 2.0, 1000

  def candidate_fn(x: np.ndarray) -> np.ndarray:
    # A Gaussian function is an optimal choice for maximizing the ratio
    # between L^q norm of Fourier transform and L^p norm of the function,
    # as per the Hausdorff-Young inequality.
    # It is bounded, integrable, and its Fourier transform is also well-behaved.
    return np.exp(-x**2)

  return candidate_fn, r1, r2, j
