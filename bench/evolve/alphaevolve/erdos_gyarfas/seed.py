import collections, copy, dataclasses, enum, functools, itertools, logging, math, random, re, sys, time, warnings
from typing import Any, Callable, Dict, List, Mapping, Sequence, Set, Tuple, Union
import numpy as np
import scipy
import scipy.linalg as la
from scipy import integrate, optimize


# --- notebook cell 2 ---
import itertools
import logging
import time
from scipy import integrate
import numpy as np
from scipy import optimize
import warnings
import random
import re
from typing import Any, Callable, Mapping, List, Tuple, Set, Dict, Union
import scipy.linalg as la
import collections
import copy
import math
import numba
import ast
def search_for_best_graph(num_vertices: int) -> List[Tuple[int, int]]:
  """Searches for a graph with min_degree >= 3 and no 2^k cycles (k>=2)."""

  variable_name = f'best_graph_{num_vertices}'
  current_edges = []  # Initialize empty edge list

  # --- Load Previous Best Construction ---
  if variable_name in globals():
    loaded_data = globals()[variable_name]
    try:
      parsed_edges = [
          (int(u), int(v))
          for u, v in loaded_data
          if isinstance(u, (int, np.integer))
          and isinstance(v, (int, np.integer))
      ]
      # Filter edges: ensure unique, canonical, within bounds [0, N-1],
      # no self-loops
      valid_edges_set = set()
      filtered_edges = []
      max_v_idx = num_vertices - 1
      for u, v in parsed_edges:
        if 0 <= u <= max_v_idx and 0 <= v <= max_v_idx and u != v:
          canon_edge = tuple(sorted((u, v)))
          if canon_edge not in valid_edges_set:
            valid_edges_set.add(canon_edge)
            filtered_edges.append(canon_edge)  # Store canonical form

      current_edges = filtered_edges
      if parsed_edges and not current_edges:
        print(
            f'Warning: Previous construction for N={num_vertices} contained no'
            ' valid edges. Initializing randomly.'
        )

    except (ValueError, TypeError, SyntaxError) as e:
      print(
          f'Warning: Could not load or parse data for {variable_name}: {e}.'
          ' Initializing randomly.'
      )
      current_edges = []  # Reset on error

  # --- Fallback / Initial Random Initialization ---
  if not current_edges:
    # Start with a sparse random graph, e.g., targeting avg degree slightly
    # above 3
    target_edges = int(num_vertices * 1.6)  # Aim for avg degree ~3.2
    edge_count = 0
    max_possible_edges = num_vertices * (num_vertices - 1) // 2
    added_edges = set()
    attempts = 0
    max_attempts = target_edges * 10  # Prevent infinite loop if N is small

    while (
        edge_count < target_edges
        and edge_count < max_possible_edges
        and attempts < max_attempts
    ):
      attempts += 1
      u, v = random.sample(range(num_vertices), 2)  # Pick 2 distinct vertices
      edge = tuple(sorted((u, v)))
      if edge not in added_edges:
        added_edges.add(edge)
        current_edges.append(edge)
        edge_count += 1
    print(
        f'Initialized graph randomly for N = {num_vertices} with'
        f' {len(current_edges)} edges.'
    )

  # --- Calculate Initial Score ---
  best_edges = current_edges.copy()
  best_score = calculate_score(num_vertices, best_edges)
  print(
      f'Initial score for N={num_vertices}: {best_score:.4f}, Edges:'
      f' {len(best_edges)}'
  )

  # --- Random Search Loop ---
  start_time = time.time()
  eval_count = 0
  max_search_time = 10  # Randomize search time
  print(f'Starting search for {max_search_time:.0f} seconds.')
  improvements = 0

  while time.time() - start_time < max_search_time:
    mutated_edges = current_edges.copy()
    mutation_type = random.random()
    made_change = False

    potential_edges = set()
    for u in range(num_vertices):
      for v in range(u + 1, num_vertices):
        potential_edges.add((u, v))
    existing_edges_set = set(tuple(sorted(e)) for e in mutated_edges)
    edges_to_add = list(potential_edges - existing_edges_set)

    # Mutation: Add Edge
    if mutation_type < 0.5 and edges_to_add:
      edge_to_add = random.choice(edges_to_add)
      mutated_edges.append(edge_to_add)
      made_change = True
    # Mutation: Remove Edge
    elif mutation_type >= 0.5 and mutated_edges:
      edge_to_remove_idx = random.randrange(len(mutated_edges))
      mutated_edges.pop(edge_to_remove_idx)
      made_change = True

    if made_change:
      # Ensure edges are canonical and unique after mutation (though mutation
      # logic tries to maintain this)
      valid_edges_set = set()
      canonical_mutated_edges = []
      for u, v in mutated_edges:
        canon_edge = tuple(sorted((u, v)))
        if canon_edge not in valid_edges_set:
          valid_edges_set.add(canon_edge)
          canonical_mutated_edges.append(canon_edge)

      current_edges = canonical_mutated_edges  # Update current state

      # Evaluate the mutated graph
      score = calculate_score(num_vertices, current_edges)
      eval_count += 1

      # Update best if improved
      if score > best_score:
        improvements += 1
        best_score = score
        best_edges = current_edges.copy()
        print(
            f'Eval {eval_count}, N={num_vertices}, New best score:'
            f' {best_score:.4f}, Edges: {len(best_edges)}'
        )

      # Simple random walk: Keep the mutated graph for the next iteration
      # Could add simulated annealing or hill climbing logic here

  # --- Search Completion ---
  print(
      f'Search finished for N={num_vertices}. Final score: {best_score:.4f},'
      f' Edges: {len(best_edges)}'
  )
  print(f'Total evaluations: {eval_count}, Improvements found: {improvements}')
  # Return the best edge list found
  return best_edges
