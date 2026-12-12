# Autocorrelation L2 inequality: lower bound

Objective: **maximize** the score printed by the evaluator (`--direction max`).

## What your program must provide

`get_heights()` returning a list of non-negative step heights of f.

It is run by `evaluator.py` in a child process with a 60 s time limit, so keep any internal search budget well below that. These scoring functions and `np` are already in its globals.

## Prompt from the AlphaEvolve notebook (verbatim; its time budgets and helper names are the original experiment's)

## A second autocorrelation inequality

Let $C$ be the smallest constant for which one has
$$ \|f*f\|_2^2 \leq C \|f*f\|_1 \|f*f\|_\infty$$
for all non-negative $f:\mathbb{R} \rightarrow \mathbb{R}$.
It is known that
$$ 0.88922 \leq C \leq 1,$$
with the lower bound coming from a step function construction by [Matolcsi and Vinuesa (2010)](https://www.sciencedirect.com/science/article/pii/S0022247X10006001). AlphaEvolve found a step function with 50,000 equally-spaced intervals on $[-1/4,1/4]$ that gives a better lower bound $0.961 \leq C$.

---
Source: B. Georgiev, J. Gómez-Serrano, T. Tao, A. Z. Wagner, *Mathematical exploration and discovery at scale*, arXiv:2511.02864; https://github.com/google-deepmind/alphaevolve_repository_of_problems, commit 8f447457957deac61e28bf1676746f0753b3b2f8, `experiments/autocorrelation_problems` (Apache-2.0).
