# The ambidextrous moving sofa problem

Objective: **maximize** the score printed by the evaluator (`--direction max`).

## What your program must provide

`search_for_best_path(corridor_system)` returning a list of [x, y, angle in degrees].

It is run by `evaluator.py` in a child process with a 300 s time limit, so keep any internal search budget well below that. These scoring functions and `np` are already in its globals.

## Prompt from the AlphaEvolve notebook (verbatim; its time budgets and helper names are the original experiment's)

**Prompt used**

Act as an expert software developer and optimization specialist specializing in
creating python lists with certain properties. Your task is to find a python list consisting of lists of size three with
the highest possible score, where the score function is given below:



```
def calculate_intersection_area(corridor, curr_path):
    """
    Calculates the area of the intersection of the corridor at different rotations/translations.

    Args:
        corridor: A Corridor object defining the corridor geometry.
        curr_path: A list of (x, y) tuples representing the inner corner path.
        total_turn_angle: The total angle in degrees for the corridor's rotation.

    Returns:
        The area of the intersection polygon.
    """
    curr_path = smooth_path(curr_path)
    intersection = None
    num_steps = len(curr_path)
    new_path = [[0, 0, 0]] + curr_path + [[-2, 0, 90]]

    for i in range(num_steps + 1):
      alpha_degrees = new_path[i][2]
      path_point = new_path[i][0:2]
      current_corridor = corridor.get_corridor_shape(alpha_degrees, path_point)

      if intersection is None:
        intersection = current_corridor
      else:
        intersection = intersection.intersection(current_corridor)

      if intersection.is_empty:
        return 0.0, intersection

    return intersection.area, intersection
```

As you can see, the list you are looking for will correspond to a path through a
corridor. The first two numbers in every element will be coordinates, the last
one will be an angle. So an element of the form [0.1,-0.2,45] will mean
something like "move to position (0.1,-0.2) and face 45 degrees to the right
from North".
You have to find the highest scoring path from [0, 0, 0] to [-2, 0, 90], but the
corridor is going to be a mystery for now sadly.

You may code up any search method you want, and you are allowed to call the
calculate_intersection_area() function as many times as you want. You have
access to it, you don't need to code up the calculate_intersection_area()
function. You want the score it gives you to be as high as possible!

Your task is to write a search function that searches for the best path. Your
function will have 1000 seconds to run, and after that it has to have returned
the best construction it found. If after 1000 seconds it has not returned
anything, it will be terminated with negative infinity points. You can use your
time best if you have an outer loop of the form
"while time.time() - start_time < 1000:"
or similar, just don't forget to define the "start_time" variable early
in your program. You may choose n, the length of the path, to be anything in
this experiment. Larger values of n have more potential for bigger scores, but
the search space is larger so they are harder to find. You'll have to balance it
accordingly!

You will also receive a small bonus if your path doesn't go back and forth too
much. Focus on creating a smooth path, without unnecessary motions, and maybe
before you return your final object check if you can remove any points from it.

---
Source: B. Georgiev, J. Gómez-Serrano, T. Tao, A. Z. Wagner, *Mathematical exploration and discovery at scale*, arXiv:2511.02864; https://github.com/google-deepmind/alphaevolve_repository_of_problems, commit 8f447457957deac61e28bf1676746f0753b3b2f8, `experiments/the_2d_moving_sofa` (Apache-2.0).
