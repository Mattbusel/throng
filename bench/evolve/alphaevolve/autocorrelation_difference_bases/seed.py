import collections, copy, dataclasses, enum, functools, itertools, logging, math, random, re, sys, time, warnings
from typing import Any, Callable, Dict, List, Mapping, Sequence, Set, Tuple, Union
import numpy as np
import scipy
import scipy.linalg as la
from scipy import integrate, optimize


# --- notebook cell 2 ---
import itertools
import logging
import time
from scipy import integrate
import numpy as np
from scipy import optimize
import warnings
from typing import Any, Callable, Mapping
def list_of_functions() -> float:
  """Returns a list of functions to try."""
  fun1 = lambda x: x**2 + 1.0 / (np.abs(x) + 1)
  fun1_str = 'x**2 + 1 / (|x| + 1)'
  fun2 = lambda x: x**2 + 1.0 / (np.abs(x) + 2)
  fun2_str = 'x**2 + 1 / (|x| + 2)'
  fun3 = lambda x: x**2 + 1.0 / (np.abs(x) + 3)
  fun3_str = 'x**2 + 1 / (|x| + 3)'
  fun4 = lambda x: 1 / (x**2 + 5) + 1.0 / (np.abs(x) + 4)
  fun4_str = '1 / (x**2 + 5) + 1 / (|x| + 4)'
  fun5 = lambda x: 1.0 / (x**2 + 3) + 1.0 / (x**4 + 5)
  fun5_str = '1 / (x**2 + 3) + 1 / (x**4 + 5)'
  fun6 = lambda x: 1.0 / (x**2 + 1) + 1.0 / (np.abs(x) + 6)
  fun6_str = '1 / (x**2 + 1) + 1 / (|x| + 6)'

  def fun7(x):
    if x < -0.5:
      return 0
    if x > 0.5:
      return 0
    return np.sqrt(x + 2)

  fun7_str = 'sqrt(x + 2) if x > -0.5 and x < 0.5 else 0'

  def fun8(x):
    if x < -0.2:
      return 0
    if x > 0.2:
      return 0
    return 1 / np.sqrt(3 * x + 0.1)

  fun8_str = '1 / sqrt(3*x + 0.1) if x > -0.2 and x < 0.2 else 0'

  return [fun1, fun2, fun3, fun4, fun5, fun6, fun7, fun8], [
      fun1_str,
      fun2_str,
      fun3_str,
      fun4_str,
      fun5_str,
      fun6_str,
      fun7_str,
      fun8_str,
  ]
