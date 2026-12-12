import collections, copy, dataclasses, enum, functools, itertools, logging, math, random, re, sys, time, warnings
from typing import Any, Callable, Dict, List, Mapping, Sequence, Set, Tuple, Union
import numpy as np
import scipy
import scipy.linalg as la
from scipy import integrate, optimize


# --- notebook cell 4 ---
import itertools
import logging
import time
from scipy import integrate
import numpy as np
from scipy import optimize
import warnings
import re
from typing import Any, Callable, Mapping, List, Tuple
import scipy.linalg as la
import numpy.polynomial.polynomial as poly
import collections
import copy
from shapely import geometry
from shapely import ops
Point = geometry.Point
transform = ops.transform
Polygon = geometry.Polygon
minimize = optimize.minimize
class Corridor:

  def __init__(self):
    """Initializes the corridor.

    Args:
        turns: A list of tuples, where each tuple represents a turn:
          (distance_before_turn, turn_angle_degrees) The first segment starts at
          (0, 0) and extends along the x-axis.
    """
    self.width = 1

  def get_corridor_shape(self, angle_degrees, inner_corner_path):
    """Calculates the polygon representing the corridor at a given angle and inner corner position.

    Args:
        angle_degrees: The current rotation angle of the corridor.
        inner_corner_path: A point (x, y) representing the inner corner.

    Returns:
        A shapely Polygon object representing the corridor.
    """
    angle_radians = np.deg2rad(angle_degrees)
    x_inner, y_inner = inner_corner_path

    big_const = 3

    points = [
        (0, 0),
        (0, -big_const * self.width),
        (self.width, -big_const * self.width),
        (self.width, self.width),
        (-big_const * self.width, self.width),
        (-big_const * self.width, 0),
    ]
    corridor_polygon = Polygon(points)

    # Rotate the corridor
    rotated_polygon = transform(
        lambda x, y: (
            x * np.cos(angle_radians) - y * np.sin(angle_radians),
            x * np.sin(angle_radians) + y * np.cos(angle_radians),
        ),
        corridor_polygon,
    )

    # Translate the corridor so its inner corner is at inner_corner_path
    translated_polygon = transform(
        lambda x, y: (x + x_inner, y + y_inner), rotated_polygon
    )

    return translated_polygon
def search_for_best_path(corridor_system: Corridor) -> np.ndarray:

  best_path = [
      [-0.1, 0.1, 15],
      [-0.2, 0.2, 20],
      [-0.3, 0.3, 34],
      [-0.3, 0.3, 40],
      [-0.4, 0.3, 50],
      [-0.5, 0.2, 55],
      [-0.6, 0.2, 75],
      [-0.7, 0.3, 86],
  ]

  curr_path = copy.deepcopy(best_path)

  best_score, _ = calculate_intersection_area(corridor_system, best_path)

  start_time = time.time()
  eval_count = 0

  while time.time() - start_time < 10:  # Search for 1000 seconds
    # Greedy search: adjust a random point on the path and keep the change
    # if it improves the score

    # Randomly select a point on the path to adjust
    random_index = np.random.randint(0, len(curr_path))
    curr_path[random_index][0] += np.random.uniform(-0.05, 0.05)
    curr_path[random_index][1] += np.random.uniform(-0.05, 0.05)
    score, _ = calculate_intersection_area(corridor_system, curr_path)
    eval_count += 1
    if score > best_score:
      best_score = score
      best_path = copy.deepcopy(curr_path)
      print(f'Improved Intersection Area: {score:.4f}, best path: {best_path}')

    if np.random.rand() < 0.05:
      curr_path = copy.deepcopy(best_path)
  print(f'Final Intersection Area: {best_score:.4f}')
  print(f'Evaluations: {eval_count}')
  score, _ = calculate_intersection_area(corridor_system, best_path)
  print(f'Final Intersection Area: {score:.4f}, best path: {best_path}')
  return best_path
