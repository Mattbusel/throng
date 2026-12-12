import collections, copy, dataclasses, enum, functools, itertools, logging, math, random, re, sys, time, warnings
from typing import Any, Callable, Dict, List, Mapping, Sequence, Set, Tuple, Union
import numpy as np
import numba
from numba import njit


# --- notebook cell 3 ---
def search_for_best_tiling(
    n: int,
    max_runtime: int = 10,
) -> List[Tuple[int, int, int, int]]:
    """Tries several promising constructive heuristics and returns the best tiling found.

    This approach abandons local search in favor of testing a curated set of
    global constructions, which is more effective for this problem. The candidates are:
    1. Explicitly added strong general patterns (odd/even n specific permutations).
    2. The p(i) = k*i mod n family of permutations for small k coprime to n,
       including diagonal (k=1) and shifted versions.
    3. Divisor-based interleaved permutations, which generalize special cases for even n.
    4. Anti-diagonal permutation p(i) = n-1-i.
    5. Permutations based on k near sqrt(n).

    For each candidate permutation of uncovered squares, a greedy tiling algorithm
    is used to cover the rest of the grid. The best result across all candidates
    is returned. This is a deterministic process that efficiently explores
    structurally different and promising solutions.
    """
    if n == 1:
        return []

    @njit
    def _find_and_mark_tiles(
        n: int, uncovered_cols: List[int]
    ) -> List[Tuple[int, int, int, int]]:
        """
        Greedily tiles the grid, avoiding the squares specified by `uncovered_cols`.
        """
        covered_grid = np.zeros((n, n), dtype=np.bool_)
        for r in range(n):
            c = uncovered_cols[r]
            covered_grid[r, c] = True

        tiles = []
        for r in range(n):
            for c in range(n):
                if not covered_grid[r, c]:
                    max_w = 0
                    while c + max_w < n and not covered_grid[r, c + max_w]:
                        max_w += 1

                    max_h = 1
                    while r + max_h < n:
                        is_row_clear = True
                        for w_offset in range(max_w):
                            if covered_grid[r + max_h, c + w_offset]:
                                is_row_clear = False
                                break
                        if not is_row_clear:
                            break
                        max_h += 1

                    tile = (r, c, max_h, max_w)
                    tiles.append(tile)

                    for row_offset in range(max_h):
                        for col_offset in range(max_w):
                            covered_grid[r + row_offset, c + col_offset] = True
        return tiles

    candidate_perms = []

    # Candidate 1: p(i) = k*i mod n. We test small k coprime to n.
    # We limit the number of k's to test to keep the search fast.
    # Candidate 1: p(i) = k*i mod n and p(i) = (k*i + n//2) mod n.
    # We test more k values and also include shifted versions.
    num_k_to_test = min(n, 20) # Test up to 20 coprime k values, or n-1 if n is small
    tested_k_count = 0
    for k in range(1, n):
        if tested_k_count >= num_k_to_test:
            break
        if math.gcd(k, n) == 1:
            # Original k*i mod n permutation
            perm_k_original = [(k * i) % n for i in range(n)]
            if perm_k_original not in candidate_perms:
                candidate_perms.append(perm_k_original)

            # Shifted k*i mod n permutation
            shift_offset = n // 2
            if shift_offset > 0: # Only add shifted if offset is meaningful
                perm_k_shifted = [(k * i + shift_offset) % n for i in range(n)]
                if perm_k_shifted not in candidate_perms:
                    candidate_perms.append(perm_k_shifted)
            tested_k_count += 1

    # Candidate 2: Divisor-based interleaved permutations.
    # This generalizes the strong permutation for even n to any n with divisors.
    divisors = set()
    for i in range(2, int(math.sqrt(n)) + 1):
        if n % i == 0:
            divisors.add(i)
            if i * i != n:
                divisors.add(n // i)

    for m in sorted(list(divisors)):
        if m >= n: continue
        k = n // m
        # Construction p(m*i+j) = i + pi(j)*k. Test two permutations for pi.
        # pi = identity
        perm_id = [0] * n
        for i in range(k):
            for j in range(m):
                perm_id[m * i + j] = i + j * k
        if perm_id not in candidate_perms:
            candidate_perms.append(perm_id)

        # pi = reverse (this generalizes the old special case for even n)
        perm_rev = [0] * n
        for i in range(k):
            for j in range(m):
                perm_rev[m * i + j] = i + (m - 1 - j) * k
        if perm_rev not in candidate_perms:
            candidate_perms.append(perm_rev)

    # Candidate 3: Anti-diagonal permutation.
    candidate_perms.append([n - 1 - i for i in range(n)])

    # Candidate 4: Permutations based on k ~ sqrt(n)
    # This tries to find a 'spread' that scales non-linearly with n.
    k_approx_sqrt = round(math.sqrt(n))
    for k_val in [k_approx_sqrt - 1, k_approx_sqrt, k_approx_sqrt + 1]:
        if k_val > 0 and math.gcd(k_val, n) == 1:
            perm = [(k_val * i) % n for i in range(n)]
            if perm not in candidate_perms:
                candidate_perms.append(perm)

    # Removed candidate for "4n/3" construction as the implemented permutation
    # was found to be suboptimal for n=3 (6 tiles vs. 4 for diagonal) and n=6 (12 tiles).
    # The diagonal (k=1) permutation already covers the optimal n=3 case.

    best_tiles = []
    # Initialize with a very bad score.
    best_score = -float('inf')

    for perm in candidate_perms:
        tiles = _find_and_mark_tiles(n, perm)
        score = calculate_score(tiles, n)
        if score > best_score:
            best_score = score
            best_tiles = tiles

    return best_tiles
