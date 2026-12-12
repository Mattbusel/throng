import collections, copy, dataclasses, enum, functools, itertools, logging, math, random, re, sys, time, warnings
from typing import Any, Callable, Dict, List, Mapping, Sequence, Set, Tuple, Union
import numpy as np
import scipy
import scipy.linalg as la
from scipy import integrate, optimize
import numba
from numba import njit
minimize = optimize.minimize


# --- notebook cell 21 ---
def search_for_best_construction(p: int, d: int):
  """Search for the best Nikodym set for F_p^d."""

  if d == 3:
    # For p >= 5, a smaller construction is the union of the set of points
    # with no zero coordinates and the three coordinate axes.
    # The size is (p-1)^3 + 3p - 2.
    # For p=3, the original construction of size p(p-1)^2 = 12 is better
    # than this construction which would have size (3-1)^3 + 3*3 - 2 = 15.
    if p == 3:
      # For p=3, the set N = {(x,y,z) | z=xy} is a Nikodym set of size p^2=9.
      # This is smaller than the previous p(p-1)^2=12 construction.
      # This construction works because for any point (a,b,c), we can find a
      # line direction v such that the other two points on the line lie on
      # the surface z=xy. This holds specifically for p=3.
      points = []
      for x_coord in range(p):
        for y_coord in range(p):
          z_coord = (x_coord * y_coord) % p
          points.append([x_coord, y_coord, z_coord])
      best_construction = np.array(points, dtype=np.int64)
    elif p >= 5:
      # For p >= 5, a very good construction is the union of points with no zero
      # coordinates and the three coordinate axes. Its size is (p-1)^3 + 3p - 2.
      # This construction for p >= 5 is based on the union of points with no zero
      # coordinates and the three coordinate axes, with a further reduction.
      # The base size is (p-1)^3 + 3p - 2.
      # The "crazy" idea is to improve this by removing specific algebraic curves
      # from the set of points with no zero coordinates, while retaining the
      # Nikodym property.

      # Points with no zero coordinates
      core_points = set(itertools.product(range(1, p), repeat=3))

      # Remove the first twisted cubic C1 = {(t, t^2, t^3) | t in F_p^*}.
      # These points are of the form (t, t^2, t^3).
      # For t in F_p^*, all coordinates are non-zero, so they are in core_points.
      twisted_cubic_1_to_remove = set()
      for t in range(1, p):
        x = t
        y = (t * t) % p
        z = (t * t * t) % p
        twisted_cubic_1_to_remove.add((x, y, z))

      core_points -= twisted_cubic_1_to_remove

      # Remove a second twisted cubic C2 = {(t, t^-1, t^-2) | t in F_p^*}.
      # These points are also in F_p^* for t in F_p^*.
      # This curve intersects C1 only at (1,1,1) because t^2=t^-1 => t^3=1,
      # and t^3=t^-2 => t^5=1. Since gcd(3,5)=1, this implies t^1=1.
      # So, removing C2 reduces the size by (p-1)-1 = p-2 additional points.
      twisted_cubic_2_to_remove = set()
      for t_val in range(1, p):
        t = t_val % p
        t_inv = pow(
            t, p - 2, p
        )  # t^(p-2) mod p is t^-1 mod p by Fermat's Little Theorem
        t_inv_sq = pow(t_inv, 2, p)  # (t^-1)^2 = t^-2 mod p
        x = t
        y = t_inv
        z = t_inv_sq
        twisted_cubic_2_to_remove.add((x, y, z))

      core_points -= twisted_cubic_2_to_remove

      # Points on the axes
      axis_points = set()
      for t in range(p):
        axis_points.add((t, 0, 0))
        axis_points.add((0, t, 0))
        axis_points.add((0, 0, t))

      all_points = list(core_points) + list(axis_points)
      best_construction = np.array(all_points, dtype=np.int64)
    else:  # Should not be reached for odd primes
      # Fallback to original p=3 construction for safety, though it's unused.
      points = []
      for x_coord in range(p):
        for y_coord in range(1, p):
          for z_coord in range(1, p):
            points.append([x_coord, y_coord, z_coord])
      best_construction = np.array(points, dtype=np.int64)

  else:
    # Fallback for other dimensions to prevent errors.
    best_construction = np.array([], dtype=np.int64).reshape(0, d)

  return best_construction
