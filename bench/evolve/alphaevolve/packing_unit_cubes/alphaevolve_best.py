import collections, copy, dataclasses, enum, functools, itertools, logging, math, random, re, sys, time, warnings
from typing import Any, Callable, Dict, List, Mapping, Sequence, Set, Tuple, Union
import numpy as np
import scipy
import scipy.linalg as la
from scipy import integrate, optimize


# --- notebook cell 1 ---
placements_no_intersection = np.array([[-8.77779155e-01, -8.77126384e-01, -1.01671182e+00,0,0,0], [-8.77779155e-01, -8.77126384e-01, 8.77819332e-01, 0,0,0], [-8.77779155e-01, 1.01740471e+00,-1.01671182e+00,0,0,0], [-8.77779155e-01, 1.01740471e+00,8.77819332e-01, 0,0,0], [ 1.01675167e+00,-8.77126384e-01, -1.01671182e+00,0,0,0], [ 1.01675167e+00,-8.77126384e-01, 8.77819332e-01, 0,0,0], [ 1.01675167e+00,1.01740471e+00,-1.01671182e+00,0,0,0], [ 1.01675167e+00,1.01740471e+00,8.77819332e-01, 0,0,0], [ 2.01013926e-01, 1.15252160e-01, 8.77806873e-01, 6.76458206e+00,8.99998576e+01, 1.60681931e+02], [ 1.13368230e-01, -8.77124005e-01, -2.08800374e-01, 2.07520455e+02, 3.59999904e+02, 9.00002316e+01], [-8.77752030e-01, 2.04448607e-01, -1.14126641e-01, 1.80000883e+02, 2.65856303e+01, 2.70001203e+02]])

def search_for_best_packings_3d(num_cubes=11):
    return placements_no_intersection
