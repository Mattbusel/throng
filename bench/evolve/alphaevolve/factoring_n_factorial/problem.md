# Factoring N! into N numbers, N = 100

Objective: **maximize** the score printed by the evaluator (`--direction max`).

## What your program must provide

`search_for_best_partition(factors, num_groups)` returning one group index per prime factor of N!.

It is run by `evaluator.py` in a child process with a 120 s time limit, so keep any internal search budget well below that. These scoring functions and `np` are already in its globals.

## Prompt from the AlphaEvolve notebook (verbatim; its time budgets and helper names are the original experiment's)

**Prompt used**

Act as an expert software developer and optimization specialist specializing in partitioning numbers in an equitable way. You are given a long list of positive integers in increasing order, and a number num_groups. Your task is to write a program that searches for the best way to partition the numbers in the list into num_groups many groups, such that when we calculate the products of all numbers within the groups, the smallest resulting number will be as big as possible.

Example:
Input: the list [2, 2, 3, 3, 5, 7, 11], num_groups = 3
Output: [0, 1, 2, 0, 1, 2, 2]
Explanation: we put the first and fourth numbers in group number zero, so this group will be [2, 3], the product is 23 = 6.
Group number 1 is [2, 5], their product is 10.
Group number 2 has the number at the third position and at the sixth and seventh (last) position, so this group consists of [3, 7, 11], their product is 3711.
The smallest of these numbers is 6, so this particular partition receives the final score 6.
We can improve the scores by moving the number 11 from group number 2 to group number 0, resulting in the partition [0, 1, 2, 0, 1, 2, 0], with products 2311=66, 25=10, 3*7=21, and final score being min(66,10,21)=10. So this move has improved the score.

Your function has to return a list of length exactly as long as the input list. The exact evaluation function your construction will be scored by is as follows:

def calculate_smallest_group_product(curr_list, factors, num_groups):
  """Calculates the smallest group product for a list of factors."""
  if len(curr_list) != len(factors):
    return -1_000_001
  # if any of the coordinates are nan, return -1_000_000
  for i in range(len(curr_list)):
    if np.isnan(curr_list[i]):
      return -1_000_002
  # if any element of curr_list is not an integer in [1, num_groups], return -1_000_000
  for i in range(len(curr_list)):
    if curr_list[i] not in range(num_groups):
      return -1_000_003

products = [1] * num_groups
  for i in range(len(curr_list)):
    products[curr_list[i]] *= factors[i]
  return min(products)

Your task is to write a search function that searches for the best answer list. Your function will have 100 seconds to run, and after that it has to have returned the best list it found. If after 100 seconds it has not returned anything, it will be terminated with negative infinity points.

You may code up any search method you want, and you are allowed to call the calculate_smallest_group_product() function as many times as you want. You have access to it, you don't need to code up the calculate_smallest_group_product() function.

---
Source: B. Georgiev, J. Gómez-Serrano, T. Tao, A. Z. Wagner, *Mathematical exploration and discovery at scale*, arXiv:2511.02864; https://github.com/google-deepmind/alphaevolve_repository_of_problems, commit 8f447457957deac61e28bf1676746f0753b3b2f8, `experiments/factoring_n_factorial` (Apache-2.0).
