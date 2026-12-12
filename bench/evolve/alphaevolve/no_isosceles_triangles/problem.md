# Subsets of the grid with no isosceles triangles, n = 64

Objective: **maximize** the score printed by the evaluator (`--direction max`).

## What your program must provide

`search_for_best_construction(n)` returning a list of grid points (x, y), 0 <= x, y < n.

It is run by `evaluator.py` in a child process with a 30 s time limit, so keep any internal search budget well below that. These scoring functions and `np` are already in its globals.

## Prompt from the AlphaEvolve notebook (verbatim; its time budgets and helper names are the original experiment's)

**Prompt used**

I need your help with my absolute favourite problem in mathematics, that I have been trying to solve for years. The goal is to find the largest possible subset of points from an n times n grid of points, such that no three of the selected points form an isosceles triangle.

An isosceles triangle is formed by three distinct points A, B, and C if at least two of the three distances between them are equal (e.g., d(A,B)=d(A,C)). We also forbid the degenerate case of three distinct collinear points P, Q, R where Q is the midpoint of the segment PR (since d(P,Q)=d(Q,R)).

Your Task:
You must write a Python function that, for a parameter n, returns the best isosceles-free construction it can. "Best" means it contains the maximum number of points while not forming any isosceles triangles. Your function should return the construction, represented as a list of (x, y) integer tuples, where each tuple contains the coordinates of a selected point. For example: [(0, 1), (1, 4), (4, 0)].

The input to your function will be an n value, which is the integer side length of the grid. This is guaranteed to be an integer, it will always be 64 or 100. All coordinates in your returned list must be within the range [0, n-1]. The parameter n will always be even.

The normalized_score you are seeing describes the size of the set, divided by n. It is believed that the optimal constructions have a normalized_score of around 16/9. For n=64, the best known construction has 110 points, whereas for n=100 the best known construction has 160 points. Try to reach these numbers if you can. And once you've reached them, see how high you can push them!

If you want to use local search to find the best construction (which is probably a very good idea for this problem), just keep in mind that you have to return your best solution within a 2000 second time limit. If you do not return anything for more than 2000 seconds, you will be disqualified for this particular round. You are more than welcome to use the full 2000 seconds for your search, there are no bonus points given for returning an answer quickly.

The optimal construction will be very close to being symmetric around a horizontal and a vertical axis. These two symmetry axes might not meet exactly in the midpoint of the grid, their intersection could be off by 0.5 in one of the two directios (i.e. in the 64x64 grid, the two axes might intersect at at (31, 31.5) instead of the midpoint which is (31.5, 31.5)). The optimal construction can likely be obtained by modifying such a 4-fold symmetric construction by a very tiny bit.

It also appears that there are typically very few points near the middle of the grid. To speed up your search, you might want to experiment with excluding a big area near the middle of the grid. Unfortunately it is not known how big this blank area will be.

You can also start your search from the previous best construction we found (it's displayed as a string, but you can just use 'eval' to turn it into an array, since it's coming from a trusted source). Just keep in mind the previous best construction might be stuck in a local maximum.

Good luck, I believe in you!

---
Source: B. Georgiev, J. Gómez-Serrano, T. Tao, A. Z. Wagner, *Mathematical exploration and discovery at scale*, arXiv:2511.02864; https://github.com/google-deepmind/alphaevolve_repository_of_problems, commit 8f447457957deac61e28bf1676746f0753b3b2f8, `experiments/subsets_of_the_grid_with_no_isosceles_triangles` (Apache-2.0).
