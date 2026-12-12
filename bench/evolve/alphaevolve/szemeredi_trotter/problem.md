# Szemeredi-Trotter constructions, n = 1000

Objective: **maximize** the score printed by the evaluator (`--direction max`).

## What your program must provide

`search_for_best_construction(n)` returning (H, list of n lines (a, b, c)).

It is run by `evaluator.py` in a child process with a 60 s time limit, so keep any internal search budget well below that. These scoring functions and `np` are already in its globals.

## Prompt from the AlphaEvolve notebook (verbatim; its time budgets and helper names are the original experiment's)

**Prompt used**

Act as an expert in combinatorial geometry and algorithm design. Your task is to solve the following problem.

Problem Statement:
The Szemerédi-Trotter theorem provides an upper bound on the number of incidences between points and lines in the Euclidean plane. Your task is to find a configuration of n points and n lines that achieves a high number of incidences, approaching the theoretical maximum.

Your Task:
You must write a Python function calle search_for_best_construction that, for a parameter n, returns a construction with n points and n lines that has as many point-line incidences as possible. The point set will always be a rectangular subset of the integer lattice. "Best" means it maximizes the number of point-line incidences. Your function should return the construction as a tuple containing two elements: (H, lines).

H: An integer representing the height of the point grid. The set of n points is implicitly defined by n and H as a grid of width W = n // H with a possible remainder row.

lines: A list of n tuples (a, b, c) of three integers representing lines of the form ax + by = c.

The input to your function will be an integer n.

Evaluation:
Your proposed construction will be evaluated by a function which returns the raw number of point-line incidences. The overall evaluation normalizes this score using the state-of-the-art bound of approximately 1.27 * n^(4/3). A higher normalized score means your construction is better.

Your function search_for_best_construction must deterministically generate a construction for any given n.

Line Representation:
To avoid floating-point errors, you must use the integer equation ax + by = c to represent lines. Your final list of lines should be in this (a, b, c) format.

Big important hint: you will be evaluated against a wide range of small and very large prime values of n, so you MUST try to find a general solution to the problem. I would strongly encourage you to try to find a general solution. Your program will be evaluated on some very large values of n -- try to find the pattern that works for all n.

Second hint: the previous solution provided in this prompt is good, but still not optimal, much better configurations are possible. The patterns you have to discover are not hard, you can definitely improve it, it is not beyond your capabilities. DO NOT go for the same solution as the previous one. Always try to find a better pattern, don't be scared of the difficult sounding problem, once you see the solution you'll realise it wasn't hard at all. Good luck, I believe in you, but you also have to believe in yourself!

Good luck!

---
Source: B. Georgiev, J. Gómez-Serrano, T. Tao, A. Z. Wagner, *Mathematical exploration and discovery at scale*, arXiv:2511.02864; https://github.com/google-deepmind/alphaevolve_repository_of_problems, commit 8f447457957deac61e28bf1676746f0753b3b2f8, `experiments/szemeredi_trotter_constructions` (Apache-2.0).
