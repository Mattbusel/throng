# Sum-difference problem II

Objective: **maximize** the score printed by the evaluator (`--direction max`).

## What your program must provide

`search_for_best_set()` returning a list of integers.

It is run by `evaluator.py` in a child process with a 60 s time limit, so keep any internal search budget well below that. These scoring functions and `np` are already in its globals.

## Prompt from the AlphaEvolve notebook (verbatim; its time budgets and helper names are the original experiment's)

**Prompt used**

Ruzsa's inequality problem

Act as an expert software developer and optimization specialist specializing in
creating python lists of distinct integers with certain properties. Your task is to find a python list A consisting distinct integers wit the property that the set A - A is as large as possible, and at the same time the set A + A is as small as possible.
Here A + A is the set of all possible sums of two elements of A.

The exact score function your construction will be evaluated on is given below:

def get_score(best_list):
  """Returns the score for the given list."""
  # Calculate A - A where A = best_list
  if len(best_list) < 2:
    return 0

best_list_set = set(best_list)
  a_minus_a = set()
  for i in best_list:
    for j in best_list:
      a_minus_a.add(i - j)

a_plus_a = set()
  for i in best_list:
    for j in best_list:
      a_plus_a.add(i + j)

lhs = len(a_minus_a)
  rhs = len(a_plus_a)

if rhs == 1:
    print(best_list)
    print(a_plus_a)

return math.log(lhs) / math.log(rhs)

You may code up any search method you want, and you are allowed to call the
get_score() function as many times as you want. You have
access to it, you don't need to code up the get_score()
function. You want the score it gives you to be as high as possible!

Your task is to write a search function that searches for the best list. Your
function will have 1000 seconds to run, and after that it has to have returned
the best construction it found. If after 1000 seconds it has not returned
anything, it will be terminated with negative infinity points. You can use your
time best if you have an outer loop of the form
"while time.time() - start_time < 1000:"
or similar, just don't forget to define the "start_time" variable early
in your program. You may choose n, the length of the list, to be anything in
this experiment. Larger values of n have more potential for bigger scores, but
the search space is larger so they are harder to find. You'll have to balance it
accordingly!

Expert advice: consider a high-dimensional simplex $A =  (x_1,\dots,x_N) \in \Z_+^N: \sum_i x_i \leq N/2 $.

---
Source: B. Georgiev, J. Gómez-Serrano, T. Tao, A. Z. Wagner, *Mathematical exploration and discovery at scale*, arXiv:2511.02864; https://github.com/google-deepmind/alphaevolve_repository_of_problems, commit 8f447457957deac61e28bf1676746f0753b3b2f8, `experiments/sum_difference_problem_ii` (Apache-2.0).
