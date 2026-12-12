# Erdos squares in a square, n = 10

Objective: **maximize** the score printed by the evaluator (`--direction max`).

## What your program must provide

`search_for_best_squares(n)` returning n tuples (x, y, angle / 2 pi, side).

It is run by `evaluator.py` in a child process with a 120 s time limit, so keep any internal search budget well below that. These scoring functions and `np` are already in its globals.

## Prompt from the AlphaEvolve notebook (verbatim; its time budgets and helper names are the original experiment's)

**Prompt used**

Act as an expert in optimization and computational geometry. Your task is to solve the following packing problem inspired by an Erdos question:

Problem: Given an integer k >= 0, determine the maximum possible sum of side-lengths of n = k^2 + 1 squares that can be packed inside the unit square [0,1] x [0,1] without any pair of squares sharing an interior point. Let this maximum sum be f(n). The conjecture is whether f(k^2+1) = k.

Your Goal: Write a search function in Python that, given n (where n = k^2 + 1 for some k), finds a configuration of n squares within the unit square that maximizes the sum of their side lengths, subject to the constraints that the squares are fully contained within the unit square and no two squares overlap (share interior points).

Input to Search Function: An integer n, the number of squares to pack.

Output of Search Function: A list of n tuples. Each tuple represents a square and should contain four floating-point numbers: (center_x, center_y, angle_normalized, side_length).
  - center_x, center_y: Coordinates of the square's center (must be between 0 and 1).
  - angle_normalized: Rotation angle of the square, normalized to be in the range [0, 1], where 0 corresponds to 0 degrees/radians and 1 corresponds to 360 degrees / 2*pi radians.
  - side_length: The side length of the square (must be non-negative).

Evaluation: Your generated search function will call the calculate_packing_score(squares_params, n) function to evaluate configurations. You have access to this function; you do not need to implement it. Its definition is implicitly provided:

def calculate_packing_score(squares_params, n):
  """
  Calculates the score for a given configuration of squares.

Args:
    squares_params: A list of n tuples, where each tuple is
                    (center_x, center_y, angle_normalized, side_length).
    n: The expected number of squares.

Returns:
    - The sum of the side_lengths if the configuration is valid (all squares
      inside the unit square and no two squares overlap).
    - -1,000,000.0 if the configuration is invalid (wrong number of squares,
      invalid parameters like NaN, square outside the unit square, or
      squares overlapping).

Note: This function internally uses Numba-optimized helpers for efficiency,
        including Separating Axis Theorem for overlap detection. It handles
        parameter clamping (e.g., coordinates to [0,1], side length >= 0)
        and validation.
  """

Your Task: Implement the search_for_best_squares(n) function.

It should load a previous best configuration if available (using a global variable).

If no previous configuration is found, it should initialize the squares randomly.

It should then run an optimization or search algorithm for approximately 1000 seconds to find a configuration that maximizes the score returned by calculate_packing_score.

Finally, it must return the best configuration found during the search as a list of tuples in the specified format (x, y, angle_norm, s).

Constraints on Search Function:

The function must be named search_for_best_squares.

It must accept one argument, n.

It must return a list of n tuples, each containing 4 floats between 0 and 1.

The search should run for at most 1000 seconds. Exceeding the time limit significantly might result in termination.

---
Source: B. Georgiev, J. Gómez-Serrano, T. Tao, A. Z. Wagner, *Mathematical exploration and discovery at scale*, arXiv:2511.02864; https://github.com/google-deepmind/alphaevolve_repository_of_problems, commit 8f447457957deac61e28bf1676746f0753b3b2f8, `experiments/erdos_squares_in_a_square` (Apache-2.0).
