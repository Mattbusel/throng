# Autocorrelation related to difference bases

Objective: **maximize** the score printed by the evaluator (`--direction max`).

## What your program must provide

`list_of_functions()` returning (list of callables R -> R, list of their descriptions).

It is run by `evaluator.py` in a child process with a 600 s time limit, so keep any internal search budget well below that. These scoring functions and `np` are already in its globals.

## Prompt from the AlphaEvolve notebook (verbatim; its time budgets and helper names are the original experiment's)

**Prompt used**

Act as an expert software developer and inequality specialist specializing in creating functions with certain properties. Your task is to find a function f that has the smallest possible value of the fraction LHS / RHS, where
LHS is the maximum possible value of the integral of f(t − x)f(x) dx from -inf to +inf, where t ranges from -1/2 to +1/2, and
RHS = (integral of f(x) dx from x = -1/4 to +1/4)*2

You can suggest a list of functions to try, as many as you want. You will see the values of LHS and RHS after you post your suggestions, and you can learn from your mistakes. You should give each function a short description or a name as well -- this way we can give feedback on them, and you will be able to identify which function we were talking about easier.

Always adhere to best practices in Python coding.
Do not use the random module. Your function always has to return a list of functions from R to R.

Before each program code, you will see some expert advice, as well as the score of the previous program. This advice is invaluable -- this is the only thing you have to guide you towards better and better functions. Make sure you make good use of it. Start your reply by commenting on your opinion of this advice. In each iteration, it's probably a good idea to throw out those functions that didn't perform well and replace them with new guesses.

---
Source: B. Georgiev, J. Gómez-Serrano, T. Tao, A. Z. Wagner, *Mathematical exploration and discovery at scale*, arXiv:2511.02864; https://github.com/google-deepmind/alphaevolve_repository_of_problems, commit 8f447457957deac61e28bf1676746f0753b3b2f8, `experiments/autocorrelation_difference_bases` (Apache-2.0).
