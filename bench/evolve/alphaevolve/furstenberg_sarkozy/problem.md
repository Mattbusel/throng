# Furstenberg-Sarkozy problem (squares mod m)

Objective: **maximize** the score printed by the evaluator (`--direction max`).

## What your program must provide

`find_best_set_furstenberg()` returning (list of residues, squarefree modulus m).

It is run by `evaluator.py` in a child process with a 30 s time limit, so keep any internal search budget well below that. These scoring functions and `np` are already in its globals.

## Prompt from the AlphaEvolve notebook (verbatim; its time budgets and helper names are the original experiment's)

**Prompt used**

Act as an expert software developer and optimization specialist specializing in
creating python lists of distinct integers with certain properties. Your task is to find a python list of distinct integers that is the largest subset of 1,...,N that does not contain any two elements that differ by a perfect cube modulo N. The key here will be to choose N wisely. It has to be square-free, but otherwise not much is known about what N is a good candidate.
The exact score function your construction will be evaluated on is given below:

def get_score(best_list, best_m):
  """Returns the score for the best list."""
  # if best_m is not square-free, return 0

if not is_square_free(best_m):
    return 0
  best_list_set = set(best_list)
  best_list_set = set([x % best_m for x in best_list_set])
  kth_power_residues = set()
  for y in range(1, best_m):
    residue = pow(y, 3, best_m)
    if residue != 0:
      kth_power_residues.add(residue)
  non_zero_residues = sorted(list(kth_power_residues))

---
Source: B. Georgiev, J. Gómez-Serrano, T. Tao, A. Z. Wagner, *Mathematical exploration and discovery at scale*, arXiv:2511.02864; https://github.com/google-deepmind/alphaevolve_repository_of_problems, commit 8f447457957deac61e28bf1676746f0753b3b2f8, `experiments/furstenberg_sarkozy_problem` (Apache-2.0).
