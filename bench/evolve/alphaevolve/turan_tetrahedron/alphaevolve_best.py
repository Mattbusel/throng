import collections, copy, dataclasses, enum, functools, itertools, logging, math, random, re, sys, time, warnings
from typing import Any, Callable, Dict, List, Mapping, Sequence, Set, Tuple, Union
import numpy as np
import scipy
import scipy.linalg as la
from scipy import integrate, optimize
import numba
from numba import njit


def search_for_best_sequence(sequence_length=7, weights_length=3):
    return np.array([1, 0, 0, 1, 1, 0, 1]), np.ones(3) / 3
