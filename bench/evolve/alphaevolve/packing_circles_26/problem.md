# Circle packing in the unit square, n = 26

Objective: **maximize** the score printed by the evaluator (`--direction max`).

## What your program must provide

`construct_packing(num_circles)` returning (centers (n,2), radii (n,), claimed score). Score = sum of radii.

It is run by `evaluator.py` in a child process with a 30 s time limit, so keep any internal search budget well below that. These scoring functions and `np` are already in its globals.

## Prompt from the AlphaEvolve notebook (verbatim; its time budgets and helper names are the original experiment's)

**Prompt used**

Act as an expert software developer. Your task is to iteratively improve the provided codebase. Your task is to write a search function that has 1000 seconds to find a way to place num_circles disjoint disks into the unit square [0,1] x [0,1] in such a way that the sum of their radii is as big as possible.

Your program will be evaluated with the command:
centers, radii, claimed_score = construct_packing(num_circles)

So you have to write a construct_packing(num_circles) function that returns three things:
- radii is an array of num_circles non-negative, finite numbers,
- centers must be a 2D NumPy array of shape (n,2), where each of the n rows contains an (x, y) coordinate pair for the center of a circle,
- claimed_score is the sum of the radii of the circles.

Remember, the circles must be disjoint. This will be checked automatically, with a snippet as follows:
for i in range(n):
  for j in range(i + 1, n):
    dist = np.sqrt(np.sum((centers[i] - centers[j]) ** 2))
    if radii[i] + radii[j] > dist:
      return False

Your code has to complete its search in a maximum of 1000 seconds. You may start your search from the previously found best construction, which will be available to you in the centers_26 and radii_26 global variables, where of course 26 should be replaced by num_circles.

You got this! I believe in you!!!

---
Source: B. Georgiev, J. Gómez-Serrano, T. Tao, A. Z. Wagner, *Mathematical exploration and discovery at scale*, arXiv:2511.02864; https://github.com/google-deepmind/alphaevolve_repository_of_problems, commit 8f447457957deac61e28bf1676746f0753b3b2f8, `experiments/packing_circles_max_sum_of_radii` (Apache-2.0).
