import collections, copy, dataclasses, enum, functools, itertools, logging, math, random, re, sys, time, warnings
from typing import Any, Callable, Dict, List, Mapping, Sequence, Set, Tuple, Union
import numpy as np
import scipy
import scipy.linalg as la
from scipy import integrate, optimize
import numba
from numba import njit


# --- notebook cell 7 ---
def search_for_best_construction(p: int, d: int):
  """Search for the best Kakeya set for F_p^d."""

  # start from an arbitrary Kakeya set that works for p=3 d=3
  best_construction = np.array(
      [
          [0, 1, 2],
          [1, 1, 1],
          [1, 0, 1],
          [0, 1, 1],
          [0, 0, 2],
          [0, 0, 0],
          [2, 2, 2],
          [1, 2, 0],
          [2, 2, 0],
          [1, 2, 2],
          [1, 1, 0],
          [1, 0, 0],
          [1, 0, 2],
          [2, 1, 1],
          [2, 2, 1],
          [2, 0, 1],
          [2, 0, 0],
          [2, 0, 2],
      ],
      dtype=np.int64,
  )

  return best_construction
