# Packing unit cubes in a cube

Objective: **minimize** the score printed by the evaluator (`--direction min`).

## What your program must provide

`search_for_best_packings_3d(num_cubes)` returning num_cubes tuples (x, y, z, x_angle, y_angle, z_angle) with angles in degrees. Score = side of the smallest axis-parallel cube containing them; overlaps are rejected.

It is run by `evaluator.py` in a child process with a 30 s time limit, so keep any internal search budget well below that. These scoring functions and `np` are already in its globals.

## Prompt from the AlphaEvolve notebook (verbatim; its time budgets and helper names are the original experiment's)

**Prompt used**

Act as an expert in optimization and geometry, to solve the following question:
what is the smallest cube that can fit 'num_cubes' unit cubes in it without them
overlapping?

Your task is to produce a search function that searches for the best placements
of the num_cubes unit cubes. The side length of the big cube containing all num_cubes of
your unit cubes will be calculated automatically, and that will be your
score. More precisely, you will have to produce a list of placements, which is
num_cubes tuples of size 6 of the form (x, y, z, x_angle, y_angle, z_angle), and you will be evaluated with the
calculate_packing_score_cubes_3d(placements: List[Tuple], num_cubes: int) function which computes the smallest bounding box, and heavily penalizes overlapping unit cubes.
This function returns two things: the current score that we want to maximise, and also a "fixed" version of the input placements, which just fixes some obvious inaccuracies that may be present in the input.

You could call this as follows:
score, fixed_placements = calculate_packing_score_cubes_3d(placements, num_cubes)

You will also have access to a squeezing function that tries to greedily compress the existing configuration. You may call it for example like this:

squeezed_placements = squeeze_placements_3d([tuple(item) for item in placements], num_passes=5, binary_search_iterations=10)

This squeezing function usually improves things, but it can occasionally produce worse results than the input, its codebase is a bit unreliable.

You may code up any search method you want, and you are allowed to call the
calculate_packing_score_cubes_3d() function as many times as you want. You have
access to it, you don't need to code up the calculate_packing_score_cubes_3d() or the squeeze_placements_3d() functions. You want the score to be as high as possible!

Your task is to write a search function that searches for the best placements. Your
function will have 1000 seconds to run, and after that it has to have returned
the best construction it found. If after 1000 seconds it has not returned anything, the program will be terminated with a huge negative score.

Good luck!

---
Source: B. Georgiev, J. Gómez-Serrano, T. Tao, A. Z. Wagner, *Mathematical exploration and discovery at scale*, arXiv:2511.02864; https://github.com/google-deepmind/alphaevolve_repository_of_problems, commit 8f447457957deac61e28bf1676746f0753b3b2f8, `experiments/packing_unit_cubes` (Apache-2.0).
