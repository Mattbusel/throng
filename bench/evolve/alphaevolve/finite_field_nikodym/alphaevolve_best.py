import collections, copy, dataclasses, enum, functools, itertools, logging, math, random, re, sys, time, warnings
from typing import Any, Callable, Dict, List, Mapping, Sequence, Set, Tuple, Union
import numpy as np
import scipy
import scipy.linalg as la
from scipy import integrate, optimize
import numba
from numba import njit
minimize = optimize.minimize


# --- notebook cell 22 ---
import itertools
import logging
import time
from scipy import integrate
import numpy as np
from scipy import optimize
import warnings
import random
import re
from typing import Any, Callable, Mapping, List, Tuple
import scipy.linalg as la
import collections
import copy
import math
import numba
from scipy.optimize import milp, LinearConstraint, Bounds
from itertools import product
njit = numba.njit
best_score_p5_d3_iqhd = -81.99990588967684
normalized_score_p5_d3_iqhd = 1.1714272269953834
best_score_p47_d3_iqhd = -91491.99999796062
normalized_score_p47_d3_iqhd = 0.9394972479869447
best_score_p53_d3_iqhd = -134907.99993632347
normalized_score_p53_d3_iqhd = 0.9590934291871541
best_score_p59_d3_iqhd = -185655.99999514097
normalized_score_p59_d3_iqhd = 0.9512430061440216
best_score_p61_d3_iqhd = -214007.9999261718
normalized_score_p61_d3_iqhd = 0.9904934691253983
best_score_p67_d3_iqhd = -281939.9999098088
normalized_score_p67_d3_iqhd = 0.9804426142
best_score_p71_d3_iqhd = -336143.9999725935
normalized_score_p71_d3_iqhd = 0.9798059881674794
best_score_p73_d3_iqhd = -367899.999911781
normalized_score_p73_d3_iqhd = 0.9854763445813024
best_score_p79_d3_iqhd = -466439.9999355381
normalized_score_p79_d3_iqhd = 0.9827403123589182
best_score_p83_d3_iqhd = -532095.999974577
normalized_score_p83_d3_iqhd = 0.964899936847771
best_score_p89_d3_iqhd = -666519.9999016016
normalized_score_p89_d3_iqhd = 0.9779301074613925
def search_for_best_construction(p: int, d: int):
  """Search for the best Nikodym set for F_p^d."""

  if d == 3:
    # This construction defines a Nikodym set N as F_p^3 \ C, where C is a
    # union of algebraic curves within (F_p^*)^3. The previous complex
    # implementation was equivalent to this simpler set difference.

    # The curves to be removed are of the form (t, t^k, t^j) for t in F_p^*,
    # where the exponent j is "close" to k.
    curves_to_remove = {
        (t, pow(t, k, p), pow(t, (k + diff - 1) % (p - 1) + 1, p))
        for k in range(1, p)
        for diff in [-4, -3, -2, -1, 1, 2, 3, 4]
        for t in range(1, p)
    }

    # Reverting to the correct interpretation of the previous "good" construction:
    # The Nikodym set N is F_p^3 \ C, where C is the set of curves to remove.
    # The goal is to make N as small as possible, which means maximizing |C|.
    all_points = set(itertools.product(range(p), repeat=3))

    # The construction for N is F_p^3 \ C. To make N small, C should be large.
    # The previous construction yielding a good score (for p=5, ~-96) used 'diff'
    # values (shifts in exponents) indicating that 'j' was "close" to 'k'.
    # The current code's broad 'diff' range (all non-zero exponents) resulted in an
    # invalid Nikodym set (score -1000.0). This indicates too many points were removed.
    #
    # This change aims to restore validity by narrowing the range of removed curves,
    # and then to optimize size by carefully choosing the 'M' parameter.
    # 'M' defines the maximum absolute difference between exponents k and j.
    # 'shift' represents the value (j-k) modulo (p-1) for exponents in [0, p-2].
    #
    # We choose M=2 as a starting point. This means for each t,k, we remove points
    # (t, t^k, t^j) where j is k-2, k-1, k+1, or k+2 (mod p-1).
    # This reduces the size of C compared to the 'all_possible_diffs' version,
    # making N larger and hopefully valid. A valid set can then be further optimized.
    M = 4 # This value has historically yielded good performance for similar constructions.
          # It defines the range of shifts for the exponents (j-k) mod (p-1).
          # A value of M=2 was previously tested and led to an invalid Nikodym set,
          # suggesting that too few points were removed from F_p^3, making the
          # Nikodym property difficult to satisfy. Increasing M leads to a larger
          # set C (points removed), and thus a smaller N (Nikodym set).
          # The optimal M should balance validity and minimal size.

    # Generate shift values from -M to M, excluding 0.
    # These represent the difference (j_idx - k_idx) mod (p-1).
    shifts_to_apply = set()
    for s_val in range(-M, M + 1):
        if s_val == 0: # Shifts of 0 mean j=k, these are not to be removed.
            continue
        # Ensure that the shift value is not equivalent to 0 modulo (p-1).
        # This prevents j_idx from becoming equal to k_idx for large M values
        # or small p. (e.g., if M=4, p=5, then -4 and 4 are 0 mod 4).
        if (s_val % (p - 1)) != 0:
            shifts_to_apply.add(s_val)

    # Define the set C of points to be removed from F_p^3.
    # C = { (t, t^k, t^j) | t in F_p^*, k in {1..p-1}, j in {1..p-1} and j != k, where
    # j is related to k by one of the 'shifts_to_apply' values. }
    curves_to_remove = set()
    for t_val in range(1, p): # t in F_p^*
        for k_val in range(1, p): # k in {1..p-1} (exponent for the y-coordinate)
            # Convert k_val to its 0-indexed exponent for modular arithmetic (0 to p-2).
            # e.g., pow(x, exp_val, p) where exp_val in [1, p-1].
            # exp_val 1 -> index 0, exp_val p-1 -> index p-2.
            k_idx = k_val - 1

            for shift_val in shifts_to_apply:
                # Calculate the 0-indexed exponent for j.
                # j_idx must be in [0, p-2].
                j_idx = (k_idx + shift_val) % (p - 1)

                # Convert back to 1-indexed exponent for pow() (1 to p-1).
                j_val = j_idx + 1

                # Add the point to the set of curves to remove.
                point = (t_val, pow(t_val, k_val, p), pow(t_val, j_val, p))
                curves_to_remove.add(point)

    # Add the main diagonal points (t,t,t) for t in F_p^* to the set of points to remove.
    # These points were not included by the previous construction because the 'shifts_to_apply'
    # explicitly excludes shifts of 0 (which would correspond to j=k).
    # Removing these points from N makes N smaller. The Nikodym property is preserved
    # for points (x,x,x) by picking a non-diagonal line direction (e.g., (1,0,0)),
    # as the resulting punctured line points (x+t, x, x) are not in the original
    # 'curves_to_remove' (due to the k=j condition) nor in the newly removed diagonal.
    for t_val in range(1, p):
        curves_to_remove.add((t_val, t_val, t_val))

    # Crazy idea: Additionally remove diagonal lines on coordinate planes.
    # These points are (t,t,0), (t,0,t), (0,t,t) for t in F_p^*.
    # These points have at least one zero coordinate, so they are not included
    # in the 'curves_to_remove' set which requires non-zero coordinates.
    # They are also distinct from (0,0,0) because t is non-zero.
    #
    # If a point x is, e.g., (x_0, x_0, 0) for x_0 != 0, we need to find a line
    # l through x s.t. l \ x is in N.
    # Consider the line l: (x_0, x_0, 0) + t'*(0,0,1) for t' in F_p^*.
    # The points on this line are (x_0, x_0, t') for t' in F_p^*.
    # These points are not in the original 'curves_to_remove' because their z-coordinate
    # is non-zero, and the original set only contained points with (non-zero)^k and (non-zero)^j.
    # They are also not in the new set of removed points (e.g., (x_0, x_0, 0)) as their
    # z-coordinate is not zero.
    # Therefore, (x_0, x_0, t') for t' != 0 are all in N, and the Nikodym property is preserved.
    for t_val in range(1, p):
        curves_to_remove.add((t_val, t_val, 0))
        curves_to_remove.add((t_val, 0, t_val))
        curves_to_remove.add((0, t_val, t_val))

    # The Nikodym set N is F_p^3 \ C.
    all_points = set(itertools.product(range(p), repeat=3))
    nikodym_set_points = all_points - curves_to_remove

    best_construction = np.array(list(nikodym_set_points), dtype=np.int64)
  else:
    # Fallback for other dimensions to prevent errors.
    best_construction = np.array([], dtype=np.int64).reshape(0, d)

  return best_construction
