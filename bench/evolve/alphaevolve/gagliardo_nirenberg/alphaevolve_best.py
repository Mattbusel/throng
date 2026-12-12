import collections, copy, dataclasses, enum, functools, itertools, logging, math, random, re, sys, time, warnings
from typing import Any, Callable, Dict, List, Mapping, Sequence, Set, Tuple, Union
import numpy as np
import scipy
import scipy.linalg as la
from scipy import integrate, optimize
minimize = optimize.minimize


# --- notebook cell 11 ---
def get_candidate_1() -> Callable[[np.ndarray], np.ndarray]:
  f = lambda x: 1 / np.cosh(x)
  return f
def get_candidate_2(p: float) -> Callable[[np.ndarray], np.ndarray]:
  # The theoretical optimizer for this inequality is a specific hyperbolic secant
  # function, which is an extremizer of a Gagliardo-Nirenberg-Sobolev inequality.
  k = (p - 2.0) / 2.0
  f = lambda x: np.power(1.0 / np.cosh(k * x), 1.0 / k)
  return f

get_candidate = get_candidate_1
