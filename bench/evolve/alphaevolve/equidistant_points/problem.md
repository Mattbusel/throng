# Equidistant points in convex polygons

Objective: **maximize** the score printed by the evaluator (`--direction max`).

## What your program must provide

`search_for_best_polygon(num_vertex)` returning the vertices of a strictly convex polygon in order.

It is run by `evaluator.py` in a child process with a 30 s time limit, so keep any internal search budget well below that. These scoring functions and `np` are already in its globals.

## Prompt from the AlphaEvolve notebook (verbatim; its time budgets and helper names are the original experiment's)

**Prompt used:**

Problem: Equidistant Vertices in Convex Polygons

Act as an expert in computational geometry and optimization. The problem is related to a conjecture stated as: "Every convex polygon has at least one vertex `v` such that no 4 other vertices are equidistant from `v`."

Your goal is to find a counterexample to this conjecture, or get as close as possible. Specifically, you need to find a convex polygon with `num_vertex` vertices where *every* vertex `v` has (at least) 4 other vertices that are *approximately* equidistant from `v`.

Your task is to implement a search function `search_for_best_polygon(num_vertex)` that takes the desired number of vertices as input and returns a list of 2D coordinates `[(x1, y1), (x2, y2), ..., (x_n, y_n)]` representing the vertices of the best convex polygon found.

Your solution will be evaluated by the `calculate_polygon_score` function, which aims to measure how close the polygon is to satisfying the condition for *all* vertices simultaneously.

You want to maximize this final score. A score close to 1 would indicate a polygon very close to being a counterexample.

You have access to the `calculate_polygon_score(polygon_points, num_vertex)` function within your search code. You don't need to redefine it.

Scoring function you have access to:
```
def calculate_polygon_score(polygon_points: List[Tuple[float, float]], num_vertex: int) -> float:
    """Calculates the overall score for the polygon (minimum vertex score)."""
```

Your search_for_best_polygon function will have 1000 seconds to run. It must return the list of coordinates for the best polygon found within that time.

---
Source: B. Georgiev, J. Gómez-Serrano, T. Tao, A. Z. Wagner, *Mathematical exploration and discovery at scale*, arXiv:2511.02864; https://github.com/google-deepmind/alphaevolve_repository_of_problems, commit 8f447457957deac61e28bf1676746f0753b3b2f8, `experiments/equidistant_points_in_convex_polygons` (Apache-2.0).
