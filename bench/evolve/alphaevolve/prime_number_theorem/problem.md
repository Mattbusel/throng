# The prime number theorem (partial function)

Objective: **maximize** the score printed by the evaluator (`--direction max`).

## What your program must provide

`search_for_best_partial_function()` returning a dict {positive integer: real}.

It is run by `evaluator.py` in a child process with a 180 s time limit, so keep any internal search budget well below that. These scoring functions and `np` are already in its globals.

## Prompt from the AlphaEvolve notebook (verbatim; its time budgets and helper names are the original experiment's)

**Prompt used**

Act as an expert software developer and number theory specialist specializing in creating partial functions from a subset of the positive integers to the reals with certain properties. Your task is to generate a partial function, that maximizes a hidden evaluation function called evaluate_partial_function(partial_function, num_samples) that has something to do with number theory.

Keep in mind that the optimal function will have to be defined on way more than just a handful positive integers. All function values will always be clipped to [-10, 10] during the evaluation. Once you are getting closer to the optimal score of 1.0, try to see if you can guess the function you are constructing, based on the partial functions that have performed well so far.

Your program will be evaluated based on the best function it can produce within 100 seconds. If your function doesn't return anything within 100 seconds, it will be automatically disqualified. You will also be shown previous programs that did well, see below. You can also see what function they ended up with in the end. Feel free to start your search with this function, if you so wish.

You may call the evaluate_partial_function(partial_function, num_samples) yourself to check the score of any function you are considering. The num_samples parameter determines the accuracy of this evaluation. The higher number the more accurate it will be, but of course evaluation will be slower. After you return a function, it will be scored by calling this evaluate_partial_function(partial_function, num_samples) function with num_samples = 10_000_000.

---
Source: B. Georgiev, J. Gómez-Serrano, T. Tao, A. Z. Wagner, *Mathematical exploration and discovery at scale*, arXiv:2511.02864; https://github.com/google-deepmind/alphaevolve_repository_of_problems, commit 8f447457957deac61e28bf1676746f0753b3b2f8, `experiments/prime_number_theorem` (Apache-2.0).
