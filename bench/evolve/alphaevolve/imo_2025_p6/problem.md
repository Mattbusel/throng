# Variant of IMO 2025 Problem 6, n = 36

Objective: **maximize** the score printed by the evaluator (`--direction max`).

## What your program must provide

`search_for_best_tiling(n)` returning tiles (row, column, height, width).

It is run by `evaluator.py` in a child process with a 60 s time limit, so keep any internal search budget well below that. These scoring functions and `np` are already in its globals.

## Prompt from the AlphaEvolve notebook (verbatim; its time budgets and helper names are the original experiment's)

**Prompt used**

Act as an expert in combinatorial optimization and computational geometry. Your task is to solve the following grid tiling problem.

Problem Statement:
Consider an n by n grid of unit squares. You need to place non-overlapping rectangular tiles on this grid. The sides of each tile must align with the grid lines. Your goal is to find the minimum number of tiles required to cover the grid such that every row and every column has exactly one unit square that is not covered by a tile.

Your Task:
You must write a Python search function that, for a given grid size n, finds the best possible arrangement of tiles. "Best" means it satisfies the condition and uses the fewest tiles. Your function should return a list of tiles, where each tile is represented by a tuple of four integers: (row, column, height, width). The input to your function will be an 'n' value, which is the grid size. This is guaranteed to be an integer.

Evaluation:
Your proposed tiling will be evaluated by the calculate_score function provided below. Your goal is to find a tiling that maximizes this score. A higher score means a better solution. The score is designed to heavily penalize solutions that violate the problem's constraints (e.g., overlapping tiles, tiles out of bounds, or incorrect number of uncovered squares per row/column). For a valid solution, the score is simply the negative of the number of tiles used, so maximizing the score is equivalent to minimizing the number of tiles.

Here is the scoring function you will be evaluated against:

```
def calculate_score(tiles: List[Tuple[int, int, int, int]], n: int) -> float:
    """
    Calculates the score for a given tiling configuration.
    A higher score is better.
    """
    # Basic type and format checks
    [...]

    # Core logic (JIT-compiled for speed)
    grid = np.zeros((n, n), dtype=np.int32)
    [Fill up the grid with the tiles]

    uncovered_per_row = n - np.sum(grid, axis=1)
    uncovered_per_col = n - np.sum(grid, axis=0)

    row_penalty = np.sum(np.abs(uncovered_per_row - 1))
    col_penalty = np.sum(np.abs(uncovered_per_col - 1))
    total_penalty = row_penalty + col_penalty

    score = -tiles_array.shape[0] - 1000 * total_penalty
    return float(score)
```


You can call this calculate_score function as many times as you want within your search function. You don't have to implement this, it's already found elsewhere in the codebase.

Search Function Requirements:
Your search function will be given 10 seconds to run. After this time, it must return the best list of tiles it has found. Structure your search with a main loop like while time.time() - start_time < 10: to manage the runtime.

Big important hint: you must try to find a general solution to the problem. Instead of focusing on the search, I would strongly encourage you to try to find a general solution to the problem. Your program will be evaluated on some very large values of n, where the search won't help you -- try to find the pattern instead that works for all n.

Second hint: much better configurations are possible than the program you are shown. The patterns you have to discover are not hard, you don't need to use any deep results at all. Always try to find a better pattern, don't be scared of the difficult sounding problem, once you see the solution you'll realise it wasn't hard at all. Good luck, I believe in you, but you also have to believe in yourself!

Good luck!

---
Source: B. Georgiev, J. Gómez-Serrano, T. Tao, A. Z. Wagner, *Mathematical exploration and discovery at scale*, arXiv:2511.02864; https://github.com/google-deepmind/alphaevolve_repository_of_problems, commit 8f447457957deac61e28bf1676746f0753b3b2f8, `experiments/imo_2025_p6` (Apache-2.0).
