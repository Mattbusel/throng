# Hypergraph Turan number of the tetrahedron

Objective: **maximize** the score printed by the evaluator (`--direction max`).

## What your program must provide

`search_for_best_sequence(sequence_length, weights_length)` returning (0/1 array, weights).

It is run by `evaluator.py` in a child process with a 60 s time limit, so keep any internal search budget well below that. These scoring functions and `np` are already in its globals.

## Prompt from the AlphaEvolve notebook (verbatim; its time budgets and helper names are the original experiment's)

**Prompt used**

Act as an expert software developer and optimization specialist specializing in creating arrays  with certain properties.
Your task is to generate two lists: the first one consisting of zeros and ones, the second one consisting of weights between 0 and 1. Your two lists will be evaluated by a mystery evaluation function that you are allowed to run yourself, but unfortunately we don't know what exactly it does.

Your task is to write a search function that searches for the two best lists. Your function will have 1000 seconds to run, and after that it has to have returned the best lists it found. If after 1000 seconds it has not returned anything, it will be terminated with negative infinity points. All numbers in your sequences have to be positive or zero.

You may code up any search method you want, and you are allowed to call the evaluate_sequences() function as many times as you want. You have access to it, you don't need to code up the evaluate_sequences() function. The score to beat is 0.5555. Good luck!

---
Source: B. Georgiev, J. Gómez-Serrano, T. Tao, A. Z. Wagner, *Mathematical exploration and discovery at scale*, arXiv:2511.02864; https://github.com/google-deepmind/alphaevolve_repository_of_problems, commit 8f447457957deac61e28bf1676746f0753b3b2f8, `experiments/hypergraph_turan_tetrahedron` (Apache-2.0).
