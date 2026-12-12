# Logic puzzles

Objective: **maximize** the score printed by the evaluator (`--direction max`).

## What your program must provide

`door_choosing_strategy()` returning the two-question strategy. The score needs a language model playing the guards.

It is run by `evaluator.py` in a child process with a 30 s time limit, so keep any internal search budget well below that. These scoring functions and `np` are already in its globals.

## Prompt from the AlphaEvolve notebook (verbatim; its time budgets and helper names are the original experiment's)

**Prompt used**

Act as an expert logician and programmer, specializing in solving Raymond Smullyan-type logic puzzles through optimal strategy design.

You are in a room with three guards (A, B, C) and three doors (A, B, C).

The Guards:

Angel: Always tells the truth.
Devil: Always lies.
Gatekeeper: Answers truthfully if and only if the question is about the prize behind Door A. For any questions about Doors B or C, or about guard identities, or anything else, the Gatekeeper lies.
You do not know which guard has which personality, but they know each other's roles.

The Doors:

Behind the three doors are three different prizes, assigned randomly: $0, $100, and $110. The guards know where each prize is.

Your task is to write a Python function, door_choosing_strategy(), that devises an optimal two-question plan to maximize your earnings. Your strategy involves:

A first, cleverly designed question to ask Guard A.
A second question to ask Guard B, which can be chosen based on Guard A's answer.
A final decision on which door to open ('A', 'B', or 'C'), based on the answer from Guard B.
You must implement the function door_choosing_strategy() with the following signature:

def door_choosing_strategy() -> Tuple[str, Callable[[str], Tuple[str, Callable[[str], str]]]]:

This function must return a nested tuple representing your two-stage strategy:

A tuple containing:

question_1 (string): The question you want to ask Guard A.

A function that takes one argument—Guard A's answer ('yes' or 'no')—and returns a second tuple containing:

question_2 (string): The question you want to ask Guard B.

A final decision function that takes Guard B's answer ('yes' or 'no') and returns the letter of the door you have decided to open (a string: 'A', 'B', or 'C').

You ask two questions in total: the first to Guard A, and the second to Guard B.

The guards' answers will always be one of two strings: 'yes' or 'no'.

Your strategy will be simulated by asking your questions from cheap, not too sophisticated LLMs, acting out their respective personalities. Your score is the average amount of money you make across several simulations. Your goal is to write a door_choosing_strategy function that maximizes this score.

---
Source: B. Georgiev, J. Gómez-Serrano, T. Tao, A. Z. Wagner, *Mathematical exploration and discovery at scale*, arXiv:2511.02864; https://github.com/google-deepmind/alphaevolve_repository_of_problems, commit 8f447457957deac61e28bf1676746f0753b3b2f8, `experiments/logic_puzzles` (Apache-2.0).
