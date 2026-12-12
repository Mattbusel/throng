import collections, copy, dataclasses, enum, functools, itertools, logging, math, random, re, sys, time, warnings
from typing import Any, Callable, Dict, List, Mapping, Sequence, Set, Tuple, Union
import numpy as np
import scipy
import scipy.linalg as la
from scipy import integrate, optimize
minimize = optimize.minimize


# --- notebook cell 11 ---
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
        (self.width, 0),
        ((big_const + 1) * self.width, 0.0),
        ((big_const + 1) * self.width, self.width),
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
best_path_iqhd = [
    [0.0, 0.0, 0.0],
    [-1.0, 0.0, 90.0],
    [1.0, 1.0, 180.0],
    [1.0, 1.0, 180.0],
    [1.0, 1.0, 180.0],
    [-3.0, 1.0, 180.0],
]
best_score_found_ighd = 0.4
def search_for_best_path(corridor_system: Corridor) -> np.ndarray:
  """Searches for the best path that maximizes the intersection area.

  Args:
      corridor_system: A Corridor object defining the corridor geometry.

  Returns:
      A NumPy array representing the best path found.
  """

  # Initialize with the previous best construction
  # Don't forget to change this line to the new name of this variable every time!
  best_path = best_path_iqhd.copy()

  curr_path = copy.deepcopy(best_path)

  best_score, _ = calculate_intersection_area(corridor_system, best_path)
  print(f'Initial Intersection Area: {best_score:.4f}')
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
def calculate_intersection_area(corridor, curr_path):
  """Calculates the area of the intersection of the corridor at different rotations/translations.

  Args:
      corridor: A Corridor object defining the corridor geometry.
      curr_path: A list of (x, y) tuples representing the inner corner path.
      total_turn_angle: The total angle in degrees for the corridor's rotation.

  Returns:
      The area of the intersection polygon.
  """
  if len(curr_path) < 6:
    return -1000, None
  # print(f'curr path: {curr_path[:10]}')

  curr_path = smooth_path(curr_path)
  intersection = None
  num_steps = len(curr_path)
  # print(f'num_steps: {num_steps}')
  # print(f'curr path: {curr_path[:10]}')

  for i in range(num_steps):
    alpha_degrees = curr_path[i][2]
    path_point = curr_path[i][0:2]
    current_corridor = corridor.get_corridor_shape(
        alpha_degrees, path_point
    ).buffer(-0.003)
    # To get a rigorous lower bound, this buffer has to be larger than an
    # appropriate function of the smoothing procedure's tolerances

    if intersection is None:
      intersection = current_corridor
    else:
      intersection = intersection.intersection(current_corridor)

    if intersection.is_empty:
      return -(num_steps - i) / num_steps, intersection

    # if i > len(curr_path) // 2 and curr_path[i][0] > -1.5:
    #  return -(num_steps - i) / num_steps, intersection

    # print(curr_path[:i+1])
    # print(i)
    # plot_intersection(intersection, corridor, curr_path[:i+1])

  # Second loop: Verify if the final intersection fits through the corridor
  if intersection is not None and not intersection.is_empty:
    for i in range(num_steps):
      alpha_degrees = curr_path[i][2]
      path_point = curr_path[i][0:2]
      current_corridor_shape = corridor.get_corridor_shape(
          alpha_degrees, path_point
      )
      if not intersection.within(current_corridor_shape):
        print(
            'WARNING: Final intersection polygon does NOT fit through the'
            ' corridor at all transformations.'
        )
        return (
            -(num_steps + 1),
            intersection,
        )  # Return a special negative value to indicate failure

    print(
        'SUCCESS: Final intersection polygon fits through the corridor at all'
        ' transformations.'
    )

  print(f'intersection area: {intersection.area}')
  return intersection.area, intersection
def smooth_path(path, x_tol=0.1, y_tol=0.1, z_tol=1):
  """Smoothens a 3D path by inserting points between segments that exceed

  specified tolerances in any of the x, y, or z coordinates.

  Args:
      path (list of lists or numpy array): A list of 3D points representing the
        path. Each inner list/array should have the format [x, y, z].
      x_tol (float): The maximum allowed difference in the x-coordinate between
        adjacent points.
      y_tol (float): The maximum allowed difference in the y-coordinate between
        adjacent points.
      z_tol (float): The maximum allowed difference in the z-coordinate between
        adjacent points.

  Returns:
      list of lists: A new list of 3D points representing the smoothed path.
  """
  if isinstance(path, list):
    path_np = np.array(path)
  else:  # Assume it's a NumPy array
    path_np = path.copy()
  path = path_np.tolist()  # Convert the NumPy array to a Python list
  path.insert(0, [0, 0, 0])
  path.append([-3.0, 1.0, 180.0])
  # print(f'path (first 10): {path[:10]}')
  # print(f'path: {path[:10]}')

  smoothed_path = [list(path[0])]  # Start with the first point

  for i in range(len(path) - 1):
    p1 = np.array(path[i])
    p2 = np.array(path[i + 1])

    dx = abs(p2[0] - p1[0])
    dy = abs(p2[1] - p1[1])
    dz = abs(p2[2] - p1[2])

    needs_interpolation = dx > x_tol or dy > y_tol or dz > z_tol

    if needs_interpolation:
      # Determine how many intermediate points are needed
      num_x = max(1, int(dx / x_tol) + (1 if dx % x_tol != 0 else 0) - 1)
      num_y = max(1, int(dy / y_tol) + (1 if dy % y_tol != 0 else 0) - 1)
      num_z = max(1, int(dz / z_tol) + (1 if dz % z_tol != 0 else 0) - 1)

      num_interp = max(
          num_x, num_y, num_z
      )  # Take the maximum to satisfy all tolerances

      for j in range(1, num_interp + 1):
        fraction = j / (num_interp + 1)
        interpolated_point = p1 + fraction * (p2 - p1)
        smoothed_path.append(interpolated_point.tolist())

    smoothed_path.append(list(p2))  # Add the next original point

  return np.array(smoothed_path)
