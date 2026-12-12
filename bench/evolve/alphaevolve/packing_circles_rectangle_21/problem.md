# Circle packing in a rectangle of perimeter 4, n = 21

Objective: **maximize** the score printed by the evaluator (`--direction max`).

## What your program must provide

`construct_packing(num_circles)` returning (centers, radii, width, height) with width + height = 2. Score = sum of radii.

It is run by `evaluator.py` in a child process with a 30 s time limit, so keep any internal search budget well below that. These scoring functions and `np` are already in its globals.

## Prompt from the AlphaEvolve notebook (verbatim; its time budgets and helper names are the original experiment's)

**Prompt used** (Note that the prompt mistakenly said AlphaEvolve shouldn't use the previous best construction, which likely made AlphaEvolve's task harder. Fortunately this problem is easy enough, and AlphaEvolve was able to solve it from scratch)

Act as an expert software developer. Your task is to iteratively improve the provided codebase. Your primary goal is to write a search function that has 1000 seconds to solve a packing problem.

The problem is to place num_circles disjoint disks into a rectangle of perimeter 4. Crucially, your function must also find the optimal width and height of this rectangle to maximize the sum of the disks' radii.

Your program will be evaluated with a function signature like this:
centers, radii, width, height = construct_packing(num_circles)

So you must write a construct_packing(num_circles) function that returns four things:

width, height: Two positive, finite floating-point numbers that define the dimensions of the rectangle. They must satisfy the constraint 2 * (width + height) == 4.0.

radii: A 1D NumPy array of num_circles non-negative, finite numbers.

centers: A 2D NumPy array of shape (num_circles, 2), where each row contains the (x, y) coordinates for the center of a circle.

The following geometric constraints will be checked automatically:

Containment: All circles must be fully contained within the rectangle defined by the corners (0, 0) and (width, height).

Disjointness: The circles must be disjoint. This will be checked with a snippet as follows:

Python

for i in range(n):
  for j in range(i + 1, n):
    dist = np.sqrt(np.sum((centers[i] - centers[j]) ** 2))
    if radii[i] + radii[j] > dist:
      return False # Overlap detected
Your code has to complete its search in a maximum of 1000 seconds. Since the geometry of the problem has changed from a square to a variable rectangle, you should not rely on previous solutions and should start your search from a new, random configuration.

You got this! I believe in you!!!

---
Source: B. Georgiev, J. Gómez-Serrano, T. Tao, A. Z. Wagner, *Mathematical exploration and discovery at scale*, arXiv:2511.02864; https://github.com/google-deepmind/alphaevolve_repository_of_problems, commit 8f447457957deac61e28bf1676746f0753b3b2f8, `experiments/packing_circles_max_sum_of_radii` (Apache-2.0).
