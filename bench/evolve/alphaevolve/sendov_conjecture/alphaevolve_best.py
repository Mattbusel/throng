import collections, copy, dataclasses, enum, functools, itertools, logging, math, random, re, sys, time, warnings
from typing import Any, Callable, Dict, List, Mapping, Sequence, Set, Tuple, Union
import numpy as np
import scipy
import scipy.linalg as la
from scipy import integrate, optimize
minimize = optimize.minimize


# --- notebook cell 2 ---
best_roots = np.array([
    0.99693524+0.07824373j, 0.97498211+0.22218974j, 0.90700938+0.42102798j,
    0.78801684+0.61569098j, 0.62778926+0.77832891j, 0.43510627+0.90038069j,
    0.22370288+0.97464138j, 0.00632288+0.99998001j, -0.21044908+0.97762002j,
    -0.41760805+0.90860089j, -0.60540285+0.79597424j, -0.76437044+0.64486088j,
    -0.88700614+0.46172072j, -0.96799266+0.25096914j, -0.99919207+0.04019379j,
    -0.97735424-0.21157095j, -0.90263735-0.43040379j, -0.77992424-0.62583862j,
    -0.61558987-0.78809525j, -0.41795973-0.90843897j, -0.20038765-0.97722498j,
     0.02538627-0.99967776j,  0.25105268-0.96797103j,  0.46645091-0.88454175j,
     0.66056254-0.75078929j,  0.83046791-0.55705756j
])

def search_for_best_poly():
    return best_roots
