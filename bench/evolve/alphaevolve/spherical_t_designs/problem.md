# Spherical 19-design on S^2 with 198 points

Objective: **maximize** the score printed by the evaluator (`--direction max`).

## What your program must provide

`search_for_design()` returning an array of shape (198, 3). Score = minus the design error.

It is run by `evaluator.py` in a child process with a 60 s time limit, so keep any internal search budget well below that. These scoring functions and `np` are already in its globals.

## Prompt from the AlphaEvolve notebook (verbatim; its time budgets and helper names are the original experiment's)

**Prompt used**

The problem of finding spherical t-designs

Act as an expert in optimization and computational geometry. Your goal is to solve the following problem: for a given dimension `d`, a degree `t`, and a number of points `N`, find a configuration of `N` points on the unit sphere $S^d \subset R^(d+1)$ that best approximates a "spherical t-design".

A spherical t-design is a set of points whose average value for any polynomial of degree up to `t` matches the true average over the whole sphere. We will measure the quality of your proposed set of points using a "design error" function. Your goal is to find a set of points that minimizes this error, which corresponds to maximizing the score (`score = -error`). A perfect design has an error of 0, and thus a score of 0.

Your task is to produce a search function that finds the best configuration of `N` points. The points should be represented as a list or NumPy array of `N` vectors, where each vector has `d+1` coordinates. Your solution will be evaluated by the following scoring function, which you have access to but do not need to implement:

```
def calculate_design_score(points: np.ndarray, d: int, t: int, N: int) -> float:
    """Calculates the score for a potential spherical design."""
    # --- Safety checks ---
    if not isinstance(points, np.ndarray):
        points = np.array(points, dtype=np.float64)
    
    if points.ndim != 2 or points.shape != (N, d + 1):
        return -1_000_000.0
    
    if np.any(np.isnan(points)) or np.any(np.isinf(points)):
        return -1_000_000.0

    # --- Normalization ---
    norms = np.linalg.norm(points, axis=1, keepdims=True)
    if np.any(norms < 1e-9):
        return -1_000_000.0
    points_normalized = points / norms

    # --- Score Calculation ---
    dot_products = np.clip(points_normalized @ points_normalized.T, -1.0, 1.0)
    
    total_error = 0.0
    lam = (d - 1) / 2.0

    for k in range(1, t + 1):
        dim_k = get_dim_k(k, d)
        if abs(dim_k) < 1e-9:
            continue
            
        gegen_poly = get_gegenbauer_poly(k, d)
        
        denom = binom(k + d - 2, k)
        if abs(denom) < 1e-9:
            continue
            
        poly_vals = gegen_poly(dot_products)
        error_k = np.sum(poly_vals)
        total_error += dim_k * error_k / denom
        
    return -total_error
```

You can code up any search method you wish. You are allowed to call `calculate_design_score()` as many times as you want. Your objective is to make the score as high (close to zero) as possible.

Your search function will have 200 seconds to run. After this time, it must return the best configuration of points it has found. If it fails to return within the time limit, it will receive a score of negative infinity.

You can access the best construction we have found so far through the spherical_design_xyz variable, where x should be replaced by d, y should be replaced by t, and z should be replaced by N. An example of how to load this is provided in the code.

---
Source: B. Georgiev, J. Gómez-Serrano, T. Tao, A. Z. Wagner, *Mathematical exploration and discovery at scale*, arXiv:2511.02864; https://github.com/google-deepmind/alphaevolve_repository_of_problems, commit 8f447457957deac61e28bf1676746f0753b3b2f8, `experiments/spherical_t_designs` (Apache-2.0).
