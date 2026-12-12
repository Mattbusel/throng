import collections, copy, dataclasses, enum, functools, itertools, logging, math, random, re, sys, time, warnings
from typing import Any, Callable, Dict, List, Mapping, Sequence, Set, Tuple, Union
import numpy as np
import scipy
import scipy.linalg as la
from scipy import integrate, optimize
import numba
from numba import njit


def construct_packing(num_circles):
    k = 5
    r = 0.5 / k
    c = np.array([[(2 * (i % k) + 1) * r, (2 * (i // k) + 1) * r] for i in range(num_circles)])
    return c, np.full(num_circles, r * 0.999), 1.0, 1.0
