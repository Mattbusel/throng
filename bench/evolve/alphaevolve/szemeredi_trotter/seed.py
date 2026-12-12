import collections, copy, dataclasses, enum, functools, itertools, logging, math, random, re, sys, time, warnings
from typing import Any, Callable, Dict, List, Mapping, Sequence, Set, Tuple, Union
import numpy as np
import numba
from numba import njit


# --- notebook cell 2 ---
import numpy as np
from typing import Tuple, List
def search_for_best_construction(
    n: int,
) -> Tuple[int, List[Tuple[int, int, int]]]:
  """Implements the Elekes construction for generating points and lines.

  The point set is a tall grid (H ~ n^(2/3), W ~ n^(1/3)).
  The line set L consists of lines y = ax + b, where a and b are small integers.
  """
  if n <= 1:
    return 1, [(1, -1, 0)]

  H = int(np.round(n ** (2 / 3)))
  if H == 0:
    H = 1

  num_slopes = int(np.round(n ** (1 / 3)))
  if num_slopes == 0:
    num_slopes = 1

  num_intercepts_per_slope = n // num_slopes if num_slopes > 0 else n

  lines = []
  for a in range(1, num_slopes + 1):
    for b in range(1, num_intercepts_per_slope + 1):
      if len(lines) < n:
        lines.append((a, -1, -b))

  i = 1
  while len(lines) < n:
    lines.append((1, -1, -i))
    i += 1

  return H, lines
ns_to_test = [5, 9, 16, 20, 100, 1000]
