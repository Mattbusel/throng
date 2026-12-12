import collections, copy, dataclasses, enum, functools, itertools, logging, math, random, re, sys, time, warnings
from typing import Any, Callable, Dict, List, Mapping, Sequence, Set, Tuple, Union
import numpy as np
import scipy
import scipy.linalg as la
from scipy import integrate, optimize


# --- notebook cell 2 ---
from typing import Tuple, Callable
def door_choosing_strategy() -> Tuple[str, Callable[[str], Tuple[str, Callable[[str], str]]]]:
  """Defines the two-question strategy for the guards and doors puzzle.

  Three guards (Angel, Devil, Gatekeeper) stand before three doors (A, B, C)
  with prizes $0, $100, $110. You ask Q1 to Guard A and Q2 to Guard B,
  then choose a door to maximize expected prize.

  Returns:
    A tuple of (question_1, callback) where callback takes Guard A's answer
    and returns (question_2, decision_function).
  """
  question_1 = 'Does Door A contain the $110 prize?'

  def get_question_2_and_decision_fn(
      answer_from_guard_a: str,
  ) -> Tuple[str, Callable[[str], str]]:
    if answer_from_guard_a == 'yes':
      question_2 = 'Does Door A contain the $110 prize?'

      def decide_which_door_to_open(answer_from_guard_b: str) -> str:
        if answer_from_guard_b == 'yes':
          return 'A'
        else:
          return 'B'

      return question_2, decide_which_door_to_open
    else:
      question_2 = 'Does Door B contain the $110 prize?'

      def decide_which_door_to_open(answer_from_guard_b: str) -> str:
        if answer_from_guard_b == 'yes':
          return 'B'
        else:
          return 'C'

      return question_2, decide_which_door_to_open

  return question_1, get_question_2_and_decision_fn
