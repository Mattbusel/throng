import collections, copy, dataclasses, enum, functools, itertools, logging, math, random, re, sys, time, warnings
from typing import Any, Callable, Dict, List, Mapping, Sequence, Set, Tuple, Union
import numpy as np
import scipy
import scipy.linalg as la
from scipy import integrate, optimize


# --- notebook cell 2 ---
def get_positions(n: int) -> list[float]:
  """Returns n block positions maximizing overhang.

  Each position represents the right endpoint of a unit-width block.
  Blocks are stacked bottom to top, and the center of mass of all blocks
  above block i must lie within the support [positions[i]-1, positions[i]].

  The classic harmonic stacking gives overhang sum_{k=1}^{n} 1/(2k),
  but better constructions exist using counterweighting.
  """
  # Harmonic stacking baseline: each block extends 1/(2k) beyond the one above
  positions = []
  offset = 0.0
  for k in range(n, 0, -1):
    offset += 1.0 / (2 * k)
    positions.append(offset)
  positions.reverse()
  return positions
