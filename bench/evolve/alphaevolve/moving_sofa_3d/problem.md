# The 3D moving sofa problem

Objective: **maximize** the score printed by the evaluator (`--direction max`).

## What your program must provide

`search_for_best_path_3d()` returning a path of 6D poses.

It is run by `evaluator.py` in a child process with a 600 s time limit, so keep any internal search budget well below that. These scoring functions and `np` are already in its globals.

## Prompt from the AlphaEvolve notebook (verbatim; its time budgets and helper names are the original experiment's)

**Prompt used**

Act as an expert software developer and optimization specialist specializing in creating Python lists representing sequences of 6-dimensional poses. Your task is to find a Python list, where each element is itself a list of six numbers [x, y, z, yaw, pitch, roll], that achieves the highest possible score according to the scoring function described below.

The scoring function, let's call it compute_score(path, grid_fineness, translation_tol, rotation_tol), simulates moving a 3D "sofa" represented by a cloud of points along the given path. The path is defined by your list of 6D poses. The corridor has a specific, fixed geometry: it starts as a unit-width square tube along the negative X-axis, turns 90 degrees right (to follow the positive Y-axis), goes straight for a defined distance, then turns 90 degrees up (to follow the positive Z-axis), eventually opening into a large, unconstrained cubic region.

The simulation works as follows:

An initial dense grid of points (where points are spaced grid_fineness apart, a parameter you specify) representing the potential sofa is generated (filling the start of the corridor).

The provided path (your list of 6D poses) is augmented with a fixed starting pose (centered in the initial corridor segment) and a fixed ending pose (within the final large cubic region). This full path is then smoothed by adding extra poses, interpolating between poses that are too far apart in translation or rotation (using translation_tol and rotation_tol specified as you). rotation_tol is specified in degrees.

The simulation steps through the smoothed path. At each step, the sofa points are transformed according to the current pose.

For each step in the path, first we apply the x-transformation. Any point whose straight-line path along this x-transformation is not contained entirely in the corridor is discarded.
Next we apply the y-transformation then the z-translation, and similarly discard points whose path is not contained in the corridor.
Then we apply the rotation (this is the 3d rotation in one step). For each sofa point, we draw a bounding box which contains the entire arc of the rotation (i.e., from the minimum to the maximum x-coordinate, and similarly for the y and z coordinates). We discard a point if its bounding box is not contained entirely within the corridor.

The final score returned by compute_score is the fraction of the initial points that survive the entire journey through the smoothed path. A higher fraction means a larger "volume" of the sofa made it through. The score will be between 0.0 and 1.0 (or slightly negative for specific failure cases, which should be avoided).

Your goal is to create the list of intermediate 6D poses (the path argument) that maximizes this survival fraction. Each element [x, y, z, yaw, pitch, roll] represents a target pose:

x, y, z: The target coordinates for the sofa's reference point (origin).

yaw, pitch, roll: The target orientation angles in degrees (e.g., using ZYX Euler convention: Yaw around Z, Pitch around Y, Roll around X).

You must find the highest scoring list of intermediate poses. The implicit start pose is approximately [-3.1, 0, 0, 0, 0, 0] and the implicit end pose is approximately [0.5, 2.5 + 0.5, 4.0 + 1.0, 0, 90, 0] (deep within the final large cube region). Your list defines the key poses between these implicit start/end points.

You may code up any search method you want. You will have access to the compute_score function; you do not need to implement it yourself.
Your solution will be evaluated with whatever values of grid_fineness, translation_tol and rotation_tol your search_for_best_path_3d returns.
You want the survival fraction score to be as high as possible!
You might find that using finer (smaller) values of grid_fineness, translation_tol and rotation_tol allows you to achieve higher scores.
You might also find it useful to run some faster, cheaper evaluations using coarser (higher) values, and then check them with the lower values.

Your task is to write a search function that searches for the best list of
placements. Your function will have 5000 seconds to run, and after that, it has
to have returned the best construction it found. If after 5000 seconds it has
not returned anything, it will be terminated with negative infinity points.
The search function must take the following arguments:

```
def search_for_best_path_3d(
    initial_path_guess: List[List[float]],
) -> Tuple[List[List[float]], float, float, float]:
    # Your code here.
    # Must return the best_path, grid_fineness, translation_tol, rotation_tol
```

The best_path list returned by your search function should contain a list of lists containing [x, y, z, yaw, pitch, roll] poses.

---
Source: B. Georgiev, J. Gómez-Serrano, T. Tao, A. Z. Wagner, *Mathematical exploration and discovery at scale*, arXiv:2511.02864; https://github.com/google-deepmind/alphaevolve_repository_of_problems, commit 8f447457957deac61e28bf1676746f0753b3b2f8, `experiments/the_3d_moving_sofa` (Apache-2.0).
