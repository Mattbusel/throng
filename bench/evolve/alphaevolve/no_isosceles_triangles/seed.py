import collections, copy, dataclasses, enum, functools, itertools, logging, math, random, re, sys, time, warnings
from typing import Any, Callable, Dict, List, Mapping, Sequence, Set, Tuple, Union
import numpy as np
import scipy
import scipy.linalg as la
from scipy import integrate, optimize


# --- notebook cell 3 ---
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
from typing import Any, List, Tuple, Dict
import scipy.linalg as la
import collections
import copy
import math
from numba import njit, typed, types
from scipy.optimize import milp, LinearConstraint, Bounds
from itertools import product
def search_for_best_construction(n: int) -> List[Tuple[int, int]]:
  """Returns a set of points in an n x n grid with no isosceles triangles.

  This function implements a simple construction to start with. It's not great,
  and it clearly contains isosceles triangles.
  """

  allowed_coords = [i for i in range(n) if i == 0 or i == 1]

  construction = list(itertools.product(allowed_coords, allowed_coords))

  return construction
