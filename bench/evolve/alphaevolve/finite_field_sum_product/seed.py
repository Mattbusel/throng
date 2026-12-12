import collections, copy, dataclasses, enum, functools, itertools, logging, math, random, re, sys, time, warnings
from typing import Any, Callable, Dict, List, Mapping, Sequence, Set, Tuple, Union
import numpy as np
import scipy
import scipy.linalg as la
from scipy import integrate, optimize
import numba
from numba import njit


# --- notebook cell 5 ---
import itertools
import logging
import time
from scipy import integrate
import numpy as np
from scipy import optimize
import warnings
import random
import re
from typing import Callable, Mapping
from typing import Any, List, Tuple
import scipy.linalg as la
import collections
import copy
import math
import numba
from scipy.optimize import milp, LinearConstraint, Bounds
from itertools import product
njit = numba.njit
def search_for_best_construction(p: int) -> np.ndarray:
  """Constructs a set X in F_p of size floor(sqrt(p)).

  The goal is to minimize max(|X+X|, |X*X|).
  """
  # The size of the set is fixed to floor(sqrt(p)).
  size = int(math.sqrt(p))

  # A simple baseline construction: an arithmetic progression.
  # This construction has a very small sum set, but a large product set.
  # The challenge is to find a set where BOTH are small.
  x = np.arange(size, dtype=np.int64)

  return x
