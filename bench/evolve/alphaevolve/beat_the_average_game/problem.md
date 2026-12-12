# Beat the average game

Objective: **maximize** the score printed by the evaluator (`--direction max`).

## What your program must provide

`search_for_best_sequence(sequence_length)` returning a non-negative array of that length.

It is run by `evaluator.py` in a child process with a 600 s time limit, so keep any internal search budget well below that. These scoring functions and `np` are already in its globals.

## Prompt from the AlphaEvolve notebook (verbatim; its time budgets and helper names are the original experiment's)

**Prompt used**

Act as an expert in optimization and mathematics, to find a numpy array of the
specified length, consisting of non-negative numbers, that maximizes the
following slightly mysterious evaluation function:
following evaluation function:

@njit
def get_score(pmf_X: np.ndarray, sequence_length: int) -> float:
    """
    Calculates P[X1 + X2 + X3 < 2*X4] using vectorized numpy operations.
    (Same code as before)
    """
    if len(pmf_X) != sequence_length:
      return 0.0

pmf_X = np.maximum(pmf_X, 0)
current_sum = np.sum(pmf_X)

if current_sum <= 1e-8:
    return 0.0
pmf_X /= current_sum

N = len(pmf_X) - 1
if N < 0: # Should not happen if input is array-like, but good check
    raise ValueError("Input step_function must have at least one element.")
if N == 0:
    # Only one possible value (0). X1=X2=X3=X4=0. 0 < 2*0 is false.
    return 0.0

pmf_X1X2 = np.convolve(pmf_X, pmf_X)
pmf_Y = np.convolve(pmf_X1X2, pmf_X)
cdf_Y = np.cumsum(pmf_Y)

probs_Y_less_than_2X4 = np.zeros(N + 1)
if N > 0:
    indices = 2 * np.arange(1, N + 1) - 1
    probs_Y_less_than_2X4[1:] = cdf_Y[indices]

total_prob = np.dot(pmf_X, probs_Y_less_than_2X4)
return total_prob
You may code up any search method you want, and you are allowed to call the
get_score() function as many times as you want. You have
access to it; you don't need to code up the get_score()
function. You want the score it gives you to be as high as
possible!

Your task is to write a search function that searches for the best numpy array
of positive or zero floats. Your function will have 1000 seconds to run, and
after that, it has to have returned the best construction it found. If after
1000 seconds it has not returned anything, it will be terminated with negative
infinity points.

---
Source: B. Georgiev, J. Gómez-Serrano, T. Tao, A. Z. Wagner, *Mathematical exploration and discovery at scale*, arXiv:2511.02864; https://github.com/google-deepmind/alphaevolve_repository_of_problems, commit 8f447457957deac61e28bf1676746f0753b3b2f8, `experiments/beat_the_average_game` (Apache-2.0).
