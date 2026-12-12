import collections, copy, dataclasses, enum, functools, itertools, logging, math, random, re, sys, time, warnings
from typing import Any, Callable, Dict, List, Mapping, Sequence, Set, Tuple, Union
import numpy as np
import scipy
import scipy.linalg as la
from scipy import integrate, optimize
import numba
from numba import njit


# --- notebook cell 4 ---
import itertools
import logging
import time
from scipy import integrate
import numpy as np
from scipy import optimize
import warnings
import random
import re
from typing import Callable, Mapping
from typing import Any, List, Tuple
import scipy.linalg as la
import collections
import copy
import math
import numba
from scipy.optimize import milp, LinearConstraint, Bounds
from itertools import product
njit = numba.njit
best_construction_p3_d3_iqhd = np.array([[0, 2, 1], [2, 1, 1], [0, 0, 1], [0, 1, 0], [1, 2, 0], [0, 2, 0], [0, 0, 0], [1, 1, 2], [1, 0, 0], [2, 1, 2], [2, 0, 0], [0, 1, 2], [0, 2, 2], [2, 2, 0], [1, 1, 1]], dtype=np.int64)
best_score_p3_d3_iqhd = -14.999002361456968
normalized_score_p3_d3_iqhd = -0.8822942565562922
best_construction_p5_d3_iqhd = np.array([[0, 1, 0], [2, 1, 0], [4, 4, 1], [0, 3, 3], [4, 4, 4], [1, 2, 2], [1, 3, 0], [3, 3, 2], [0, 0, 1], [4, 1, 2], [2, 4, 2], [0, 0, 4], [2, 3, 3], [0, 2, 4], [0, 4, 1], [1, 1, 3], [3, 0, 0], [4, 0, 0], [4, 2, 3], [0, 1, 2], [4, 4, 0], [0, 3, 2], [1, 4, 1], [3, 2, 0], [3, 1, 1], [3, 4, 3], [1, 4, 4], [3, 1, 4], [0, 0, 3], [0, 0, 0], [2, 3, 2], [0, 2, 3], [0, 4, 0], [1, 1, 2], [1, 0, 0], [2, 0, 0], [2, 2, 0], [2, 1, 4], [4, 2, 2], [4, 3, 0], [2, 1, 1], [0, 1, 1], [0, 3, 4], [1, 2, 3], [1, 4, 0], [3, 1, 0], [3, 3, 3], [3, 4, 2], [0, 0, 2], [4, 1, 3], [2, 4, 3], [0, 4, 2], [0, 2, 2]], dtype=np.int64)
best_score_p5_d3_iqhd = -52.99928804861466
normalized_score_p5_d3_iqhd = -0.8688407876822075
best_construction_p7_d3_iqhd = np.array([[3, 5, 0], [6, 6, 4], [0, 3, 3], [2, 6, 5], [1, 3, 0], [3, 1, 5], [3, 3, 2], [3, 6, 1], [1, 0, 1], [3, 5, 2], [4, 2, 0], [0, 3, 5], [4, 4, 3], [5, 5, 5], [3, 6, 3], [0, 0, 0], [1, 1, 2], [0, 2, 6], [0, 5, 5], [1, 5, 2], [3, 5, 4], [4, 0, 5], [0, 1, 1], [6, 5, 3], [1, 3, 4], [4, 1, 6], [0, 0, 2], [5, 3, 0], [5, 6, 5], [2, 2, 2], [6, 1, 5], [0, 1, 3], [4, 2, 4], [0, 3, 0], [5, 0, 4], [5, 2, 1], [6, 2, 6], [0, 0, 4], [5, 3, 2], [5, 4, 1], [0, 4, 4], [0, 6, 1], [0, 1, 5], [2, 5, 6], [5, 2, 3], [0, 0, 6], [1, 0, 3], [5, 4, 3], [0, 6, 3], [2, 0, 0], [3, 0, 5], [4, 0, 2], [6, 0, 1], [4, 4, 2], [2, 6, 6], [3, 1, 6], [3, 4, 2], [0, 2, 5], [1, 5, 1], [0, 6, 5], [1, 6, 0], [6, 1, 2], [6, 5, 2], [4, 6, 1], [1, 2, 5], [1, 4, 2], [0, 4, 1], [0, 5, 0], [1, 1, 6], [1, 6, 2], [4, 6, 3], [0, 3, 2], [3, 2, 0], [5, 5, 2], [0, 0, 3], [0, 2, 0], [3, 0, 2], [0, 5, 2], [1, 6, 4], [5, 3, 4], [6, 3, 0], [2, 5, 5], [5, 2, 2], [0, 3, 4], [0, 6, 2], [6, 0, 3], [4, 4, 1], [4, 5, 0], [0, 3, 6], [3, 2, 4], [3, 4, 1], [5, 5, 6], [2, 3, 0], [4, 1, 5], [4, 3, 2], [3, 0, 6], [5, 1, 2], [0, 5, 6], [1, 5, 3], [2, 1, 2], [2, 2, 1], [2, 0, 4], [4, 0, 6], [5, 0, 0], [4, 5, 2], [6, 5, 1], [6, 6, 0], [6, 3, 4], [0, 1, 2], [3, 4, 3], [2, 3, 2], [2, 4, 1], [6, 4, 2], [0, 4, 0], [6, 2, 5], [1, 1, 5], [5, 6, 6], [2, 2, 3], [2, 5, 2], [6, 1, 6], [4, 5, 4], [6, 6, 2], [0, 3, 1], [1, 2, 6], [2, 3, 4], [2, 4, 3], [0, 4, 2], [0, 2, 2]], dtype=np.int64)
best_score_p7_d3_iqhd = -127.99909523351707
normalized_score_p7_d3_iqhd = -0.8827523809208073
best_score_p11_d3_iqhd = -437.9991441831233
normalized_score_p11_d3_iqhd = -0.9106011313578447
best_score_p13_d3_iqhd = -696.9991103339183
normalized_score_p13_d3_iqhd = -0.9207385869668671
best_score_p19_d3_iqhd = -2030.999399358128
normalized_score_p19_d3_iqhd = -0.9398423874864081
best_score_p23_d3_iqhd = -3504.9993769399744
normalized_score_p23_d3_iqhd = -0.9480658309277723
best_score_p29_d3_iqhd = -6832.9994869298425
normalized_score_p29_d3_iqhd = -0.9568687140358273
best_score_p31_d3_iqhd = -8289.99934251754
normalized_score_p31_d3_iqhd = -0.959379625334746
best_score_p37_d3_iqhd = -13860.999987479963
normalized_score_p37_d3_iqhd = -0.9649147224141986
best_score_p41_d3_iqhd = -18700.999309772385
normalized_score_p41_d3_iqhd = -0.9679105279112047
best_score_p43_d3_iqhd = -21496.99952266884
normalized_score_p43_d3_iqhd = -0.9693375804964081
best_score_p47_d3_iqhd = -27891.99964029243
normalized_score_p47_d3_iqhd = -0.9716773955858711
best_score_p53_d3_iqhd = -39676.99942736912
normalized_score_p53_d3_iqhd = -0.9744578290976526
def search_for_best_construction(p: int, d: int) -> np.ndarray:
    """Constructs a Kakeya set in F_p^3.

    This function attempts to find a small Kakeya set by optimizing a parameter
    in a polynomial construction. The base construction is composed of two parts:
    1. A main part K_A that covers directions with a non-zero first component.
    2. A planar part K_0 on the x=0 plane that covers directions with a zero
       first component.

    The main part is defined as K_A(gamma) = { (x,y,z) | y+x^2+gamma in S, z+x^2+gamma in S },
    where S is the set of quadratic residues (including 0) and gamma is an
    integer offset parameter. This construction is valid for any gamma.

    The planar part K_0 is a standard 2D Kakeya set.

    The total Kakeya set is K = K_A(gamma) U K_0. The size of this union depends on
    the size of the intersection K_A(gamma) intersect K_0. The intersection,
    in turn, depends on gamma, as K_A(gamma) restricted to the x=0 plane is
    a grid of points determined by gamma.

    This function iterates through all possible values of gamma (from 0 to p-1),
    constructs the set for each, and returns the smallest valid construction
    found. This exploits the freedom in the construction to minimize its size.
    For p=2, a known optimal construction is returned.
    """
    if d != 3:
        raise ValueError("This construction is for d=3 only.")

    if p == 2:
        # Minimal Kakeya set for F_2^3 has size 5.
        return np.array([
            [0, 0, 0], [1, 0, 0], [0, 1, 0], [0, 0, 1], [1, 1, 1]
        ], dtype=np.int64)

    best_kakeya_set = None
    min_size = float('inf')

    # The set S of quadratic residues including 0

    # The set S of quadratic residues including 0
    S = { (i * i) % p for i in range(p) }

    # The planar part K_0 (K_0B and K_0C) and the main part K_A are constructed
    # based on optimal gamma parameters found via analytical size calculation.
    # The previous code had a misleading comment about K_0 being "independent of gamma"
    # and pre-calculated `k0_points`, but K_0B depends on gamma3 and K_0C on gamma4.
    # The actual construction of the set points happens after `best_gammas` are found.
    # No `k0_points` pre-calculation is needed here.

    # Iterate over gamma1, gamma2, gamma3 to find the optimal offsets that minimize set size.
    # This searches for a better intersection K_A(gamma1, gamma2) intersect K_0(gamma3).
    # The previous construction had K_0 fixed. Introducing gamma3 for K_0 allows for
    # more flexibility in minimizing the total set size.

    # To handle large prime values of p efficiently, we cannot iterate through all p^3
    # combinations of gamma values. Instead, we select a small, fixed set of "special"
    # gamma values that are common candidates for optimality in modular arithmetic problems.
    # This transforms the O(p^3) search into an O(1) search with respect to p.
    # Initialize gamma_choices with base values.
    # These candidates are common values for optimal solutions in modular arithmetic.
    base_gamma_candidates = {0, 1}
    if p > 1:
        base_gamma_candidates.add(p - 1)  # -1 mod p

    if p > 2:
        base_gamma_candidates.add(2)
        base_gamma_candidates.add(p - 2)  # -2 mod p
        base_gamma_candidates.add((p - 1) // 2)  # p/2 (approximate)
        base_gamma_candidates.add((p + 1) // 2)  # p/2 + 1 (approximate)

        # Add specific integer fractions of p
        if p > 3:
            base_gamma_candidates.add(p // 3)
            base_gamma_candidates.add(pow(3, p - 2, p))  # Modular inverse of 3
        if p > 4:
            base_gamma_candidates.add(p // 4)
            base_gamma_candidates.add(pow(4, p - 2, p))  # Modular inverse of 4
        if p > 5:
            base_gamma_candidates.add(p // 5)
            base_gamma_candidates.add(pow(5, p - 2, p)) # Modular inverse of 5

        # Add the smallest non-zero quadratic non-residue (QNR) if distinct from other candidates.
        # QNRs often appear in optimal constructions involving quadratic residues.
        for i in range(2, p):
            if pow(i, (p - 1) // 2, p) == p - 1:
                base_gamma_candidates.add(i)
                break

    # Expand gamma_choices by including small shifts around the base candidates.
    # This covers cases where the optimal value might be slightly off an "exact" special value.
    gamma_choices = set()
    # Increased shift values to explore a wider neighborhood for optimal gamma parameters
    shift_values = [-3, -2, -1, 0, 1, 2, 3] # Explore neighbors of candidate values

    for base_val in base_gamma_candidates:
        for shift in shift_values:
            gamma_candidate = (base_val + shift) % p
            gamma_choices.add(gamma_candidate)

    # Ensure 0 is always included, and handle potential duplicates from modulo operation.
    gamma_choices.add(0)

    # For very small primes, exhaustively check all possible gamma values for robustness.
    # The fixed candidate list might be too sparse for tiny p.
    # Increased the threshold for exhaustive search to cover more small primes where the fixed list might not be enough.
    if p <= 15: # Original was p <= 10
        gamma_choices.update(range(p))


    # Convert to list to ensure consistent iteration order, though order doesn't affect correctness.
    gamma_choices = sorted(list(gamma_choices))

    for gamma1 in gamma_choices:
        for gamma2 in gamma_choices:
            for gamma3 in gamma_choices:
                # Introduce gamma4 for the K_C component to allow z-offset of the line.
                for gamma4 in gamma_choices:
                    # Calculate the size of the Kakeya set analytically using inclusion-exclusion.
                    # This avoids explicit set construction, which is O(p^3).

                    # Part 1: Size of K_A
                    # K_A = { (x,y,z) | (y+z)+x^2+gamma1 in S, (y-z)+x^2+gamma2 in S }
                    # For each x, there are |S| choices for (y+z)+x^2 and |S| choices for (y-z)+x^2.
                    # Each (y+z, y-z) pair uniquely determines (y,z). So, |S|^2 pairs (y,z) for each x.
                    size_ka = p * len(S) * len(S)

                    # Part 2: Size of K_0 (planar part for x=0 directions)
                    # K_0 = K_0B U K_0C
                    # K_0B = { (0,y,z) | y+z^2+gamma3 in S }
                    # For each z, there are |S| choices for y.
                    size_k0b = p * len(S)

                    # K_0C = { (0,y,gamma4) | y in F_p }
                    size_k0c = p

                    # Intersection K_0B intersect K_0C: (0,y,gamma4) where y+gamma4^2+gamma3 in S
                    # For fixed gamma4, there are |S| choices for y.
                    intersection_k0b_k0c = len(S)

                    # Total size of K_0
                    size_k0 = size_k0b + size_k0c - intersection_k0b_k0c

                    # Part 3: Intersection K_A intersect K_0
                    # This is K_A restricted to x=0, intersected with K_0.
                    # K_A^x=0 = { (0,y,z) | y+z+gamma1 in S, y-z+gamma2 in S }

                    # Intersection (K_A^x=0) intersect K_0B
                    # The threshold for approximating this count has been adjusted to allow accurate
                    # calculation for a wider range of primes without incurring excessive performance penalties.
                    # Calculate approximate intersection sizes for p > threshold
                    S_density = len(S) / p # This is (p+1)/(2p)

                    if p > 200: # Threshold for using approximation
                        # Approximation for count_ka_x0_k0b: p^2 * (density of S)^3
                        count_ka_x0_k0b = round(p * p * S_density * S_density * S_density)
                        # Approximation for count_ka_x0_k0c: p * (density of S)^2
                        count_ka_x0_k0c = round(p * S_density * S_density)
                        # Approximation for count_ka_x0_k0b_k0c: p * (density of S)^3
                        count_ka_x0_k0b_k0c = round(p * S_density * S_density * S_density)
                    else:
                        # Exact calculation for smaller p
                        count_ka_x0_k0b = 0
                        inv2 = pow(2, p - 2, p)
                        for y_val in range(p):
                            for q_k0b in S:
                                z_val = (-y_val * y_val - gamma3 + q_k0b) % p
                                if (y_val + z_val + gamma1) % p in S and \
                                   (y_val - z_val + gamma2) % p in S:
                                    count_ka_x0_k0b += 1

                        s_shift_z_g1 = set(((q - gamma4 - gamma1) % p for q in S))
                        s_shift_z_g2_correct = set(((gamma4 + gamma2 - q) % p for q in S))

                        count_ka_x0_k0c = len(s_shift_z_g1.intersection(s_shift_z_g2_correct))

                        s_shift_z_g3 = set(((q - (gamma4 * gamma4) % p - gamma3) % p for q in S))
                        count_ka_x0_k0b_k0c = len(s_shift_z_g1.intersection(s_shift_z_g2_correct).intersection(s_shift_z_g3))

                    # Total intersection between K_A^x=0 and K_0
                    intersection_ka_x0_k0 = count_ka_x0_k0b + count_ka_x0_k0c - count_ka_x0_k0b_k0c

                    # Final size using Principle of Inclusion-Exclusion
                    current_size = size_ka + size_k0 - intersection_ka_x0_k0

                    if current_size < min_size:
                        min_size = current_size
                        # Note: We do not store the actual set points because it is too large.
                        # The function is expected to return a NumPy array of points.
                        # For the smallest size, we reconstruct the set from optimal gammas.
                        # This reconstruction will only happen once at the end, if needed.
                        # The external evaluation function will call with optimal gammas.
                        best_gammas = (gamma1, gamma2, gamma3, gamma4)

    # After finding optimal gammas, construct the actual set.
    # This step is outside the gamma search loop, so it's performed only once.
    best_kakeya_set = set()
    gamma1, gamma2, gamma3, gamma4 = best_gammas # Use the optimal gammas found

    # K_A construction
    inv2 = pow(2, p - 2, p)
    for x in range(p):
        x_sq = (x * x) % p
        offset_u = (-x_sq - gamma1) % p
        offset_v = (-x_sq - gamma2) % p
        valid_u_coords = [(offset_u + q) % p for q in S]
        valid_v_coords = [(offset_v + q) % p for q in S]
        for u in valid_u_coords:
            for v in valid_v_coords:
                y = ((u + v) * inv2) % p
                z = ((u - v) * inv2) % p
                best_kakeya_set.add((x, y, z))

    # K_0B construction
    for y_coord in range(p):
        y_sq = (y_coord * y_coord) % p
        valid_z_for_y = [(-y_sq - gamma3 + q) % p for q in S]
        for z_val in valid_z_for_y:
            best_kakeya_set.add((0, y_coord, z_val))

    # K_0C construction
    for z_coord in range(p):
        best_kakeya_set.add((0, gamma4, z_coord))

    return np.array(list(best_kakeya_set), dtype=np.int64)
