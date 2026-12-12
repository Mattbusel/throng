import collections, copy, dataclasses, enum, functools, itertools, logging, math, random, re, sys, time, warnings
from typing import Any, Callable, Dict, List, Mapping, Sequence, Set, Tuple, Union
import numpy as np
import scipy
import scipy.linalg as la
from scipy import integrate, optimize


def search_for_best_packings_3d(num_cubes):
    k = int(np.ceil(num_cubes ** (1 / 3) - 1e-9))
    return [(1.01 * (i % k), 1.01 * (i // k % k), 1.01 * (i // (k * k)), 0.0, 0.0, 0.0) for i in range(num_cubes)]
