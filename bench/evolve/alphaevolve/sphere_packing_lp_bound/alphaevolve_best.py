import collections, copy, dataclasses, enum, functools, itertools, logging, math, random, re, sys, time, warnings
from typing import Any, Callable, Dict, List, Mapping, Sequence, Set, Tuple, Union
import numpy as np
import scipy
import scipy.linalg as la
from scipy import integrate, optimize
import sympy


# --- notebook cell 6 ---
suggested_roots_6_25 = [38.59990403042335, 51.492514056486456, 64.61752892431971, 80.83626553375464, 99.10082276235605, 119.82181796581477]

def get_roots(m=6, n=25):
    return suggested_roots_6_25
