import collections, copy, dataclasses, enum, functools, itertools, logging, math, random, re, sys, time, warnings
from typing import Any, Callable, Dict, List, Mapping, Sequence, Set, Tuple, Union
import numpy as np
import numba
from numba import njit


def search_for_best_tiling(n):
    return [(r, c, 1, 1) for r in range(n) for c in range(n) if r != c]
