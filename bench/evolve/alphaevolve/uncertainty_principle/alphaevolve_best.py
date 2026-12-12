import collections, copy, dataclasses, enum, functools, itertools, logging, math, random, re, sys, time, warnings
from typing import Any, Callable, Dict, List, Mapping, Sequence, Set, Tuple, Union
import numpy as np
import scipy
import scipy.linalg as la
from scipy import integrate, optimize
import sympy
minimize = optimize.minimize


# --- notebook cell 13 ---
z_10 = [3.6331003, 5.6714292, 33.09981679, 38.35917516, 41.1543366, 50.98385922, 59.75317169, 94.27439607, 119.86075361, 136.35793559]

def get_roots(m=10):
    return z_10
