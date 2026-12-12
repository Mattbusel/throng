import collections, copy, dataclasses, enum, functools, itertools, logging, math, random, re, sys, time, warnings
from typing import Any, Callable, Dict, List, Mapping, Sequence, Set, Tuple, Union
import numpy as np
import scipy
import scipy.linalg as la
from scipy import integrate, optimize
minimize = optimize.minimize


def search_for_best_polygon(num_vertex):
    angles = [2 * math.pi * i / num_vertex + 0.05 * math.sin(i * i) for i in range(num_vertex)]
    return [(math.cos(a), math.sin(a)) for a in angles]
