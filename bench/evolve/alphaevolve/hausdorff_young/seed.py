import collections, copy, dataclasses, enum, functools, itertools, logging, math, random, re, sys, time, warnings
from typing import Any, Callable, Dict, List, Mapping, Sequence, Set, Tuple, Union
import numpy as np
import scipy
import scipy.linalg as la
from scipy import integrate, optimize
minimize = optimize.minimize


# --- notebook cell 4 ---
def get_candidate_and_truncation(
    p: float,
) -> tuple[Callable[[np.ndarray], np.ndarray], float, float, int]:
  del p

  r1, r2, j = 10.0, 10.0, 500

  def candidate_fn(x: np.ndarray) -> np.ndarray:
    return x

  return candidate_fn, r1, r2, j
