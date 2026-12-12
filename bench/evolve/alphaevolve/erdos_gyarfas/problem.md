# Erdos-Gyarfas conjecture, 24 vertices

Objective: **maximize** the score printed by the evaluator (`--direction max`).

## What your program must provide

`search_for_best_graph(num_vertices)` returning a list of edges.

It is run by `evaluator.py` in a child process with a 60 s time limit, so keep any internal search budget well below that. These scoring functions and `np` are already in its globals.

## Prompt from the AlphaEvolve notebook (verbatim; its time budgets and helper names are the original experiment's)

**Prompt used**

Problem: Erdős-Gyárfás Conjecture Counterexample Search

Act as an expert in graph theory and computational search algorithms. Your task is to find a potential counterexample to a variant of the Erdős-Gyárfás conjecture. The conjecture states:

Does every finite graph with minimum degree at least 3 contain a cycle whose length is a power of 2 (i.e., length $2^k$ for some integer $k \ge 1$)?

We are interested in a slightly stricter version focusing on $k \ge 2$:
Does every finite graph with minimum degree at least 3 contain a cycle of length $2^k$ for some $k \ge 2$ (i.e., length 4, 8, 16, ...)?

Your goal is to find a graph that:
1. Has a minimum degree ($\delta$) of at least 3.
2. Does NOT contain any cycle of length $2^k$ for $k=2, 3, 4, \dots$ (i.e., no cycles of length 4, 8, 16, ...).

You need to implement a search function search_for_best_graph(num_vertices) that takes the number of vertices num_vertices (N) as input and returns the best graph it finds (represented as a list of edge tuples, e.g., [(0, 1), (1, 2)]) within a time limit of 1000 seconds.

The quality of a graph is determined by the calculate_score(num_vertices, edges) function (provided below, you can call it but don't need to implement it). The scoring logic is:
- Graphs are heavily penalized if their minimum degree is less than 3. The penalty increases based on how many vertices are below degree 3 and by how much.
- Graphs are slightly penalized if they contain cycles of length $2^k$ where $k \ge 2$.
- Graphs that satisfy both conditions (minimum degree $\ge 3$ AND no $2^k$-cycles for $k \ge 2$) receive a non-negative score. This score is slightly increased based on the number of edges (relative to the maximum possible) to encourage finding non-trivial graphs.
- A score greater than 0 indicates a potential counterexample found by the search.

The calculate_score function uses helper functions build_adjacency_list, get_degrees, and has_power_of_2_cycle. These are already implemented elsewhere in the code.

import collections
import math
# Assume helper functions build_adjacency_list, get_degrees,
# and has_power_of_2_cycle (using DFS) are defined as in the provided code.

def calculate_score(num_vertices: int, edges: List[Tuple[int, int]]) -> float:
    """
    Calculates the score for a graph based on min degree and cycle constraints.
    (Implementation as provided in the full code)
    """
    # ... builds adjacency list, checks degrees ...
    adj = build_adjacency_list(num_vertices, edges)
    degrees = get_degrees(num_vertices, adj)
    min_degree_required = 3
    degree_penalty = 0
    actual_min_degree = min(degrees) if degrees else 0
    for d in degrees:
        if d < min_degree_required:
             degree_penalty += (min_degree_required - d)

    total_penalty = -1000.0 * degree_penalty

    if actual_min_degree < min_degree_required:
        return total_penalty

    # ... checks for 2^k cycles using has_power_of_2_cycle ...
    has_forbidden_cycle = has_power_of_2_cycle(num_vertices, adj, min_k=2)

    if has_forbidden_cycle:
        return -10000.0 # Heavy penalty
    else:
        # Potential counterexample found! Give positive score based on edge density.
        max_possible_edges = num_vertices * (num_vertices - 1) / 2
        edge_bonus = 0
        if max_possible_edges > 0:
             num_valid_edges = sum(len(neighbors) for neighbors in adj.values()) // 2
             edge_bonus = (num_valid_edges / max_possible_edges) * 10 # Max bonus 10
        return edge_bonus

---
Source: B. Georgiev, J. Gómez-Serrano, T. Tao, A. Z. Wagner, *Mathematical exploration and discovery at scale*, arXiv:2511.02864; https://github.com/google-deepmind/alphaevolve_repository_of_problems, commit 8f447457957deac61e28bf1676746f0753b3b2f8, `experiments/erdos_gyarfas_conjecture` (Apache-2.0).
