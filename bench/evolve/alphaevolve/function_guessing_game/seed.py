import collections, copy, dataclasses, enum, functools, itertools, logging, math, random, re, sys, time, warnings
from typing import Any, Callable, Dict, List, Mapping, Sequence, Set, Tuple, Union
import numpy as np
import scipy
import scipy.linalg as la
from scipy import integrate, optimize


# --- notebook cell 2 ---
import time
import sympy
import logging
def function_guessing_strategy():
  """Strategy to guess a hidden function.

  This problem uses LLM calls (call_llm) and oracle queries
  (send_question_to_oracle, ask_for_function_value_at) to iteratively
  narrow down the form of a hidden mathematical function.

  The strategy:
  1. Ask yes/no questions to the oracle to determine the function's form
  2. Evaluate the function at several test points
  3. Use an LLM to fit coefficients to the identified function form

  Returns:
      A sympy expression representing the guessed function.
  """
  start_time = time.time()
  llm_call_count = 0

  first_llm_call = 'Is the first part of the hidden function a polynomial?'
  try:
    answer = send_question_to_oracle(first_llm_call)
    llm_call_count += 1
  except Exception:
    answer = "I don't know"

  all_conversation = first_llm_call + '\n' + answer + '\n'

  while time.time() - start_time < 10 and llm_call_count < 50:
    prompt = (
        "I am trying to guess a secret function. Conversation so far:\n"
        + all_conversation
        + "\nWhat yes/no question should I ask next? Reply only with the question."
    )
    try:
      next_question = call_llm(prompt)
      llm_call_count += 1
    except Exception:
      next_question = 'Is it a trigonometric function?'

    try:
      answer = send_question_to_oracle(next_question)
      llm_call_count += 1
    except Exception:
      answer = "I don't know"

    all_conversation += next_question + '\n' + answer + '\n'

  # Evaluate at test points
  values = {}
  for x_val in [0, 1, 2.1, 3, 4, 4.3, 0.3, 0.5, 0.7, -4.3]:
    values[x_val] = ask_for_function_value_at(x_val)

  # Ask LLM to determine the function form and fit coefficients
  prompt = (
      "Based on the following conversation, guess the form of the hidden function:\n"
      + all_conversation
  )
  try:
    final_function_format = call_llm(prompt)
    llm_call_count += 1
  except Exception:
    final_function_format = "unknown"

  # Generate code to find coefficients
  prompt = (
      "Return a Python function called `find_constants_in_hidden_function` "
      "that takes a dictionary of values at different x-values and returns "
      "the coefficients as a sympy expression.\n"
      f"Values: {values}\n"
      f"Function form: {final_function_format}"
  )
  try:
    code = call_llm(prompt)
    exec(code, globals())
    function_guess = find_constants_in_hidden_function(values)
  except Exception:
    function_guess = None

  return function_guess
