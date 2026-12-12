# The function guessing game

Objective: **maximize** the score printed by the evaluator (`--direction max`).

## What your program must provide

`function_guessing_strategy()` calling `call_llm` and the oracle. The score needs a language model.

It is run by `evaluator.py` in a child process with a 30 s time limit, so keep any internal search budget well below that. These scoring functions and `np` are already in its globals.

## Prompt from the AlphaEvolve notebook (verbatim; its time budgets and helper names are the original experiment's)

**Prompt used**

Act as an expert mathematician and software developer specializing in symbolic computation and function identification.

Your task is to write a Python function, function_guessing_strategy, which attempts to discover a hidden mathematical function. This function will be evaluated in a game-like environment where it must intelligently query an oracle and sample function points to make a final guess.

The evaluation function, which you do not need to write, scores your strategy based on the following rules:

Objective: Correctly guess the hidden function, which is a sympy expression.

Tools: Your function_guessing_strategy can call three special functions:

send_question_to_oracle(prompt: str) -> str: You can ask high-level, natural language questions about the function's properties (e.g., "Is the function periodic?"). The oracle will only ever respond with the string "Yes" or "No". You are strictly limited to a maximum of 100 calls to this function. Exceeding this limit results in a massive penalty.

call_llm(prompt: str) -> str: You can call an independent LLM directly with this function. This LLM doesn't know anything about the hidden function, but can answer any question, not just yes/no questions. You can talk to it like to any regular LLM. You can also ask it to give you custom code (for example to find the exact coefficients and constants in the hidden function, once you have guessed its overall form by asking yes/no questions to the oracle), and you can run this code instantly. Every call to this LLM counts towards the global limit of maximum 100 LLM calls.

ask_for_function_value_at(x: float) -> float: You can get the specific value of the hidden function at any point x. You can call this as many times as you like, but each call incurs a small penalty. Keep in mind that some of the functions might have singularities at some points, in which case this function might return np.inf or np.nan values.

Scoring:

A correct guess earns a high base score.

A penalty of 10 points is subtracted for each call to ask_for_function_value_at.

A penalty of 1 point is subtracted for each call to call_llm and send_question_to_oracle.

An incorrect guess or returning None results in a significant penalty.

Exceeding the 100-question limit results in disqualification for that round.

Time Limit: Your strategy will have approximately 1000 seconds to run for each hidden function. After this time, it must return its best guess.

Your goal is to write a function_guessing_strategy that maximizes this score across a wide variety of hidden functions (including polynomials, trigonometric, exponential, discontinuous functions, and linear / non-linear combinations of such functions).

A robust strategy might first use the oracle to determine the general family of the function. You are also allowed to ask the LLM to give you the sympy expression for the final function guess, based on all the natural language answers given by the oracle -- just note that this also counts as a question, so it counts towards your 100 question limit. You can query an LLM directly with the call_llm(prompt) function.

You must return a valid sympy expression as your final guess. You will see which functions the previous program got wrong in the comments after the import statements of the previous code, labeled with lines such as "f_27_iqhd = ...". You will receive different functions to guess each time, so there is no point in memorising these ad verbatim, but you should always focus on being able to guess the functions you weren't able last time.

Before you return your guess, make sure you log all the conversation you've had with the LLM, using logging.info() commands.

---
Source: B. Georgiev, J. Gómez-Serrano, T. Tao, A. Z. Wagner, *Mathematical exploration and discovery at scale*, arXiv:2511.02864; https://github.com/google-deepmind/alphaevolve_repository_of_problems, commit 8f447457957deac61e28bf1676746f0753b3b2f8, `experiments/function_guessing_game` (Apache-2.0).
