import collections, copy, dataclasses, enum, functools, itertools, logging, math, random, re, sys, time, warnings
from typing import Any, Callable, Dict, List, Mapping, Sequence, Set, Tuple, Union
import numpy as np
import scipy
import scipy.linalg as la
from scipy import integrate, optimize
import numba
from numba import njit
minimize = optimize.minimize


# --- notebook cell 1 ---
A=[0, 1, 4, 6]
B=[0, 1, 70, 83, 255, 297, 384, 391, 550, 555, 647, 656, 710, 996, 1020, 1232, 1257, 1272, 1452, 1456, 1536, 1614, 1745, 1765, 1948, 2047, 2150, 2188, 2214, 2395, 2407, 2585, 2612, 2628, 2739, 2758, 2858, 2902, 2974, 3006, 3027, 3245, 3392, 3477, 3526, 3615, 3675, 3727, 3849, 3906, 3935, 4043, 4049, 4253, 4410, 4445, 4578, 4580, 4821, 4855, 4911, 4934, 4973, 5032, 5099, 5149, 5160, 5411, 5452, 5518, 5526, 5658, 5833, 5855, 5926, 5943, 5957, 5994, 6139, 6185, 6281, 6592, 6622, 6669, 6687, 6697, 6742, 6745, 6778, 6967]

def search_for_best_basis():
    return combine_A_B(A, B, 89**2 + 89 + 1)
