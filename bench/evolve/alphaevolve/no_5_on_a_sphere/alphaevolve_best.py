import collections, copy, dataclasses, enum, functools, itertools, logging, math, random, re, sys, time, warnings
from typing import Any, Callable, Dict, List, Mapping, Sequence, Set, Tuple, Union
import numpy as np
import numba
from numba import njit


# --- notebook cell 1 ---
construction_n_8_8_8 = [
    (7, 7, 5), (3, 7, 7), (1, 2, 0), (5, 0, 4), (0, 5, 0), (0, 6, 7),
    (4, 2, 2), (6, 1, 0), (7, 6, 1), (0, 0, 7), (2, 4, 6), (4, 6, 5),
    (1, 7, 1), (5, 4, 7), (7, 1, 0), (7, 3, 5), (1, 7, 2), (6, 0, 3),
    (1, 2, 4), (2, 3, 3), (6, 6, 2), (2, 5, 2), (0, 1, 5)
]

def search_for_best_construction(n=8):
    return construction_n_8_8_8
