import collections, copy, dataclasses, enum, functools, itertools, logging, math, random, re, sys, time, warnings
from typing import Any, Callable, Dict, List, Mapping, Sequence, Set, Tuple, Union
import numpy as np
import numba
from numba import njit


# --- notebook cell 3 ---
import numpy as np
def get_points(n: int) -> np.ndarray:
    # Generates random points in the unit square
    return np.random.rand(n, 2)
