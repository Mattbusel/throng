import collections, copy, dataclasses, enum, functools, itertools, logging, math, random, re, sys, time, warnings
from typing import Any, Callable, Dict, List, Mapping, Sequence, Set, Tuple, Union
import numpy as np
import scipy
import scipy.linalg as la
from scipy import integrate, optimize


# --- notebook cell 4 ---
def get_positions(n: int) -> list[float]:
  """
  Constructs a list of n floats that maximizes the score.

  The method is based on an analytical derivation that makes the inequality
  constraints in the scoring function tight. This leads to a recurrence
  relation p_i = p_{i+1} - 0.5 / (n - 1 - i). The value p_{n-1} is chosen
  to be close to its theoretical maximum, which is derived from the sum
  constraint sum(p_k - 0.5) < 0 and the positivity constraint p_k > 0.
  """
  if n == 0:
    return []
  if n == 1:
    # For n=1, score is positions[0] if positions[0] < 0.5. Maximize it.
    return [0.4999999999]

  # Calculate H_{n-1}, the (n-1)-th harmonic number, using numpy for speed.
  # Use float64 for precision with large n.
  h_n_minus_1 = np.sum(1.0 / np.arange(1, n, dtype=np.float64))

  # Theoretical max for p_{n-1} is 0.5 * H_{n-1} + 0.5 / n. We subtract a small epsilon.
  p_n_minus_1 = 0.5 * h_n_minus_1 + 0.5 / n - 1e-12

  # Using a numpy array is faster for allocation.
  positions = np.zeros(n, dtype=np.float64)
  positions[n - 1] = p_n_minus_1

  # Compute the rest of the positions via the recurrence.
  for i in range(n - 2, -1, -1):
    positions[i] = positions[i+1] - 0.5 / (n - 1.0 - i)

  return positions.tolist()
