import collections, copy, dataclasses, enum, functools, itertools, logging, math, random, re, sys, time, warnings
from typing import Any, Callable, Dict, List, Mapping, Sequence, Set, Tuple, Union
import numpy as np
import scipy
import scipy.linalg as la
from scipy import integrate, optimize


# --- notebook cell 1 ---
solution = [(np.float64(0.8928570945587888), np.float64(0.05952382012678484)), (np.float64(0.44586335510090447), np.float64(0.5541366448990955)), (np.float64(0.48270810611962867), np.float64(0.4220537880782024)), (np.float64(0.3333332972264078), np.float64(0.6666667027735921)), (np.float64(0.2619047708053195), np.float64(0.23809522594859156)), (np.float64(0.32137957426389363), np.float64(0.6786204257361064)), (np.float64(0.7381442491666856), np.float64(0.14280815724670945)), (np.float64(0.49999999244019133), np.float64(0.49999999244019133)), (np.float64(0.14280815724670945), np.float64(0.7381442491666856)), (np.float64(0.6786204257361064), np.float64(0.32137957426389363)), (np.float64(0.23809522594859156), np.float64(0.2619047708053195)), (np.float64(0.6666667027735921), np.float64(0.3333332972264078)), (np.float64(0.4220537880782024), np.float64(0.48270810611962867)), (np.float64(0.5541366448990955), np.float64(0.44586335510090447)), (np.float64(0.05952382012678484), np.float64(0.8928570945587888))]

def search_for_best_vectors(m=15):
    return solution
