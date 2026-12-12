import collections, copy, dataclasses, enum, functools, itertools, logging, math, random, re, sys, time, warnings
from typing import Any, Callable, Dict, List, Mapping, Sequence, Set, Tuple, Union
import numpy as np
import scipy
import scipy.linalg as la
from scipy import integrate, optimize
import numba
from numba import njit
minimize = optimize.minimize


# --- notebook cell 3 ---
import itertools
import logging
import time
from scipy import integrate
import numpy as np
from scipy import optimize
import warnings
import random
import re
from typing import Any, List, Tuple
from typing import Callable, Mapping, Set
import scipy.linalg as la
import collections
import copy
import math
import numba
njit = numba.njit
def greedy_difference_basis(target_coverage_A, max_elements_A, max_val_A):
  """Greedily constructs a difference basis A trying to cover 1 to target_coverage_A.

  Stops if target_coverage_A is met, max_elements_A is reached, or no good next
  element is found.
  """
  A = {0}  # Start with 0 to make differences easier
  differences_A = {0}  # To store |a_i - a_j|

  current_max_covered_A = 0

  # print(f"Greedy A: Target coverage {target_coverage_A}, max elements {max_elements_A}, max val {max_val_A}")

  for _ in range(max_elements_A - 1):  # We already have one element (0)
    best_next_a = -1
    best_new_coverage_extension = (
        current_max_covered_A  # How far does it extend contiguous coverage
    )

    # Try candidate next elements
    # Candidates could be random or sequential
    for candidate_a in range(1, max_val_A + 1):
      if candidate_a in A:
        continue

      # Calculate new differences if candidate_a is added
      temp_new_diffs = set()
      for existing_a in A:
        temp_new_diffs.add(abs(candidate_a - existing_a))

      # Check how far contiguous coverage extends
      temp_all_diffs = differences_A.union(temp_new_diffs)

      temp_max_contiguously_covered = 0
      for i in range(
          1, len(temp_all_diffs) + target_coverage_A + 2
      ):  # Check a bit beyond
        if i not in temp_all_diffs:
          temp_max_contiguously_covered = i - 1
          break
      else:  # All checked were covered
        temp_max_contiguously_covered = (
            max(temp_all_diffs) if temp_all_diffs else 0
        )

      if temp_max_contiguously_covered > best_new_coverage_extension:
        best_new_coverage_extension = temp_max_contiguously_covered
        best_next_a = candidate_a

      if temp_max_contiguously_covered == best_new_coverage_extension:
        if np.random.rand() < 0.5:  # Randomly break ties
          best_next_a = candidate_a

    if best_next_a != -1:
      # print(f"  Greedy A: Adding {best_next_a}. New contiguous coverage extends to {best_new_coverage_extension}")
      A.add(best_next_a)
      new_diffs_with_best_a = set()
      for existing_a in A - {
          best_next_a
      }:  # Differences with elements already in A before adding best_next_a
        new_diffs_with_best_a.add(abs(best_next_a - existing_a))
      differences_A.update(new_diffs_with_best_a)
      current_max_covered_A = best_new_coverage_extension
      if current_max_covered_A >= target_coverage_A:
        # print(f"  Greedy A: Reached target coverage {target_coverage_A}.")
        break
    else:
      # print("  Greedy A: No element found to extend contiguous coverage significantly.")
      break

  # print(f"Greedy A: Final set A = {sorted(list(A))}, covers 1 to {current_max_covered_A}")
  return sorted(list(A))
def greedy_covering_set_B(m_modulus, max_elements_B):
  """Greedily constructs a set B such that {b_i - b_j mod m} covers all non-zero residues mod m."""
  B = {0}  # Start with 0
  covered_residues_B = {0}  # Stores { (b_i - b_j) mod m }

  # print(f"Greedy B: Modulus m={m_modulus}, max elements {max_elements_B}")

  for _ in range(max_elements_B - 1):  # We already have one element (0)
    if len(covered_residues_B) == m_modulus:  # All residues (0 to m-1) covered
      # print("  Greedy B: All residues modulo m are covered.")
      break

    best_next_b = -1
    max_newly_covered_count = -1

    # Try candidate next elements (0 to m-1)
    # To make it somewhat random but systematic, shuffle candidates
    candidates_b = list(range(m_modulus))
    random.shuffle(candidates_b)

    for candidate_b in candidates_b:
      if candidate_b in B:
        continue

      # Calculate new residues if candidate_b is added
      temp_newly_covered_by_candidate = set()
      for existing_b in B:
        temp_newly_covered_by_candidate.add(
            (candidate_b - existing_b + m_modulus) % m_modulus
        )
        temp_newly_covered_by_candidate.add(
            (existing_b - candidate_b + m_modulus) % m_modulus
        )

      # Count how many *new* residues this candidate_b would cover
      # (residues not already in covered_residues_B)
      count_of_actually_new = len(
          temp_newly_covered_by_candidate - covered_residues_B
      )

      if count_of_actually_new > max_newly_covered_count:
        max_newly_covered_count = count_of_actually_new
        best_next_b = candidate_b

      if count_of_actually_new == max_newly_covered_count:
        if np.random.rand() < 0.5:  # Randomly break ties
          best_next_b = candidate_b

    if (
        best_next_b != -1 and max_newly_covered_count > 0
    ):  # Add if it covers at least one new residue
      # print(f"  Greedy B: Adding {best_next_b}. Covers {max_newly_covered_count} new residue(s).")
      B.add(best_next_b)
      # Update all covered residues with the new element
      new_diffs_with_best_b = set()
      for existing_b in B - {best_next_b}:
        new_diffs_with_best_b.add(
            (best_next_b - existing_b + m_modulus) % m_modulus
        )
        new_diffs_with_best_b.add(
            (existing_b - best_next_b + m_modulus) % m_modulus
        )
      new_diffs_with_best_b.add(0)  # Difference with itself
      covered_residues_B.update(new_diffs_with_best_b)
    else:
      # print("  Greedy B: No element found to cover significantly more new residues, or all covered.")
      break

  all_target_residues = set(range(m_modulus))
  uncovered = all_target_residues - covered_residues_B
  if uncovered:
    print(
        '  Greedy B: Warning! Failed to cover all residues. Uncovered:'
        f' {uncovered}'
    )
  else:
    # print(f"  Greedy B: Successfully covered all residues 0 to {m_modulus-1}.")
    pass

  # print(f"Greedy B: Final set B = {sorted(list(B))}, covers {len(covered_residues_B)}/{m_modulus} residues mod {m_modulus}")
  return sorted(list(B))
njit = numba.njit
import numba
import numpy as np
import random
njit = numba.njit
@njit
def mod_pow_numba(base, exp, mod):
  """A Numba-jitted implementation of modular exponentiation for integers."""
  res = 1
  base %= mod
  while exp > 0:
    if exp % 2 == 1:
      res = (res * base) % mod
    exp //= 2
    base = (base * base) % mod
  return res
@njit
def factorize_numba(n):
  """Finds the unique prime factors of an integer n (Numba-compatible)."""
  factors = []
  d = 2
  temp = n
  while d * d <= temp:
    if temp % d == 0:
      is_in_factors = False
      for f in factors:
        if f == d:
          is_in_factors = True
          break
      if not is_in_factors:
        factors.append(d)
      while temp % d == 0:
        temp //= d
    d += 1
  if temp > 1:
    is_in_factors = False
    for f in factors:
      if f == temp:
        is_in_factors = True
        break
    if not is_in_factors:
      factors.append(temp)
  return factors
@njit
def poly_sub_numba(p, poly1, poly2):
  """Subtracts poly2 from poly1 in GF(p) using NumPy arrays."""
  len1 = len(poly1)
  len2 = len(poly2)
  max_len = max(len1, len2)

  result = np.zeros(max_len, dtype=np.int64)
  result[:len1] += poly1
  result[:len2] -= poly2

  result = (result + p) % p  # Ensure positive results before final mod

  # Normalize result to remove leading zeros
  true_deg = -1
  for i in range(max_len - 1, -1, -1):
    if result[i] != 0:
      true_deg = i
      break
  if true_deg == -1:
    return np.array([0], dtype=np.int64)
  return result[: true_deg + 1]
@njit
def poly_rem_numba(p, dividend, divisor):
  """Calculates remainder of polynomial division in GF(p) using NumPy arrays."""
  rem = dividend.copy()
  deg_divisor = -1
  for i in range(len(divisor) - 1, -1, -1):
    if divisor[i] != 0:
      deg_divisor = i
      break
  if deg_divisor == -1:
    return np.array([0], dtype=np.int64)

  inv = mod_pow_numba(divisor[deg_divisor], p - 2, p)

  for i in range(len(rem) - 1, deg_divisor - 1, -1):
    if rem[i] == 0:
      continue
    factor = (rem[i] * inv) % p
    for j in range(deg_divisor + 1):
      rem[i - deg_divisor + j] = (
          rem[i - deg_divisor + j] - divisor[j] * factor
      ) % p

  true_deg = -1
  for i in range(len(rem) - 1, -1, -1):
    if rem[i] != 0:
      true_deg = i
      break
  if true_deg == -1:
    return np.array([0], dtype=np.int64)
  return rem[: true_deg + 1]
@njit
def poly_mul_numba(p, poly1, poly2, mod_poly):
  """Multiplies two polynomials in GF(p) and reduces by mod_poly."""
  if (len(poly1) == 1 and poly1[0] == 0) or (len(poly2) == 1 and poly2[0] == 0):
    return np.array([0], dtype=np.int64)

  unreduced = np.zeros(len(poly1) + len(poly2) - 1, dtype=np.int64)
  for i1 in range(len(poly1)):
    for i2 in range(len(poly2)):
      unreduced[i1 + i2] = (unreduced[i1 + i2] + poly1[i1] * poly2[i2]) % p

  return poly_rem_numba(p, unreduced, mod_poly)
@njit
def poly_power_numba(p, base, exp, mod_poly):
  """Calculates base^exp for polynomials using exponentiation by squaring."""
  result = np.array([1], dtype=np.int64)
  current_base = base.copy()
  while exp > 0:
    if exp % 2 == 1:
      result = poly_mul_numba(p, result, current_base, mod_poly)
    current_base = poly_mul_numba(p, current_base, current_base, mod_poly)
    exp //= 2
  return result
@njit
def poly_gcd_numba(p, poly1, poly2):
  """Calculates the GCD of two polynomials over GF(p)."""
  a, b = poly1.copy(), poly2.copy()
  while not (len(b) == 1 and b[0] == 0):
    a, b = b, poly_rem_numba(p, a, b)

  if len(a) == 1 and a[0] == 0:
    return a

  lead_coeff = a[-1]
  inv = mod_pow_numba(lead_coeff, p - 2, p)
  return (a * inv) % p
@njit
def is_primitive_numba(p, f):
  """Tests if a polynomial f is primitive over GF(p)."""
  deg = len(f) - 1
  if deg <= 0:
    return False

  x_poly = np.array([0, 1], dtype=np.int64)
  if not np.array_equal(poly_power_numba(p, x_poly, pow(p, deg), f), x_poly):
    return False

  deg_factors = factorize_numba(deg)
  for q in deg_factors:
    k = deg // q
    exp = pow(p, k)
    power_poly = poly_power_numba(p, x_poly, exp, f)
    # BUG FIX: Use the new robust polynomial subtraction function
    h = poly_sub_numba(p, power_poly, x_poly)
    if not np.array_equal(
        poly_gcd_numba(p, f, h), np.array([1], dtype=np.int64)
    ):
      return False

  order = pow(p, deg) - 1
  prime_factors_of_order = factorize_numba(order)

  for q_factor in prime_factors_of_order:
    exponent = order // q_factor
    if np.array_equal(
        poly_power_numba(p, x_poly, exponent, f), np.array([1], dtype=np.int64)
    ):
      return False

  return True
def find_primitive_polynomials_fast(p, degree, max_tries=1000000):
  """A generator that finds primitive polynomials via random search."""
  if degree == 0:
    return

  # print(f"[DEBUG] Starting random search for primitive polynomial (max {max_tries} tries)...")
  for i in range(max_tries):
    coeffs = np.random.randint(0, p, size=degree, dtype=np.int64)
    poly = np.concatenate((coeffs, np.array([1], dtype=np.int64)))

    if is_primitive_numba(p, poly):
      # print(f"\n[DEBUG] Success! Found a primitive polynomial after {i+1} tries.")
      yield poly
      return
def generate_singer_sets(p, n):
  """Generates Singer difference sets with a fast, dynamic search."""
  # Cast to standard Python int for parameter validation and display.
  # The Numba functions will handle NumPy types internally.
  p = int(p)
  n = int(n)

  # print("------------------------------------------------------")
  # print(f"Starting generation for p={p}, n={n} (Fast Dynamic Search)")
  # print("------------------------------------------------------\n")

  m = p**n
  q = m**2 + m + 1

  # print(f"[DEBUG] Parameters calculated:")
  # print(f"  m = p^n = {m}")
  # print(f"  q = m^2 + m + 1 = {q}")
  # print(f"  The difference set will have m + 1 = {m+1} elements.\n")

  degree = 3 * n

  poly_generator = find_primitive_polynomials_fast(p, degree)
  modulus_poly_np = next(poly_generator, None)

  if modulus_poly_np is None:
    print(
        f'[DEBUG] ERROR: Could not find a suitable primitive polynomial after'
        f' max tries.'
    )
    return []

  # Convert back to Python lists for the original logic, which is not performance-critical
  modulus_poly = [int(c) for c in modulus_poly_np]
  # print(f"[DEBUG] Found and using modulus polynomial: {modulus_poly}\n")

  # This part of the logic is not the bottleneck, so we can convert back to lists
  # and reuse the previously verified pure Python functions.
  # (Re-defining them here for completeness)

  def poly_add(p, poly1, poly2):
    len1, len2 = len(poly1), len(poly2)
    result = [0] * max(len1, len2)
    for i in range(len(result)):
      c1 = poly1[i] if i < len1 else 0
      c2 = poly2[i] if i < len2 else 0
      result[i] = (c1 + c2) % p
    while len(result) > 1 and result[-1] == 0:
      result.pop()
    return result

  def poly_rem(p, dividend, divisor):
    rem = list(dividend)
    deg_divisor = len(divisor) - 1
    if deg_divisor < 0:
      return [0]
    inv = pow(divisor[-1], p - 2, p)
    while len(rem) - 1 >= deg_divisor:
      lead_coeff = rem.pop()
      if lead_coeff == 0:
        continue
      factor = (lead_coeff * inv) % p
      for i in range(deg_divisor):
        rem[len(rem) - deg_divisor + i] = (
            rem[len(rem) - deg_divisor + i] - divisor[i] * factor
        ) % p
    while len(rem) > 1 and rem[-1] == 0:
      rem.pop()
    if not rem:
      return [0]
    return rem

  def poly_mul(p, poly1, poly2, mod_poly):
    if poly1 == [0] or poly2 == [0]:
      return [0]
    unreduced = [0] * (len(poly1) + len(poly2) - 1)
    for i1, c1 in enumerate(poly1):
      for i2, c2 in enumerate(poly2):
        unreduced[i1 + i2] = (unreduced[i1 + i2] + c1 * c2) % p
    return poly_rem(p, unreduced, mod_poly)

  def poly_power(p, base, exp, mod_poly):
    result = [1]
    current_base = list(base)
    while exp > 0:
      if exp % 2 == 1:
        result = poly_mul(p, result, current_base, mod_poly)
      current_base = poly_mul(p, current_base, current_base, mod_poly)
      exp //= 2
    return result

  lambda_poly = [0, 1]
  subfield_gen_poly = poly_power(p, lambda_poly, q, modulus_poly)

  subfield_elements = [[0]]
  current_sf_power = [1]
  for _ in range(p**n - 1):
    subfield_elements.append(current_sf_power)
    current_sf_power = poly_mul(
        p, current_sf_power, subfield_gen_poly, modulus_poly
    )

  line_elements = {}
  for c1 in subfield_elements:
    term1 = poly_mul(p, c1, lambda_poly, modulus_poly)
    for c0 in subfield_elements:
      if c1 == [0] and c0 == [0]:
        continue
      line_element = poly_add(p, term1, c0)
      line_elements[tuple(line_element)] = True

  base_difference_set = []
  current_power = [1]
  for k in range(q):
    if tuple(current_power) in line_elements:
      base_difference_set.append(k)
    current_power = poly_mul(p, current_power, lambda_poly, modulus_poly)

  # print(f"\n[DEBUG] Found the base difference set: {base_difference_set}")
  if len(base_difference_set) != m + 1:
    print(
        f'[DEBUG] Error: Generated set size {len(base_difference_set)} !='
        f' {m+1}. Aborting.'
    )
    return []

  # print("\n[DEBUG] Generating all distinct difference sets based on multipliers.")
  coprime_t = [t for t in range(1, q) if math.gcd(t, q) == 1]
  distinct_sets = []
  used_multipliers = set()
  for t in coprime_t[:100]:
    if t in used_multipliers:
      continue
    new_set = sorted([(t * d) % q for d in base_difference_set])
    distinct_sets.append(new_set)
    for i in range(3 * n):
      used_multipliers.add((t * (p**i)) % q)

  # print("\n------------------------------------------------------")
  # print("Generation Complete.")
  # print("------------------------------------------------------")
  return distinct_sets
def combine_A_B(A_set, B_set, m_modulus_for_B):
  """Combines A and B using L = {a*m + b} and finds empirical_n.

  m_modulus_for_B is the 'm' used when constructing B.
  """
  # print(f"\nCombining A={A_set} and B={B_set} with m(N)={m_modulus_for_B}")
  L_set = set()
  for a_val in A_set:
    for b_val in B_set:
      L_set.add(a_val * m_modulus_for_B + b_val)

  if not L_set:
    return []
  sorted_L = sorted(list(L_set))
  return sorted_L
def search_for_best_basis() -> List[int]:
  variable_name = f'best_B_prev'
  current_B_list: List[int]
  if variable_name in globals():
    current_B_list = globals()[variable_name]
  else:
    current_B_list = [0]

  # Ensure 0 is in the set for the greedy completion strategy.
  if 0 not in current_B_list:
    current_B_list.append(0)
  current_B_list = sorted(list(set(current_B_list)))

  best_B_list = list(current_B_list)  # Work with copies
  best_score = get_score(best_B_list)

  start_time = time.time()
  eval_count = 0

  run_duration = 10
  while time.time() - start_time < run_duration:
    TARGET_A_COVERAGE = 10 + 3
    MAX_ELEMENTS_A = TARGET_A_COVERAGE // 2 + 3
    MAX_VAL_A = TARGET_A_COVERAGE * 3 + np.random.randint(10)

    p_b = np.random.choice([2, 3, 5, 7, 11, 13])  # must be primes
    n_b = np.random.randint(3) + 1
    M_MODULUS_B = (p_b**n_b) ** 2 + p_b**n_b + 1  # don't change this line!

    A = greedy_difference_basis(TARGET_A_COVERAGE, MAX_ELEMENTS_A, MAX_VAL_A)
    A = [0, 1, 4, 6]
    singer_sets = generate_singer_sets(p_b, n_b)
    # print(singer_sets)
    B = random.choice(singer_sets)
    # print(B)

    combined_set = combine_A_B(A, B, M_MODULUS_B)
    current_score = get_score(combined_set)
    eval_count += 1

    # print(f'Current score: {current_score:.4f}, params: {TARGET_A_COVERAGE}, {MAX_ELEMENTS_A}, {MAX_VAL_A}, {M_MODULUS_B}, {MAX_ELEMENTS_B}')

    if current_score > best_score:
      best_score = current_score
      best_B_list = combined_set.copy()
      print(
          f'New best score: {best_score:.4f}, B_size(cand)={len(best_B_list)},'
          f' B_cand={best_B_list[:10]}...'
      )
    # print(f"Best score so far: {best_score}")
  # print(f'Final k={k_target}, Best score: {best_score:.4f}, B_size(cand)={len(best_B_list)}, Evals: {eval_count}')
  return best_B_list
