# No 5 points on a sphere, n = 8

Objective: **maximize** the score printed by the evaluator (`--direction max`).

## What your program must provide

`search_for_best_construction(n)` returning a list of points of {0..n-1}^3.

It is run by `evaluator.py` in a child process with a 600 s time limit, so keep any internal search budget well below that. These scoring functions and `np` are already in its globals.

## Prompt from the AlphaEvolve notebook (verbatim; its time budgets and helper names are the original experiment's)

**Prompt used**

I need your help with a fascinating problem in combinatorial geometry. The goal is to find the largest possible subset of points from an n x n x n grid of points, such that no five of the selected points lie on the same sphere.

The Co-spherical Condition

Five distinct points are "co-spherical" (lie on the same sphere) if a specific mathematical condition is met. If we have five points $p_1, p_2, p_3, p_4, p_5$, where each point $p_i = (x_i, y_i, z_i)$, they are co-spherical if and only if the following determinant is zero:

x_1 & y_1 & z_1 & x_1^2+y_1^2+z_1^2 & 1 \
x_2 & y_2 & z_2 & x_2^2+y_2^2+z_2^2 & 1 \
x_3 & y_3 & z_3 & x_3^2+y_3^2+z_3^2 & 1 \
x_4 & y_4 & z_4 & x_4^2+y_4^2+z_4^2 & 1 \
x_5 & y_5 & z_5 & x_5^2+y_5^2+z_5^2 & 1
 = 0

This also forbids the degenerate case where 5 points lie on the same plane.

Your Task

You must write a Python function that, for a parameter n, returns the best sphere-free construction it can. "Best" means it contains the maximum number of points without any five points being co-spherical. Your function should return the construction as a list of (x, y, z) integer tuples. For example: [(0, 0, 1), (0, 1, 0), (1, 0, 0), ...].

The input to your function will be an n value, which is the integer side length of the 3D grid. It will be a small integer, for example, 7, 8, or 10. All coordinates in your returned list must be within the range [0, n-1].

For context, the maximum known size for n=8 is 22. Try to find a set of this size, and then see if you can find large sets for other values of n.

Important Considerations

\item Time Limit: You must return your best solution within a 2000-second time limit. You are encouraged to use the full time for your search.

\item Computational Cost: The main challenge is the computational cost. Checking if a new point can be added to a set of size m requires calculating up to m choose 4 determinants. A simple greedy search will slow down very quickly.

\item \Starting Point: You can start your search from the previous best construction we found (it's displayed as a string, and you can use eval to turn it into a list). Just keep in mind the previous best construction might be the result of a specific greedy order and not a global optimum. Its neighborhood has already been thoroughly explored, so you probably want to prioritize getting as far away from it as possible.

Good luck, I believe in you!

---
Source: B. Georgiev, J. Gómez-Serrano, T. Tao, A. Z. Wagner, *Mathematical exploration and discovery at scale*, arXiv:2511.02864; https://github.com/google-deepmind/alphaevolve_repository_of_problems, commit 8f447457957deac61e28bf1676746f0753b3b2f8, `experiments/no_5_on_a_sphere` (Apache-2.0).
