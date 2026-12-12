# Block stacking problem

Objective: **maximize** the score printed by the evaluator (`--direction max`).

## What your program must provide

`get_positions(n)` returning n right endpoints (bottom to top). Score = sum of the overhangs for n = 2..49.

It is run by `evaluator.py` in a child process with a 30 s time limit, so keep any internal search budget well below that. These scoring functions and `np` are already in its globals.

## Prompt from the AlphaEvolve notebook (verbatim; its time budgets and helper names are the original experiment's)

**Prompt used**

Act as a research mathematician, software developer and optimization specialist
in constructing lists of floats with certain extremal properties.

GOAL:
Your task is to find a general algorithm which, for a given
natural number n, produces a python list of n positive floats ("positions") that
maximizes the following scoring function:

def get_positions_score(positions: list[float]) -> float:
  """Calculates the score of given points."""
  n = len(positions)
  if n == 0:
    return 0.0

if n == 1:
    if positions[0] - 0.5 >= 0.0 - FLOAT_TOLERANCE:
      return -1.0
    return positions[0]

sum_all = 0.0
  for k in range(n):
    sum_all += (positions[k] - 0.5)
  sum_all_avg = sum_all / n
  if sum_all_avg >= 0.0 - FLOAT_TOLERANCE:
    return -1.0

upper_sum = 0.0
  upper_count = 0.0

if n > 1:
    upper_sum = positions[n-1] - 0.5
    upper_count = 1.0

for i in range(n - 2, -1, -1):
    upper_sum_avg = upper_sum / upper_count
    lb = positions[i] - 1.0
    ub = positions[i]
    if not (lb - FLOAT_TOLERANCE <= upper_sum_avg <= ub + FLOAT_TOLERANCE):
      return -1.0
    upper_sum += (positions[i] - 0.5)
    upper_count += 1.0
  return positions[-1]

Specifically, the Python function that contains your algorithm and you have to
provide is called get_positions() and has the following signature:

def get_positions(n: int) -> list[float]:

HINTS:
1. You will be evaluated against a wide range of small and large values of n, so
you MUST try to find a general solution to the problem. I would strongly
encourage you to try to find a general solution. Your program will be evaluated
on some very large values of n -- try to find the pattern that works for all n.

The previous solution provided in this prompt is still not optimal, much better configurations are possible. The patterns you have to discover are not hard, you can definitely improve it, it is not beyond your capabilities. DO NOT go for the same solution as the previous one. Always try to find a better pattern, don't be scared of the difficult sounding problem, once you see the solution you'll realise it wasn't hard at all. Good luck, I believe in you, but you also have to believe in yourself!
IMPORTANT CONSTRAINTS:
0. Your algorithm needs to be fast!!! If get_sequences() takes more than 15
seconds to run, you will get a penalty.
1. The function get_sequences must be deterministic!
Please keep in mind that if the provided get_sequences function is NOT
deterministic (e.g. uses randomness) your algorithm will receive a penalty
during the scoring.
2. Try to keep get_sequences concise, short and human-readable.

---
Source: B. Georgiev, J. Gómez-Serrano, T. Tao, A. Z. Wagner, *Mathematical exploration and discovery at scale*, arXiv:2511.02864; https://github.com/google-deepmind/alphaevolve_repository_of_problems, commit 8f447457957deac61e28bf1676746f0753b3b2f8, `experiments/block_stacking_problem` (Apache-2.0).
